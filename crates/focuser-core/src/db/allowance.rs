use chrono::{DateTime, NaiveDate, Utc};
use focuser_common::allowance::{Allowance, AllowanceMatch, AllowanceStatus};
use focuser_common::error::{FocuserError, Result};
use focuser_common::types::{EntityId, Lock};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

use super::{
    Database,
    allowance_conflicts::{domains_may_overlap, list_may_overlap, targets_may_overlap},
};

/// Stored with the allowance, outside its browser-facing representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowanceProtection {
    pub challenge_id: EntityId,
    pub started_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub lock: Option<Lock>,
}

impl AllowanceProtection {
    pub fn is_active(&self) -> bool {
        self.expires_at
            .is_none_or(|end| focuser_common::blocking_time::utc_now() < end)
    }
}

enum AllowanceScope {
    Editor,
    Enabled,
    Apps,
}

pub(super) struct AppAllowanceSnapshot {
    day: NaiveDate,
    revision: (i64, u64),
    rows: Arc<[AllowanceStatus]>,
    conflict_expires_at: Option<DateTime<Utc>>,
}

impl Database {
    /// Only a successful session read can authorize daily or shared exceptions.
    pub fn focus_allows_exemptions(&self) -> bool {
        match self.get_active_pomodoro_session() {
            Ok(None) => true,
            Ok(Some(session)) => session.is_paused() || !session.current_phase.is_work(),
            Err(error) => {
                self.warn_allowance_data(&error);
                false
            }
        }
    }

