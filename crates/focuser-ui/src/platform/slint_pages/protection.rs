//! Manual and scheduled list protection. The command layer owns lock setup and verification.
use super::{Page, WebsitesWindow, feedback, model, schedule};
use crate::platform::slint_backend::execute;
use focuser_app::{Command, CommandResult, command::LockSetup};
use focuser_common::types::{BlockList, EntityId, Lock, new_id};
use std::time::{Duration, Instant};

pub(super) fn lock_setup(
    method: i32,
    length: &str,
    password: &str,
) -> anyhow::Result<Option<LockSetup>> {
    match method {
        0 => Ok(Some(LockSetup::RandomText {
            length: length
                .parse()
                .map_err(|_| anyhow::anyhow!("Enter the typing challenge length in characters."))?,
        })),
        1 if !password.trim().is_empty() => Ok(Some(LockSetup::Password {
            password: password.into(),
        })),
        2 => Ok(None),
        _ => anyhow::bail!("Choose a valid unlock method."),
    }
}

pub(super) fn duration_minutes(duration: &str) -> anyhow::Result<Option<u32>> {
    match duration.trim() {
        "" => Ok(None),
        value => {
            Ok(Some(value.parse().map_err(|_| {
                anyhow::anyhow!("Enter a whole number of minutes.")
            })?))
        }
    }
}

const PROMPTS: [&str; 6] = [
    "What did you want to finish before opening this list?",
    "If you leave the list locked, what could you do with the next ten minutes?",
    "What would make it easier to pick up your work again?",
    "What changed just before you wanted to unlock?",
    "Which part of your task would feel good to finish first?",
    "How would you like to feel when you step away from your screen?",
];

pub(super) struct Session {
    list_id: EntityId,
    started_at: chrono::DateTime<chrono::Utc>,
    scheduled: bool,
    stage: Stage,
    before: u8,
    ticket: Option<EntityId>,
    blocks: blocks::Blocks,
}

#[path = "blocks.rs"]
mod blocks;

#[derive(Clone, Copy)]
enum Stage {
    Before,
    Reflect(Instant),
    Choose,
    StepAway(Instant),
    Puzzle(Instant),
    After,
    Results,
    Verify,
    Duration,
    Confirm,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::Reflect(_) => "reflect",
            Self::Choose => "choose",
            Self::StepAway(_) => "step-away",
            Self::Puzzle(_) => "puzzle",
            Self::After => "after",
            Self::Results => "results",
            Self::Verify => "verify",
            Self::Duration => "duration",
            Self::Confirm => "confirm",
        }
    }
}

impl Session {
    fn set_stage(&mut self, view: &WebsitesWindow, stage: Stage) {
        self.stage = stage;
        view.set_mindful_step(stage.name().into());
    }

    fn update_clock(&mut self, view: &WebsitesWindow, now: Instant) {
        let (deadline, next) = match self.stage {
            Stage::Reflect(deadline) => (deadline, Stage::Choose),
            Stage::StepAway(deadline) | Stage::Puzzle(deadline) => (deadline, Stage::After),
            _ => return,
        };
        let remaining = deadline.saturating_duration_since(now);
        let seconds = remaining.as_secs() as i32 + i32::from(remaining.subsec_nanos() != 0);
        if view.get_mindful_seconds() != seconds {
            view.set_mindful_seconds(seconds);
        }
        if remaining.is_zero() {
            self.set_stage(view, next);
        }
    }

    fn publish_blocks(&self, view: &WebsitesWindow) {
        view.set_mindful_board(model(self.blocks.board()));
        view.set_mindful_pieces(model(self.blocks.pieces()));
        view.set_mindful_legal(model(self.blocks.legal()));
    }
}

pub(super) fn remaining(list: &BlockList) -> String {
    list.temporary_unlock_until()
        .map_or_else(String::new, |end| {
            let seconds = (end - chrono::Utc::now()).num_seconds().max(0);
            format!("Unlocked · {}:{:02} left", seconds / 60, seconds % 60)
        })
}

impl Page {
    pub(super) fn open_protection(&mut self, view: &WebsitesWindow, id: &str) {
        let Ok(id) = id.parse() else { return };
        if view.get_page() != 1 || !self.lists.iter().any(|list| list.id == id) {
            return;
        }
        if view.get_modal_active() || !self.load_list_status(view) {
            return;
        }
        let Some(list) = self.lists.iter().find(|list| list.id == id) else {
            return;
        };
        if list.temporary_unlock_until().is_some() {
            self.apply(
                view,
                Command::RelockProtection { list_id: id },
                "Temporary unlock ended.",
            );
        } else {
            self.protection_target = Some(id);
            if !list.has_active_protection() {
                view.set_protection_title(format!("Lock {}", list.name).into());
                view.set_protection_dialog(1);
            } else {
                self.start_mindful(view);
            }
        }
    }

