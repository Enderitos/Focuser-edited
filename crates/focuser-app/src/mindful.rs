//! Two-phase unlock for the native window. Only a confirmed edit window is durable.
use super::{
    AllowanceProtection, AppContext, BlockEngine, BlockList, CommandError, CommandOutcome,
    CommandResult, EntityId, Lock, Protection, verify_native_unlock,
};
use chrono::{DateTime, Utc};
use focuser_common::types::new_id;
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq)]
struct ListTarget {
    list_id: EntityId,
    scheduled: bool,
    protection: Protection,
    lock: Lock,
}

impl ListTarget {
    fn current(list: &BlockList) -> CommandOutcome<Self> {
        if !list.enabled {
            return Err(CommandError::Protected);
        }
        let now = focuser_common::blocking_time::local_now();
        let (scheduled, protection, lock) =
            if let Some(manual) = list.manual_protection_at(now.to_utc()) {
                (false, manual.clone(), list.lock.as_ref())
            } else {
                (
                    true,
                    list.scheduled_protection_at(now)
                        .ok_or(CommandError::Protected)?,
                    list.scheduled_protection
                        .as_ref()
                        .and_then(|p| p.lock.as_ref()),
                )
            };
        Ok(Self {
            list_id: list.id,
            scheduled,
            protection,
            lock: lock.cloned().ok_or(CommandError::Protected)?,
        })
    }
}

enum Target {
    List(ListTarget),
    Allowance {
        id: EntityId,
        scope: AllowanceProtection,
    },
}

// The resident owner serves one settings window. Never persist an unconfirmed
// ticket or keep the password or typing response around for the duration picker.
pub(crate) struct Authorization {
    ticket: EntityId,
    issued: Instant,
    target: Target,
}

fn pending(ctx: &AppContext) -> CommandOutcome<std::sync::MutexGuard<'_, Option<Authorization>>> {
    ctx.pending_unlock
        .lock()
        .map_err(|_| CommandError::Internal("unlock lock poisoned".into()))
}

pub(super) fn authorize(
    ctx: &AppContext,
    engine: &BlockEngine,
    list_id: EntityId,
    scheduled: bool,
    started_at: DateTime<Utc>,
    response: &str,
) -> CommandOutcome<CommandResult> {
    let list = engine.db().get_block_list(list_id)?;
    let target = ListTarget::current(&list)?;
    if target.scheduled != scheduled || target.protection.started_at != started_at {
        return Err(CommandError::Protected);
    }
    verify_native_unlock(engine.db(), list_id, Some(&target.lock), response)?;
    issue_ticket(ctx, Target::List(target))
}

pub(super) fn authorize_allowance(
    ctx: &AppContext,
    engine: &BlockEngine,
    id: EntityId,
    scope: AllowanceProtection,
    response: &str,
) -> CommandOutcome<CommandResult> {
    verify_native_unlock(
        engine.db(),
        scope.challenge_id,
        scope.lock.as_ref(),
        response,
    )?;
    issue_ticket(ctx, Target::Allowance { id, scope })
}

fn issue_ticket(ctx: &AppContext, target: Target) -> CommandOutcome<CommandResult> {
    let ticket = new_id();
    *pending(ctx)? = Some(Authorization {
        ticket,
        issued: Instant::now(),
        target,
    });
    Ok(CommandResult::Text(ticket.to_string()))
}

pub(super) fn cancel(ctx: &AppContext, ticket: EntityId) -> CommandOutcome<CommandResult> {
    pending(ctx)?.take_if(|auth| auth.ticket == ticket);
    Ok(CommandResult::Unit)
}

pub(super) fn confirm(
    ctx: &AppContext,
    engine: &mut BlockEngine,
    ticket: EntityId,
    minutes: Option<u32>,
    permanent: bool,
) -> CommandOutcome<CommandResult> {
    if !matches!((minutes, permanent), (Some(1..), false) | (None, true)) {
        return Err(CommandError::Validation(
            "Choose a positive duration or confirm the full unlock.".into(),
        ));
    }
    let auth = pending(ctx)?
        .take_if(|auth| auth.ticket == ticket)
        .filter(|auth| auth.issued.elapsed() < Duration::from_secs(300))
        .ok_or_else(|| CommandError::Validation("Authorization expired. Start again.".into()))?;
    let target = match auth.target {
        Target::Allowance { id, scope } => {
            if !permanent {
                return Err(CommandError::Validation(
                    "Confirm removal of the allowance lock.".into(),
                ));
            }
            engine.db().unlock_allowance(id, &scope)?;
            return Ok(CommandResult::Unit);
        }
        Target::List(target) => target,
    };
    let mut list = engine.db().get_block_list(target.list_id)?;
    if ListTarget::current(&list)? != target {
        return Err(CommandError::Protected);
    }
    let now = focuser_common::blocking_time::utc_now();
    if let Some(minutes) = minutes {
        let requested = now + chrono::Duration::minutes(i64::from(minutes));
        let end = target
            .protection
            .expires_at
            .map_or(requested, |end| end.min(requested));
        if target.scheduled {
            list.scheduled_edit_until = Some(end);
        } else {
            list.manual_edit_until = Some(end);
        }
    } else if target.scheduled {
        // Even the full unlock applies to this occurrence alone.
        list.schedule_unlocked_until = target.protection.expires_at;
    } else {
        list.protection = None;
        list.lock = None;
        list.manual_edit_until = None;
    }
    list.updated_at = now;
    engine.db().update_block_list(&list)?;
    engine.refresh()?;
    Ok(CommandResult::Unit)
}

// Only an aggregate is kept, outside the exported preference allowlist.
pub(super) fn record(engine: &BlockEngine, before: u8, after: u8) -> CommandOutcome<CommandResult> {
    const KEY: &str = "mindful_unlock_changes";
    if before > 10 || after > 10 {
        return Err(CommandError::Validation(
            "Choose a rating from 0 to 10.".into(),
        ));
    }
    let (count, total) = engine
        .db()
        .get_setting(KEY)?
        .and_then(|raw| serde_json::from_str::<(u32, i64)>(&raw).ok())
        .filter(|(n, sum)| *n < u32::MAX && sum.unsigned_abs() <= 10 * u64::from(*n))
        .unwrap_or_default();
    let average = (count >= 3).then(|| format!("{:+.1}", total as f64 / f64::from(count)));
    let change = i64::from(after) - i64::from(before);
    engine
        .db()
        .set_setting(KEY, &format!("[{},{}]", count + 1, total + change))?;
    Ok(CommandResult::Setting(average))
}