    pub fn create_allowance(&self, a: &Allowance) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        if a.enabled {
            ensure_no_list_conflict(&tx, &a.target)?;
            ensure_no_budget_conflict(&tx, a, false)?;
        }
        insert_allowance(&tx, a)?;
        tx.commit().map_err(db_error)
    }

    pub fn update_allowance(&self, a: &Allowance) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let old = read_allowance(&tx, a.id)?
            .ok_or_else(|| FocuserError::Database(format!("allowance {} not found", a.id)))?;
        let same_policy = a.target == old.target
            && a.strict_mode == old.strict_mode
            && a.enabled == old.enabled
            && a.created_at == old.created_at;
        let reduction = same_policy && a.daily_limit_secs < old.daily_limit_secs;
        if read_protection(&tx, a.id)?.is_some_and(|scope| scope.is_active()) {
            if !reduction || a.validate().is_err() {
                return Err(protected());
            }
        } else if a.enabled
            && !reduction
            && (!same_policy || a.daily_limit_secs > old.daily_limit_secs)
        {
            ensure_no_list_conflict(&tx, &a.target)?;
            ensure_no_budget_conflict(&tx, a, false)?;
        }
        let rows = tx
            .execute(
                "UPDATE allowances SET
                    match_type = ?1,
                    match_value = ?2,
                    daily_limit_secs = ?3,
                    strict_mode = ?4,
                    enabled = ?5
                 WHERE id = ?6",
                params![
                    a.target.kind_str(),
                    a.target.value_str(),
                    a.daily_limit_secs as i64,
                    a.strict_mode as i64,
                    a.enabled as i64,
                    a.id.to_string(),
                ],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        if rows == 0 {
            return Err(FocuserError::Database(format!(
                "allowance {} not found",
                a.id
            )));
        }
        tx.commit().map_err(db_error)
    }

    pub fn delete_allowance(&self, id: EntityId) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        ensure_unprotected(&tx, id)?;
        if let Some(scope) = read_protection(&tx, id)? {
            tx.execute(
                "DELETE FROM unlock_challenges WHERE block_list_id = ?1",
                [scope.challenge_id.to_string()],
            )
            .map_err(db_error)?;
        }
        tx.execute(
            "DELETE FROM allowance_usage WHERE allowance_id = ?1",
            params![id.to_string()],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.execute(
            "DELETE FROM allowances WHERE id = ?1",
            params![id.to_string()],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.commit().map_err(db_error)
    }

    pub fn allowance_protection(&self, id: EntityId) -> Result<Option<AllowanceProtection>> {
        let conn = self.conn_lock()?;
        Ok(read_protection(&conn, id)?.filter(AllowanceProtection::is_active))
    }

    pub fn allowance_protections(&self) -> Result<BTreeMap<EntityId, AllowanceProtection>> {
        let conn = self.conn_lock()?;
        read_protections(&conn)
    }

    pub fn has_active_allowance_protection(&self) -> Result<bool> {
        Ok(self
            .allowance_protections()?
            .values()
            .any(AllowanceProtection::is_active))
    }

    pub fn protect_allowance(&self, id: EntityId, protection: &AllowanceProtection) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let previous = read_protection(&tx, id)?;
        if previous
            .as_ref()
            .is_some_and(AllowanceProtection::is_active)
        {
            return Err(protected());
        }
        if let Some(allowance) = read_allowance(&tx, id)?.filter(|a| a.enabled) {
            ensure_no_budget_conflict(&tx, &allowance, true)?;
            if let Some(list) = super::configuration::read_lists(&tx)?
                .into_iter()
                .find(|list| {
                    list.shared_allowance.is_some() && list_may_overlap(list, &allowance.target)
                })
            {
                return Err(FocuserError::AllowanceConflict(format!(
                    "The shared allowance for “{}” could overlap this target. Turn it off before locking this allowance.",
                    list.name
                )));
            }
        }
        let updated = tx
            .execute(
                "UPDATE allowances SET protection = ?1 WHERE id = ?2 AND enabled != 0",
                params![serde_json::to_string(protection)?, id.to_string()],
            )
            .map_err(db_error)?;
        if updated == 0 {
            return Err(FocuserError::InvalidConfig(
                "enable the allowance before locking it".into(),
            ));
        }
        if let Some(previous) = previous {
            tx.execute(
                "DELETE FROM unlock_challenges WHERE block_list_id = ?1",
                [previous.challenge_id.to_string()],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)
    }

    /// Confirm only the commitment that was verified, even if a different
    /// process replaced the configuration between authorization and confirmation.
    pub fn unlock_allowance(&self, id: EntityId, expected: &AllowanceProtection) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        if !expected.is_active() || read_protection(&tx, id)?.as_ref() != Some(expected) {
            return Err(protected());
        }
        tx.execute(
            "UPDATE allowances SET protection = NULL WHERE id = ?1",
            [id.to_string()],
        )
        .map_err(db_error)?;
        tx.execute(
            "DELETE FROM unlock_challenges WHERE block_list_id = ?1",
            [expected.challenge_id.to_string()],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)
    }

    /// Read both sides of the daily limit in one statement. Another process
    /// may spend or reset a budget without updating this process's tracker.
    pub(crate) fn domain_budgets(&self, day: NaiveDate) -> Result<Vec<(String, bool)>> {
        let conn = self.conn_lock()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT a.match_value,
                        (u.allowance_id IS NOT NULL AND (typeof(u.used_secs) != 'integer' OR u.used_secs < 0))
                        OR COALESCE(u.used_secs, 0) >= a.daily_limit_secs,
                        a.protection
                 FROM allowances a LEFT JOIN allowance_usage u
                   ON u.allowance_id = a.id AND u.usage_date = ?1
                 WHERE a.enabled != 0 AND a.match_type = 'domain'
                 ORDER BY a.created_at",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map([day.to_string()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(db_error)?;
        let mut budgets = Vec::new();
        let mut conflicts = Vec::new();
        for row in rows {
            let (domain, spent, raw) = row.map_err(db_error)?;
            let active = raw
                .map(|scope| serde_json::from_str::<AllowanceProtection>(&scope))
                .transpose()?
                .is_some_and(|scope| scope.is_active());
            if active {
                conflicts.push(budgets.len());
            }
            budgets.push((domain, spent));
        }
        // Legacy data can have overlaps predating the write guards. Withhold
        // competing exemptions even from clients that only read flat rules.
        conflicts.retain(|&i| {
            budgets
                .iter()
                .enumerate()
                .any(|(j, (domain, _))| i != j && domains_may_overlap(&budgets[i].0, domain))
        });
        if conflicts.is_empty() {
            return Ok(budgets);
        }
        let mut enforce = Vec::with_capacity(budgets.len());
        for (i, (domain, spent)) in budgets.iter().enumerate() {
            let conflict = conflicts.contains(&i);
            if conflict || *spent {
                enforce.push((domain.clone(), true));
            } else if !conflicts
                .iter()
                .any(|&j| domains_may_overlap(domain, &budgets[j].0))
            {
                enforce.push((domain.clone(), false));
            }
        }
        Ok(enforce)
    }

    pub fn list_allowances(&self) -> Result<Vec<Allowance>> {
        self.read_allowances(
            "SELECT id, match_type, match_value, daily_limit_secs,
                        strict_mode, enabled, created_at FROM allowances ORDER BY created_at ASC",
        )
    }

    pub(crate) fn enabled_domain_allowances(&self) -> Result<Vec<Allowance>> {
        self.read_allowances(
            "SELECT id, match_type, match_value, daily_limit_secs,
                        strict_mode, enabled, created_at FROM allowances
                 WHERE match_type = 'domain' AND enabled != 0 ORDER BY created_at ASC",
        )
    }

    fn read_allowances(&self, sql: &str) -> Result<Vec<Allowance>> {
        let conn = self.conn_lock()?;
        let mut stmt = conn
            .prepare_cached(sql)
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let mut rows = stmt.query([]).map_err(db_error)?;
        let mut allowances = Vec::new();
        while let Some(row) = rows.next().map_err(db_error)? {
            match row_to_allowance(row) {
                Ok(allowance) => allowances.push(allowance),
                Err(error) => self.warn_allowance_data(&db_error(error)),
            }
        }
        Ok(allowances)
    }

    pub fn get_allowance(&self, id: EntityId) -> Result<Option<Allowance>> {
        let conn = self.conn_lock()?;
        read_allowance(&conn, id)
    }

    /// Increment today's used_secs for an allowance. Upserts the row if needed.
    pub fn increment_allowance_usage(&self, id: EntityId, add_secs: u32) -> Result<u32> {
        self.increment_allowance_usage_on(
            id,
            add_secs,
            focuser_common::blocking_time::local_now().date_naive(),
        )
    }

    pub(crate) fn increment_allowance_usage_on(
        &self,
        id: EntityId,
        add_secs: u32,
        day: NaiveDate,
    ) -> Result<u32> {
        let conn = self.conn_lock()?;
        // RETURNING may produce a row before a failed commit. query_one
        // checks the final step as well, including on the app path below.
        let used: i64 = conn
            .prepare_cached(
                "INSERT INTO allowance_usage (allowance_id, usage_date, used_secs)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(allowance_id, usage_date)
             DO UPDATE SET used_secs = used_secs + ?3
             WHERE typeof(used_secs) = 'integer' AND used_secs >= 0
             RETURNING used_secs",
            )
            .map_err(db_error)?
            .query_one(params![id.to_string(), day.to_string(), add_secs], |row| {
                row.get(0)
            })
            .map_err(db_error)?;
        Ok(used.clamp(0, u32::MAX as i64) as u32)
    }

    pub fn get_allowance_used_today(&self, id: EntityId) -> Result<u32> {
        self.get_allowance_used_on(id, focuser_common::blocking_time::local_now().date_naive())
    }

    pub(crate) fn get_allowance_used_on(&self, id: EntityId, day: NaiveDate) -> Result<u32> {
        let conn = self.conn_lock()?;
        let today = day.to_string();
        let used: i64 = conn
            .query_row(
                "SELECT used_secs FROM allowance_usage
                 WHERE allowance_id = ?1 AND usage_date = ?2",
                params![id.to_string(), today],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .unwrap_or(0);
        Ok(used.max(0) as u32)
    }

    pub fn reset_allowance_usage_today(&self, id: EntityId) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        ensure_unprotected(&tx, id)?;
        if let Some(allowance) = read_allowance(&tx, id)?.filter(|a| a.enabled) {
            ensure_no_list_conflict(&tx, &allowance.target)?;
            ensure_no_budget_conflict(&tx, &allowance, false)?;
        }
        let today = focuser_common::blocking_time::local_now()
            .date_naive()
            .to_string();
        tx.execute(
            "DELETE FROM allowance_usage
             WHERE allowance_id = ?1 AND usage_date = ?2",
            params![id.to_string(), today],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.commit().map_err(db_error)
    }

    pub fn list_allowance_statuses(&self) -> Result<Vec<AllowanceStatus>> {
        let conn = self.conn_lock()?;
        let day = focuser_common::blocking_time::local_now().date_naive();
        Ok(self
            .allowance_statuses_on(&conn, day, AllowanceScope::Editor)?
            .0)
    }

    pub(crate) fn enabled_allowance_statuses_on(
        &self,
        day: NaiveDate,
    ) -> Result<(Vec<AllowanceStatus>, Option<FocuserError>)> {
        let conn = self.conn_lock()?;
        self.allowance_statuses_on(&conn, day, AllowanceScope::Enabled)
    }

    pub fn app_allowance_statuses_on(&self, day: NaiveDate) -> Result<Arc<[AllowanceStatus]>> {
        let conn = self.conn_lock()?;
        // data_version observes other connections; total_changes also notices
        // edits and usage written by this resident, including configuration imports.
        let revision = (
            super::data_version(&conn).map_err(db_error)?,
            conn.total_changes(),
        );
        let mut snapshot = self
            .app_allowances
            .lock()
            .map_err(|error| FocuserError::Database(error.to_string()))?;
        if let Some(cached) = snapshot.as_ref()
            && cached.day == day
            && cached.revision == revision
            && cached
                .conflict_expires_at
                .is_none_or(|end| focuser_common::blocking_time::utc_now() < end)
        {
            return Ok(cached.rows.clone());
        }
        let (mut rows, _) = self.allowance_statuses_on(&conn, day, AllowanceScope::Apps)?;
        let mut conflict_expires_at = None;
        if rows.len() > 1 {
            for (id, scope) in read_protections(&conn)? {
                if !scope.is_active() {
                    continue;
                }
                let Some(index) = rows.iter().position(|row| row.allowance.id == id) else {
                    continue;
                };
                if rows.iter().enumerate().any(|(other, row)| {
                    index != other
                        && targets_may_overlap(&rows[index].allowance.target, &row.allowance.target)
                }) {
                    rows[index].exhausted = true;
                    rows[index].remaining_secs = 0;
                    if let Some(end) = scope.expires_at {
                        conflict_expires_at = Some(
                            conflict_expires_at
                                .map_or(end, |current: DateTime<Utc>| current.min(end)),
                        );
                    }
                }
            }
        }
        let rows: Arc<[AllowanceStatus]> = rows.into();
        *snapshot = Some(AppAllowanceSnapshot {
            day,
            revision,
            rows: rows.clone(),
            conflict_expires_at,
        });
        Ok(rows)
    }

    /// Fallback target identities only. Cached remaining time cannot authorize access.
    pub fn last_app_allowance_statuses_on(&self, day: NaiveDate) -> Arc<[AllowanceStatus]> {
        self.app_allowances
            .lock()
            .ok()
            .and_then(|snapshot| {
                snapshot
                    .as_ref()
                    .filter(|cached| cached.day == day)
                    .map(|cached| cached.rows.clone())
            })
            .unwrap_or_default()
    }

    // Only a completed scan can replace a snapshot. A malformed usage value
    // denies that policy alone and remains visible to an explicit rebuild.
    fn allowance_statuses_on(
        &self,
        conn: &Connection,
        day: NaiveDate,
        scope: AllowanceScope,
    ) -> Result<(Vec<AllowanceStatus>, Option<FocuserError>)> {
        let mut stmt = conn
            .prepare_cached(
                "SELECT a.id, a.match_type, a.match_value, a.daily_limit_secs, a.strict_mode,
                    a.enabled, a.created_at, CASE WHEN u.allowance_id IS NULL THEN 0 ELSE u.used_secs END
             FROM allowances a LEFT JOIN allowance_usage u
                ON u.allowance_id = a.id AND u.usage_date = ?1
             WHERE (?2 OR a.enabled != 0)
               AND (NOT ?3 OR a.match_type IN ('app', 'app_path', 'app_title', 'app_folder', 'app_tree'))
             ORDER BY a.created_at, a.id",
            )
            .map_err(db_error)?;
        let mut rows = stmt
            .query(params![
                day.to_string(),
                matches!(scope, AllowanceScope::Editor),
                matches!(scope, AllowanceScope::Apps)
            ])
            .map_err(db_error)?;
        let mut statuses = Vec::new();
        let mut issue = None;
        while let Some(row) = rows.next().map_err(db_error)? {
            let allowance = match row_to_allowance(row) {
                Ok(a) => a,
                Err(error) => {
                    issue.get_or_insert_with(|| db_error(error));
                    continue;
                }
            };
            let status = match row.get::<_, i64>(7) {
                Ok(used) if used >= 0 => {
                    AllowanceStatus::new(allowance, used.min(u32::MAX as i64) as u32)
                }
                _ => {
                    issue.get_or_insert_with(|| {
                        FocuserError::Database(format!(
                            "Unreadable usage for allowance {} on {day}",
                            allowance.id
                        ))
                    });
                    // Withhold credit without writing a replacement usage total.
                    let mut denied = AllowanceStatus::new(allowance, 0);
                    denied.exhausted = true;
                    denied.remaining_secs = 0;
                    denied
                }
            };
            statuses.push(status);
        }
        if let Some(error) = &issue {
            self.warn_allowance_data(error);
        }
        Ok((statuses, issue))
    }

    fn warn_allowance_data(&self, error: &FocuserError) {
        if let Ok(mut last) = self.last_allowance_warning.lock()
            && last.is_none_or(|at| at.elapsed().as_secs() >= 60)
        {
            tracing::warn!(%error, "Could not read allowance policy or eligibility");
            *last = Some(std::time::Instant::now());
        }
    }

    pub(crate) fn record_app_allowance_usage(
        &self,
        day: NaiveDate,
        seconds: u32,
        allowance: &Allowance,
    ) -> Result<Option<u32>> {
        let conn = self.conn_lock()?;
        conn.prepare_cached(
            "INSERT INTO allowance_usage (allowance_id, usage_date, used_secs)
             SELECT id, ?1, MIN(?2, daily_limit_secs) FROM allowances
             WHERE id = ?3 AND enabled != 0 AND match_type = ?4 AND match_value = ?5
               AND strict_mode = ?6 AND daily_limit_secs = ?7
             ON CONFLICT(allowance_id, usage_date) DO UPDATE
             SET used_secs = MIN(used_secs + ?2, (SELECT daily_limit_secs FROM allowances WHERE id = ?3))
             WHERE typeof(used_secs) = 'integer' AND used_secs >= 0
               AND used_secs < (SELECT daily_limit_secs FROM allowances WHERE id = ?3)
             RETURNING used_secs",
        ).map_err(db_error)?.query_one(
            params![day.to_string(), seconds, allowance.id.to_string(),
                allowance.target.kind_str(), allowance.target.value_str(),
                allowance.strict_mode, allowance.daily_limit_secs],
            |row| row.get(0),
        ).optional().map_err(db_error)
    }

    /// Delete usage rows older than `keep_days`.
    pub fn cleanup_old_allowance_usage(&self, keep_days: u32) -> Result<u64> {
        let conn = self.conn_lock()?;
        let cutoff = (focuser_common::blocking_time::local_now().date_naive()
            - chrono::Duration::days(keep_days as i64))
        .to_string();
        let deleted = conn
            .execute(
                "DELETE FROM allowance_usage WHERE usage_date < ?1",
                params![cutoff],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(deleted as u64)
    }

    /// Per-day usage for one allowance over the last N days (for stats).
    pub fn get_allowance_usage_history(
        &self,
        id: EntityId,
        days: u32,
    ) -> Result<Vec<(String, u32)>> {
        let conn = self.conn_lock()?;
        let cutoff = (focuser_common::blocking_time::local_now().date_naive()
            - chrono::Duration::days(days as i64))
        .to_string();
        let mut stmt = conn
            .prepare(
                "SELECT usage_date, used_secs FROM allowance_usage
                 WHERE allowance_id = ?1 AND usage_date >= ?2
                 ORDER BY usage_date ASC",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(params![id.to_string(), cutoff], |row| {
                let date: String = row.get(0)?;
                let secs: i64 = row.get(1)?;
                Ok((date, secs.max(0) as u32))
            })
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }
}