    pub(super) fn start_mindful(&mut self, view: &WebsitesWindow) {
        let Some(list) = self
            .lists
            .iter()
            .find(|list| Some(list.id) == self.protection_target.or(self.selected))
        else {
            return;
        };
        if !list.enabled || list.effective_lock().is_none() || self.mindful.is_some() {
            return;
        }
        let manual = list.manual_protection();
        let Some(protection) = manual
            .cloned()
            .or_else(|| list.scheduled_protection_at(chrono::Local::now()))
        else {
            return;
        };
        view.set_protection_title(format!("Mindful Unlock · {}", list.name).into());
        view.set_mindful_scheduled(manual.is_none());
        view.set_mindful_step(Stage::Before.name().into());
        view.set_protection_notice("".into());
        view.set_protection_dialog(2);
        self.protection_target = Some(list.id);
        self.mindful = Some(Session {
            list_id: list.id,
            started_at: protection.started_at,
            scheduled: manual.is_none(),
            stage: Stage::Before,
            before: 0,
            ticket: None,
            blocks: blocks::Blocks::default(),
        });
    }

    pub(super) fn mindful_action(
        &mut self,
        view: &WebsitesWindow,
        action: &str,
        value: i32,
        now: Instant,
    ) {
        let Some(session) = self.mindful.as_mut() else {
            return;
        };
        if self.protection_target != Some(session.list_id) {
            return;
        }
        match (session.stage, action) {
            (_, "tick") => session.update_clock(view, now),
            (Stage::Before, "rate") if (0..=10).contains(&value) => {
                session.before = value as u8;
                view.set_mindful_before(value);
                view.set_mindful_prompt(
                    PROMPTS[new_id().as_u128() as usize % PROMPTS.len()].into(),
                );
                view.set_mindful_seconds(20);
                session.set_stage(view, Stage::Reflect(now + Duration::from_secs(20)));
            }
            (Stage::Choose, "step-away" | "puzzle") => {
                let deadline = now + Duration::from_secs(180);
                let stage = if action == "puzzle" {
                    session.blocks.deal(new_id().as_u128());
                    session.publish_blocks(view);
                    Stage::Puzzle(deadline)
                } else {
                    Stage::StepAway(deadline)
                };
                view.set_mindful_seconds(180);
                session.set_stage(view, stage);
            }
            (Stage::Puzzle(deadline), "place") if now < deadline && (0..192).contains(&value) => {
                if session.blocks.place(value as usize, || new_id().as_u128()) {
                    session.publish_blocks(view);
                }
            }
            (Stage::After, "rate") if (0..=10).contains(&value) => {
                view.set_mindful_after(value);
                let history = match execute(
                    &self.state,
                    Command::RecordMindfulRatings {
                        before: session.before,
                        after: value as u8,
                    },
                ) {
                    Ok(CommandResult::Setting(Some(avg))) => {
                        format!("Average change in previous sessions   {avg} points")
                    }
                    Ok(_) => "Your average appears after three previous sessions.".into(),
                    Err(_) => "Local history is unavailable.".into(),
                };
                view.set_mindful_history(history.into());
                session.set_stage(view, Stage::Results);
            }
            (Stage::Results, "continue") => self.prepare_protection_unlock(view),
            (Stage::Duration, "permanent") => {
                view.set_protection_notice("".into());
                session.set_stage(view, Stage::Confirm);
            }
            (Stage::Confirm, "back") => session.set_stage(view, Stage::Duration),
            _ => {}
        }
    }

    fn prepare_protection_unlock(&mut self, view: &WebsitesWindow) {
        let Some(list) = self
            .lists
            .iter()
            .find(|list| Some(list.id) == self.protection_target)
        else {
            return;
        };
        // A short commitment can end during the break. Don't ask for a
        // password for an expired lock or switch silently to the next lock.
        let Some(session) = &self.mindful else { return };
        let manual = list.manual_protection();
        let started_at = manual.map(|p| p.started_at).or_else(|| {
            list.scheduled_protection_at(chrono::Local::now())
                .map(|p| p.started_at)
        });
        if session.list_id != list.id
            || started_at != Some(session.started_at)
            || manual.is_none() != session.scheduled
        {
            view.set_protection_notice(
                "This lock has changed or ended. Close and refresh to see current protection."
                    .into(),
            );
            return;
        }
        let challenge = match list.effective_lock() {
            Some(Lock::RandomText { .. }) => match execute(
                &self.state,
                Command::RequestUnlockChallenge { list_id: list.id },
            ) {
                Ok(CommandResult::Text(challenge)) => challenge,
                Err(error) => {
                    view.set_protection_notice(error.to_string().into());
                    return;
                }
                _ => {
                    view.set_protection_notice("Unexpected unlock challenge response.".into());
                    return;
                }
            },
            Some(Lock::Password { .. }) => String::new(),
            None => return,
        };
        if let Some(session) = self.mindful.as_mut() {
            session.set_stage(view, Stage::Verify);
        }
        view.set_protection_challenge(challenge.into());
        view.set_protection_response("".into());
        view.set_protection_notice("".into());
        view.set_protection_dialog(2);
    }