fn read_allowance(conn: &Connection, id: EntityId) -> Result<Option<Allowance>> {
    conn.prepare_cached(
        "SELECT id, match_type, match_value, daily_limit_secs,
                strict_mode, enabled, created_at FROM allowances WHERE id = ?1",
    )
    .map_err(db_error)?
    .query_row([id.to_string()], row_to_allowance)
    .optional()
    .map_err(db_error)
}

fn ensure_no_list_conflict(conn: &Connection, target: &AllowanceMatch) -> Result<()> {
    let focus =
        super::pomodoro::active_session(conn)?.filter(|session| session.locked_rounds_left() > 0);
    for list in super::configuration::read_lists(conn)? {
        // The native app engine gives effective protection precedence. A
        // locked focus session can still move between work and break phases.
        // Check intersections without relying on the current phase, browser
        // connection, exception set, or scoped vs. flat browser projection.
        if (list.is_modification_protected()
            || list.has_active_protection()
            || focus
                .as_ref()
                .is_some_and(|session| session.block_list_id == list.id))
            && list_may_overlap(&list, target)
        {
            return Err(FocuserError::AllowanceConflict(format!(
                "This allowance could overlap rules in the protected block list “{}”.",
                list.name
            )));
        }
    }
    Ok(())
}

pub(super) fn ensure_no_shared_conflict(
    conn: &Connection,
    old: Option<&focuser_common::types::BlockList>,
    list: &focuser_common::types::BlockList,
) -> Result<()> {
    if !list.enabled || list.shared_allowance.is_none() {
        return Ok(());
    }
    // A pre-existing overlap must not prevent editing or unlocking its list.
    let existing = old.filter(|old| old.enabled && old.shared_allowance.is_some());
    if let Some(target) = protected_shared_overlap(conn, list, existing)? {
        return Err(FocuserError::AllowanceConflict(format!(
            "This shared allowance could overlap the protected allowance for “{}”.",
            target.display()
        )));
    }
    Ok(())
}

fn protected_shared_overlap(
    conn: &Connection,
    list: &focuser_common::types::BlockList,
    existing: Option<&focuser_common::types::BlockList>,
) -> Result<Option<AllowanceMatch>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, match_type, match_value, daily_limit_secs, strict_mode, enabled, created_at,
                protection FROM allowances WHERE enabled != 0 AND protection IS NOT NULL",
    ).map_err(db_error)?;
    let mut rows = stmt.query([]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let raw: String = row.get(7).map_err(db_error)?;
        if serde_json::from_str::<AllowanceProtection>(&raw)?.is_active() {
            let target = row_to_allowance(row).map_err(db_error)?.target;
            if list_may_overlap(list, &target)
                && existing.is_none_or(|old| !list_may_overlap(old, &target))
            {
                return Ok(Some(target));
            }
        }
    }
    Ok(None)
}

impl Database {
    pub(crate) fn shared_conflicts_with_protected_allowance(
        &self,
        list: &focuser_common::types::BlockList,
    ) -> Result<bool> {
        let conn = self.conn_lock()?;
        Ok(protected_shared_overlap(&conn, list, None)?.is_some())
    }
}

fn ensure_no_budget_conflict(
    conn: &Connection,
    candidate: &Allowance,
    locking: bool,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, match_type, match_value, daily_limit_secs, strict_mode, enabled, created_at,
                protection
         FROM allowances WHERE id != ?1 AND enabled != 0 AND (?2 OR protection IS NOT NULL)",
    ).map_err(db_error)?;
    let mut rows = stmt
        .query(params![candidate.id.to_string(), locking])
        .map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        if !locking {
            let raw: String = row.get(7).map_err(db_error)?;
            if !serde_json::from_str::<AllowanceProtection>(&raw)?.is_active() {
                continue;
            }
        }
        let other = row_to_allowance(row).map_err(db_error)?;
        if targets_may_overlap(&candidate.target, &other.target) {
            let message = if locking {
                "Disable or remove the overlapping allowance before locking this one"
            } else {
                "This target could overlap a protected allowance"
            };
            return Err(FocuserError::AllowanceConflict(format!(
                "{message} (“{}”).",
                other.target.display()
            )));
        }
    }
    Ok(())
}