    pub(super) fn save_protection(
        &mut self,
        view: &WebsitesWindow,
        duration: &str,
        lock: anyhow::Result<Option<LockSetup>>,
        [
            prevent_uninstall,
            prevent_service_stop,
            prevent_modification,
        ]: [bool; 3],
    ) {
        let Some(list_id) = self
            .protection_target
            .filter(|_| view.get_protection_dialog() == 1)
        else {
            return;
        };
        let result = (|| {
            execute(
                &self.state,
                Command::EnableProtection {
                    list_id,
                    duration_minutes: duration_minutes(duration)?,
                    prevent_uninstall,
                    prevent_service_stop,
                    prevent_modification,
                    lock: lock?,
                },
            )?;
            Ok(())
        })();
        self.finish_protection(view, result, "Block list locked.");
    }

    pub(super) fn type_protection_challenge(&self, view: &WebsitesWindow, key: &str) {
        let (response, notice) = schedule::type_challenge(
            &view.get_protection_challenge(),
            &view.get_protection_response(),
            key,
        );
        view.set_protection_response(response.into());
        view.set_protection_notice(notice.into());
    }

    pub(super) fn unlock_protection(&mut self, view: &WebsitesWindow, response: &str) {
        let Some(session) = self.mindful.as_mut() else {
            return;
        };
        let challenge = view.get_protection_challenge();
        if self.protection_target != Some(session.list_id)
            || !matches!(session.stage, Stage::Verify)
            || response.is_empty()
            || (!challenge.is_empty()
                && (response != challenge.as_str()
                    || response != view.get_protection_response().as_str()))
        {
            return;
        }
        let result = execute(
            &self.state,
            Command::AuthorizeProtectionUnlock {
                list_id: session.list_id,
                scheduled: session.scheduled,
                started_at: session.started_at,
                response: response.into(),
            },
        );
        match result {
            Ok(CommandResult::Text(ticket)) => {
                let Ok(ticket) = ticket.parse() else {
                    view.set_protection_notice("Invalid authorization response.".into());
                    return;
                };
                session.ticket = Some(ticket);
                view.set_protection_notice("".into());
                view.set_protection_response("".into());
                view.set_protection_challenge("".into());
                session.set_stage(view, Stage::Duration);
            }
            Err(error) => {
                if !challenge.is_empty() {
                    // A consumed or expired typing challenge cannot be retried.
                    session.set_stage(view, Stage::Results);
                    self.prepare_protection_unlock(view);
                }
                view.set_protection_notice(error.to_string().into());
            }
            _ => view.set_protection_notice("Unexpected authorization response.".into()),
        }
    }

    pub(super) fn confirm_unlock(
        &mut self,
        view: &WebsitesWindow,
        duration: &str,
        permanent: bool,
    ) {
        let Some(session) = self.mindful.as_mut() else {
            return;
        };
        if self.protection_target != Some(session.list_id) {
            return;
        }
        let minutes = match (session.stage, permanent) {
            (Stage::Duration, false) => match duration.trim().parse::<u32>() {
                Ok(minutes) if minutes > 0 => Some(minutes),
                _ => {
                    view.set_protection_notice("Enter a positive whole number of minutes.".into());
                    return;
                }
            },
            (Stage::Confirm, true) => None,
            _ => return,
        };
        let Some(ticket) = session.ticket.take() else {
            return;
        };
        let result = execute(
            &self.state,
            Command::ConfirmProtectionUnlock {
                ticket,
                minutes,
                permanent,
            },
        );
        if let Err(error) = result {
            session.set_stage(view, Stage::Results);
            view.set_protection_notice(error.to_string().into());
            return;
        }
        self.finish_protection(
            view,
            Ok(()),
            "Unlock confirmed. Blocking settings are unchanged.",
        );
    }

    fn finish_protection(
        &mut self,
        view: &WebsitesWindow,
        result: anyhow::Result<()>,
        message: &str,
    ) {
        match result {
            Ok(()) => {
                self.close_protection(view);
                feedback(view, message, false);
                self.refresh(view);
            }
            Err(error) if view.get_protection_dialog() != 0 => {
                view.set_protection_notice(error.to_string().into());
            }
            Err(error) => feedback(view, &error.to_string(), true),
        }
    }

    pub(super) fn close_protection(&mut self, view: &WebsitesWindow) {
        self.protection_target = None;
        if let Some(ticket) = self.mindful.take().and_then(|session| session.ticket) {
            let _ = execute(&self.state, Command::CancelProtectionUnlock { ticket });
        }
        view.set_mindful_seconds(0);
        view.set_mindful_step("".into());
        view.set_mindful_before(0);
        view.set_mindful_after(0);
        view.set_mindful_history("".into());
        view.set_mindful_prompt("".into());
        view.set_mindful_board(model(Vec::new()));
        view.set_mindful_pieces(model(Vec::new()));
        view.set_mindful_legal(model(Vec::new()));
        view.set_protection_dialog(0);
        view.set_protection_title("".into());
        view.set_protection_response("".into());
        view.set_protection_challenge("".into());
        view.set_protection_notice("".into());
    }
}