fn read_protection(conn: &Connection, id: EntityId) -> Result<Option<AllowanceProtection>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT protection FROM allowances WHERE id = ?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?
        .flatten();
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(super) fn read_protections(
    conn: &Connection,
) -> Result<BTreeMap<EntityId, AllowanceProtection>> {
    let mut stmt = conn
        .prepare("SELECT id, protection FROM allowances WHERE protection IS NOT NULL")
        .map_err(db_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?;
    rows.map(|row| {
        let (id, raw) = row.map_err(db_error)?;
        let id = id
            .parse()
            .map_err(|error: uuid::Error| FocuserError::Database(error.to_string()))?;
        Ok((id, serde_json::from_str(&raw)?))
    })
    .collect()
}

pub(super) fn ensure_no_active_protection(conn: &Connection) -> Result<()> {
    if read_protections(conn)?
        .values()
        .any(AllowanceProtection::is_active)
    {
        return Err(protected());
    }
    Ok(())
}

fn ensure_unprotected(conn: &Connection, id: EntityId) -> Result<()> {
    if read_protection(conn, id)?.is_some_and(|scope| scope.is_active()) {
        return Err(protected());
    }
    Ok(())
}

fn protected() -> FocuserError {
    FocuserError::ProtectionActive("daily allowance is protected".into())
}

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}

pub(super) fn insert_allowance(conn: &Connection, a: &Allowance) -> Result<()> {
    conn.execute(
        "INSERT INTO allowances (
                id, match_type, match_value, daily_limit_secs, strict_mode, enabled, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            a.id.to_string(),
            a.target.kind_str(),
            a.target.value_str(),
            a.daily_limit_secs as i64,
            a.strict_mode as i64,
            a.enabled as i64,
            a.created_at.to_rfc3339(),
        ],
    )
    .map_err(|e| FocuserError::Database(e.to_string()))?;
    Ok(())
}

pub(super) fn row_to_allowance(row: &rusqlite::Row<'_>) -> rusqlite::Result<Allowance> {
    let id_str: String = row.get(0)?;
    let kind: String = row.get(1)?;
    let value: String = row.get(2)?;
    let limit: i64 = row.get(3)?;
    let strict: i64 = row.get(4)?;
    let enabled: i64 = row.get(5)?;
    let created_str: String = row.get(6)?;

    let id = uuid::Uuid::parse_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let target = match kind.as_str() {
        "domain" => AllowanceMatch::Domain(value),
        "app" => AllowanceMatch::AppExecutable(value),
        "app_path" => AllowanceMatch::AppPath(value),
        "app_title" => AllowanceMatch::AppWindowTitle(value),
        "app_folder" | "app_tree" => AllowanceMatch::AppFolder {
            path: value,
            include_subfolders: kind == "app_tree",
        },
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Text,
                Box::<dyn std::error::Error + Send + Sync>::from(format!(
                    "unknown allowance kind: {other}"
                )),
            ));
        }
    };
    let created_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&created_str)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(Allowance {
        id,
        target,
        daily_limit_secs: limit.max(0) as u32,
        strict_mode: strict != 0,
        enabled: enabled != 0,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::new_id;

    fn commitment() -> AllowanceProtection {
        let started_at = focuser_common::blocking_time::utc_now();
        AllowanceProtection {
            challenge_id: new_id(),
            started_at,
            expires_at: Some(started_at + chrono::Duration::hours(6)),
            lock: None,
        }
    }

    #[test]
    fn invalid_domain_usage_cannot_be_coerced_into_new_credit() {
        let db = Database::open_in_memory().unwrap();
        let day = focuser_common::blocking_time::local_now().date_naive();
        let mut bad = Allowance::new(AllowanceMatch::Domain("example.com".into()), 60, false);
        db.create_allowance(&bad).unwrap();
        db.conn_lock()
            .unwrap()
            .execute(
                "INSERT INTO allowance_usage VALUES (?1, ?2, 'invalid')",
                [bad.id.to_string(), day.to_string()],
            )
            .unwrap();
        assert!(db.increment_allowance_usage_on(bad.id, 5, day).is_err());
        assert_eq!(
            db.domain_budgets(day).unwrap(),
            [("example.com".into(), true)]
        );
        bad.enabled = false;
        db.update_allowance(&bad).unwrap();
        assert!(db.domain_budgets(day).unwrap().is_empty());
        let (enabled, issue) = db.enabled_allowance_statuses_on(day).unwrap();
        assert!(enabled.is_empty() && issue.is_none());
        let editor = db.list_allowance_statuses().unwrap();
        assert_eq!(editor[0].allowance.id, bad.id);
        assert!(!editor[0].allowance.enabled);
        assert!(editor[0].usage_unavailable());
        assert!(editor[0].exhausted);
        assert_eq!(editor[0].remaining_secs, 0);
        for (used, exhausted) in [(0, false), (60, true)] {
            db.conn_lock()
                .unwrap()
                .execute("UPDATE allowance_usage SET used_secs = ?1", [used])
                .unwrap();
            let editor = db.list_allowance_statuses().unwrap();
            assert!(!editor[0].usage_unavailable());
            assert_eq!(editor[0].exhausted, exhausted);
        }
    }

    #[test]
    fn unreadable_app_usage_is_isolated_on_cold_start_and_stale_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apps.db");
        let db = Database::open(&path).unwrap();
        let day = focuser_common::blocking_time::local_now().date_naive();
        let [bad, spent, healthy] = ["bad.exe", "spent.exe", "healthy.exe"].map(|name| {
            let app = Allowance::new(AllowanceMatch::AppExecutable(name.into()), 60, false);
            db.create_allowance(&app).unwrap();
            db.increment_allowance_usage_on(app.id, 5, day).unwrap();
            app
        });
        let old = db.app_allowance_statuses_on(day).unwrap();
        assert!(old.iter().all(|s| !s.exhausted));

        let other = Database::open(&path).unwrap();
        other
            .increment_allowance_usage_on(spent.id, 55, day)
            .unwrap();
        other
            .conn_lock()
            .unwrap()
            .execute(
                "UPDATE allowance_usage SET used_secs = 'invalid' WHERE allowance_id = ?1",
                [bad.id.to_string()],
            )
            .unwrap();
        for resident in [&db, &other] {
            let rows = resident.app_allowance_statuses_on(day).unwrap();
            assert_eq!(rows.len(), 3);
            for app in [&bad, &spent, &healthy] {
                let row = rows.iter().find(|s| s.allowance.id == app.id).unwrap();
                assert_eq!(row.exhausted, app.id != healthy.id);
                assert_eq!(row.remaining_secs, if row.exhausted { 0 } else { 55 });
            }
            assert!(Arc::ptr_eq(
                &rows,
                &resident.app_allowance_statuses_on(day).unwrap()
            ));
        }
        other
            .conn_lock()
            .unwrap()
            .execute(
                "UPDATE allowance_usage SET used_secs = 10 WHERE allowance_id = ?1",
                [bad.id.to_string()],
            )
            .unwrap();
        let fresh = db.app_allowance_statuses_on(day).unwrap();
        assert!(
            fresh
                .iter()
                .any(|s| s.allowance.id == bad.id && s.remaining_secs == 50)
        );

        // A statement failure must not publish a partial replacement.
        other
            .conn_lock()
            .unwrap()
            .execute_batch("ALTER TABLE allowance_usage RENAME TO offline")
            .unwrap();
        assert!(db.app_allowance_statuses_on(day).is_err());
        assert!(Arc::ptr_eq(&fresh, &db.last_app_allowance_statuses_on(day)));
    }

    #[test]
    fn allowance_writes_wait_for_commit_and_recover_after_reader_contention() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        let db = Database::open(&path).unwrap();
        let day = focuser_common::blocking_time::local_now().date_naive();
        let site = Allowance::new(AllowanceMatch::Domain("example.com".into()), 60, false);
        let app = Allowance::new(
            AllowanceMatch::AppExecutable("editor.exe".into()),
            60,
            false,
        );
        for a in [&site, &app] {
            db.create_allowance(a).unwrap();
            assert_eq!(db.increment_allowance_usage_on(a.id, 55, day).unwrap(), 55);
        }
        let tracker = crate::allowance::AllowanceTracker::new();
        db.conn_lock()
            .unwrap()
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        let reader = Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT * FROM allowance_usage")
            .unwrap();
        // In rollback journal mode the writer can produce a RETURNING row,
        // but this reader prevents the implicit transaction from committing.
        let website = db.increment_allowance_usage_on(site.id, 5, day);
        let application = tracker.credit_app_budget(&db, &app, day, 5);
        reader.execute_batch("COMMIT").unwrap();
        for a in [&site, &app] {
            assert_eq!(db.get_allowance_used_on(a.id, day).unwrap(), 55);
        }
        assert!(website.is_err(), "{website:?}");
        assert!(application.is_err(), "{application:?}");
        assert!(tracker.take_notifications().is_empty());
        assert!(!tracker.is_app_blocked("editor.exe", &db));

        assert_eq!(
            db.increment_allowance_usage_on(site.id, 5, day).unwrap(),
            60
        );
        tracker.credit_app_budget(&db, &app, day, 5).unwrap();
        assert_eq!(tracker.take_notifications().len(), 1);
        assert_eq!(db.record_app_allowance_usage(day, 5, &app).unwrap(), None);
        for a in [&site, &app] {
            assert_eq!(db.get_allowance_used_on(a.id, day).unwrap(), 60);
        }
    }

    #[test]
    fn failed_usage_read_preserves_exhausted_tracker_entries() {
        let db = Database::open_in_memory().unwrap();
        let item = Allowance::new(AllowanceMatch::Domain("example.com".into()), 90, false);
        db.create_allowance(&item).unwrap();
        db.increment_allowance_usage(item.id, 90).unwrap();
        let tracker = crate::allowance::AllowanceTracker::new();
        tracker.rebuild_from_db(&db).unwrap();
        db.conn_lock()
            .unwrap()
            .execute("UPDATE allowance_usage SET used_secs = 'invalid'", [])
            .unwrap();
        assert!(tracker.rebuild_from_db(&db).is_err());
        assert!(tracker.is_domain_blocked("sub.example.com", &db));
    }

    #[test]
    fn protected_allowance_reduction_keeps_usage_across_connections_and_days() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("focuser.db");
        let db = Database::open(&file).unwrap();
        for target in [
            AllowanceMatch::Domain("example.com".into()),
            AllowanceMatch::AppExecutable("reader.exe".into()),
            AllowanceMatch::AppPath(r"C:\Games\game.exe".into()),
            AllowanceMatch::AppWindowTitle("Project".into()),
            AllowanceMatch::AppFolder {
                path: r"C:\Games".into(),
                include_subfolders: false,
            },
            AllowanceMatch::AppFolder {
                path: r"C:\Games".into(),
                include_subfolders: true,
            },
        ] {
            let mut item = Allowance::new(target.clone(), 120, true);
            db.create_allowance(&item).unwrap();
            let scope = commitment();
            db.protect_allowance(item.id, &scope).unwrap();
            let day = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
            db.increment_allowance_usage_on(item.id, 85, day).unwrap();

            let second = Database::open(&file).unwrap();
            item.daily_limit_secs = 60;
            second.update_allowance(&item).unwrap();
            assert_eq!(db.get_allowance_used_on(item.id, day).unwrap(), 85);
            assert_eq!(
                db.get_allowance_used_on(item.id, day.succ_opt().unwrap())
                    .unwrap(),
                0
            );
            let stored = db.get_allowance(item.id).unwrap().unwrap();
            assert!(AllowanceStatus::new(stored, 85).exhausted);
            assert_eq!(
                db.allowance_protection(item.id).unwrap(),
                Some(scope.clone())
            );
            assert!(matches!(
                second.delete_allowance(item.id),
                Err(FocuserError::ProtectionActive(_))
            ));
            assert!(matches!(
                second.reset_allowance_usage_today(item.id),
                Err(FocuserError::ProtectionActive(_))
            ));
            assert!(matches!(
                second.create_allowance(&Allowance::new(target, 600, false)),
                Err(FocuserError::AllowanceConflict(_))
            ));
            db.unlock_allowance(item.id, &scope).unwrap();
            db.delete_allowance(item.id).unwrap();
        }
    }

    #[test]
    fn legacy_allowance_overlaps_fail_closed_in_enforcement() {
        let db = Database::open_in_memory().unwrap();
        let domain = Allowance::new(AllowanceMatch::Domain("sub.example.com".into()), 120, false);
        let parent = Allowance::new(AllowanceMatch::Domain("example.com".into()), 600, false);
        let title = Allowance::new(AllowanceMatch::AppWindowTitle("Project".into()), 120, false);
        let app = Allowance::new(AllowanceMatch::AppExecutable("reader.exe".into()), 60, true);
        for allowance in [&domain, &parent, &title, &app] {
            db.create_allowance(allowance).unwrap();
        }
        let scope = commitment();
        // Versions before the overlap guard could persist these combinations.
        {
            let conn = db.conn_lock().unwrap();
            for id in [domain.id, title.id] {
                conn.execute(
                    "UPDATE allowances SET protection = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&scope).unwrap(), id.to_string()],
                )
                .unwrap();
            }
        }
        let day = focuser_common::blocking_time::local_now().date_naive();
        assert_eq!(
            db.domain_budgets(day).unwrap(),
            [("sub.example.com".into(), true)]
        );
        let apps = db.app_allowance_statuses_on(day).unwrap();
        assert!(
            apps.iter()
                .find(|row| row.allowance.id == title.id)
                .unwrap()
                .exhausted
        );
        assert_eq!(db.get_allowance_used_today(title.id).unwrap(), 0);

        db.delete_allowance(parent.id).unwrap();
        db.delete_allowance(app.id).unwrap();
        assert_eq!(
            db.domain_budgets(day).unwrap(),
            [("sub.example.com".into(), false)]
        );
        assert!(!db.app_allowance_statuses_on(day).unwrap()[0].exhausted);
    }

    #[test]
    fn allowance_overlap_is_checked_on_lock_and_reenable() {
        let db = Database::open_in_memory().unwrap();
        let parent = Allowance::new(AllowanceMatch::Domain("example.com".into()), 120, false);
        let mut child =
            Allowance::new(AllowanceMatch::Domain("sub.example.com".into()), 600, false);
        db.create_allowance(&parent).unwrap();
        db.create_allowance(&child).unwrap();
        assert!(matches!(
            db.protect_allowance(parent.id, &commitment()),
            Err(FocuserError::AllowanceConflict(_))
        ));
        child.enabled = false;
        db.update_allowance(&child).unwrap();
        db.protect_allowance(parent.id, &commitment()).unwrap();
        child.enabled = true;
        assert!(matches!(
            db.update_allowance(&child),
            Err(FocuserError::AllowanceConflict(_))
        ));
        assert!(!db.get_allowance(child.id).unwrap().unwrap().enabled);
    }
}
