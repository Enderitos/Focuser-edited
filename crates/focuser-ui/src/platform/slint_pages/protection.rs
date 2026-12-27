//! Manual and scheduled list protection. The command layer owns lock setup and verification.
use super::super::MindfulContinuity;
use super::{Page, WebsitesWindow, feedback, model};
use crate::platform::slint_backend::execute;
use focuser_app::{Command, CommandResult, command::LockSetup};
use focuser_common::types::{BlockList, EntityId, Lock, new_id};
use slint::Model;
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
    id: EntityId,
    allowance: bool,
    started_at: chrono::DateTime<chrono::Utc>,
    scheduled: bool,
    stage: Stage,
    deadline: Option<Instant>,
    continuity: Option<MindfulContinuity>,
    before: u8,
    ticket: Option<EntityId>,
    blocks: blocks::Blocks,
}

#[path = "blocks.rs"]
mod blocks;

#[derive(Clone, Copy)]
enum Stage {
    Before,
    Reflect,
    Choose,
    StepAway,
    Puzzle,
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
            Self::Reflect => "reflect",
            Self::Choose => "choose",
            Self::StepAway => "step-away",
            Self::Puzzle => "puzzle",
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
        self.deadline = None;
        self.continuity = None;
        view.set_mindful_step(stage.name().into());
    }

    fn update_clock(&mut self, view: &WebsitesWindow, now: Instant, tick: bool) {
        let (duration, next) = match self.stage {
            Stage::Reflect => (Duration::from_secs(20), Stage::Choose),
            Stage::StepAway | Stage::Puzzle => (Duration::from_secs(180), Stage::After),
            _ => return,
        };
        let now_continuity = MindfulContinuity::now();
        if self
            .continuity
            .replace(now_continuity)
            .is_some_and(|prior| now_continuity.interrupted_since(prior))
        {
            self.deadline = None;
        }
        let remaining = if super::super::mindful_window_focused(view) {
            self.deadline
                .get_or_insert(now + duration)
                .saturating_duration_since(now)
        } else {
            self.deadline = None;
            duration
        };
        // Keep the timer armed until a tick can advance the stage.
        let seconds = (remaining.as_secs() as i32 + i32::from(remaining.subsec_nanos() != 0))
            .max(i32::from(!tick));
        if view.get_mindful_seconds() != seconds {
            view.set_mindful_seconds(seconds);
        }
        if tick && remaining.is_zero() {
            self.set_stage(view, next);
        }
    }

    fn publish_blocks(&self, view: &WebsitesWindow) {
        view.set_mindful_board(model(self.blocks.board()));
        view.set_mindful_pieces(model(self.blocks.pieces()));
        view.set_mindful_legal(model(self.blocks.legal()));
    }
}

fn type_protection_prefix(challenge: &str, response: &str, key: &str) -> (String, &'static str) {
    let mut response = response.to_owned();
    if key.is_empty() {
        response.pop();
    } else if let Some(character) = key.chars().next()
        && character.len_utf8() == key.len()
        && !character.is_control()
        && !('\u{e000}'..='\u{f8ff}').contains(&character)
    {
        // Slint encodes non-text keys in the private use area.
        response.push_str(key);
    }
    if challenge.starts_with(&response) {
        (response, "")
    } else {
        (
            String::new(),
            "Incorrect character. Start typing from the beginning.",
        )
    }
}

pub(super) fn remaining(list: &BlockList) -> String {
    list.temporary_unlock_until()
        .map_or_else(String::new, |end| {
            let seconds = (end - focuser_common::blocking_time::utc_now())
                .num_seconds()
                .max(0);
            format!(
                "Editing unlocked · {}:{:02} left",
                seconds / 60,
                seconds % 60
            )
        })
}

impl Page {
    pub(super) fn open_protection(&mut self, view: &WebsitesWindow, id: &str) {
        let Ok(id) = id.parse() else { return };
        if view.get_page() != 1 || self.list(id).is_none() {
            return;
        }
        if view.get_modal_active() || !self.load_list_status(view, false) {
            return;
        }
        let Some(list) = self.list(id) else {
            return;
        };
        if list.temporary_unlock_until().is_some() {
            self.apply(
                view,
                Command::RelockProtection { list_id: id },
                "Temporary unlock ended.",
            );
        } else {
            let setup_title =
                (!list.has_active_protection()).then(|| format!("Lock {}", list.name));
            self.protection_target = Some(id);
            if let Some(title) = setup_title {
                view.set_protection_title(title.into());
                view.set_protection_dialog(1);
            } else {
                self.start_mindful(view);
            }
        }
    }

    pub(super) fn open_allowance_protection(&mut self, view: &WebsitesWindow, id: &str) {
        let Ok(id) = id.parse::<EntityId>() else {
            return;
        };
        if !view.get_showing_allowances() || view.get_modal_active() {
            return;
        }
        let key = id.to_string();
        let row = view
            .get_allowance_rows()
            .iter()
            .find(|row| row.id.as_str() == key);
        let Some(row) = row.filter(|row| row.enabled) else {
            return;
        };
        let protection = match self.daily_protection_statuses() {
            Ok(scopes) => scopes.into_iter().find(|scope| scope.id == id),
            Err(error) => {
                view.set_allowance_action_error(error.to_string().into());
                return;
            }
        };
        if protection.as_ref().is_some_and(|scope| !scope.can_unlock) {
            self.refresh_allowances(view);
            return;
        }
        self.protection_target = Some(id);
        view.set_protection_allowance(true);
        if let Some(scope) = protection {
            self.begin_mindful(view, id, &row.target, scope.started_at, false);
        } else {
            view.set_protection_title(format!("Lock {}", row.target).into());
            view.set_protection_dialog(1);
        }
    }

    pub(super) fn start_mindful(&mut self, view: &WebsitesWindow) {
        let Some(list) = self
            .protection_target
            .or(self.selected)
            .and_then(|id| self.list(id))
        else {
            return;
        };
        if !list.enabled || list.effective_lock().is_none() || self.mindful.is_some() {
            return;
        }
        let manual = list.manual_protection();
        let Some(protection) = manual
            .cloned()
            .or_else(|| list.scheduled_protection_at(focuser_common::blocking_time::local_now()))
        else {
            return;
        };
        let (id, name, scheduled) = (list.id, list.name.clone(), manual.is_none());
        self.begin_mindful(view, id, &name, protection.started_at, scheduled);
    }

    fn begin_mindful(
        &mut self,
        view: &WebsitesWindow,
        id: EntityId,
        name: &str,
        started_at: chrono::DateTime<chrono::Utc>,
        scheduled: bool,
    ) {
        view.set_protection_title(format!("Mindful Unlock · {name}").into());
        view.set_mindful_scheduled(scheduled);
        view.set_mindful_step(Stage::Before.name().into());
        view.set_protection_notice("".into());
        view.set_protection_dialog(2);
        self.protection_target = Some(id);
        self.mindful = Some(Session {
            id,
            allowance: view.get_protection_allowance(),
            started_at,
            scheduled,
            stage: Stage::Before,
            deadline: None,
            continuity: None,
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
        if self.protection_target != Some(session.id) {
            return;
        }
        match (session.stage, action) {
            (_, "tick" | "window-focus") => session.update_clock(view, now, action == "tick"),
            (Stage::Before, "rate") if (0..=10).contains(&value) => {
                session.before = value as u8;
                view.set_mindful_before(value);
                view.set_mindful_prompt(
                    PROMPTS[new_id().as_u128() as usize % PROMPTS.len()].into(),
                );
                session.set_stage(view, Stage::Reflect);
                session.update_clock(view, now, false);
            }
            (Stage::Choose, "step-away" | "puzzle") => {
                let stage = if action == "puzzle" {
                    session.blocks.deal(new_id().as_u128());
                    session.publish_blocks(view);
                    Stage::Puzzle
                } else {
                    Stage::StepAway
                };
                session.set_stage(view, stage);
                session.update_clock(view, now, false);
            }
            (Stage::Puzzle, "place")
                if session.deadline.is_some_and(|deadline| now < deadline)
                    && super::super::mindful_window_focused(view)
                    && (0..192).contains(&value) =>
            {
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
            (Stage::Confirm, "back") if !session.allowance => {
                session.set_stage(view, Stage::Duration)
            }
            _ => {}
        }
    }

    fn prepare_protection_unlock(&mut self, view: &WebsitesWindow) {
        let Some(session) = &self.mindful else { return };
        let request = if session.allowance {
            let scopes = match self.daily_protection_statuses() {
                Ok(scopes) => scopes,
                Err(error) => {
                    view.set_protection_notice(error.to_string().into());
                    return;
                }
            };
            scopes
                .into_iter()
                .find(|scope| {
                    scope.id == session.id
                        && scope.started_at == session.started_at
                        && scope.can_unlock
                })
                .map(|scope| {
                    scope
                        .typing_challenge
                        .then_some(Command::RequestAllowanceUnlockChallenge {
                            id: session.id,
                            started_at: session.started_at,
                        })
                })
        } else {
            self.list(session.id).and_then(|list| {
                let manual = list.manual_protection();
                let started_at = manual.map(|p| p.started_at).or_else(|| {
                    list.scheduled_protection_at(focuser_common::blocking_time::local_now())
                        .map(|p| p.started_at)
                });
                if started_at != Some(session.started_at) || manual.is_none() != session.scheduled {
                    return None;
                }
                list.effective_lock().map(|lock| {
                    matches!(lock, Lock::RandomText { .. })
                        .then_some(Command::RequestUnlockChallenge { list_id: list.id })
                })
            })
        };
        let Some(request) = request else {
            view.set_protection_notice(
                "This lock has changed or ended. Close this dialog and reopen protection.".into(),
            );
            return;
        };
        let challenge = match request {
            Some(command) => match execute(&self.state, command) {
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
            None => String::new(),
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
        let allowance = view.get_protection_allowance();
        let result = (|| {
            let duration_minutes = duration_minutes(duration)?;
            let lock = lock?;
            let command = if allowance {
                Command::ProtectAllowance {
                    id: list_id,
                    duration_minutes,
                    lock,
                }
            } else {
                Command::EnableProtection {
                    list_id,
                    duration_minutes,
                    prevent_uninstall,
                    prevent_service_stop,
                    prevent_modification,
                    lock,
                }
            };
            execute(&self.state, command)?;
            Ok(())
        })();
        self.finish_protection(
            view,
            result,
            if allowance {
                "Allowance locked."
            } else {
                "Block list locked."
            },
        );
    }

    pub(super) fn type_protection_challenge(&self, view: &WebsitesWindow, key: &str) {
        let challenge = view.get_protection_challenge();
        if challenge.is_empty()
            || !self
                .mindful
                .as_ref()
                .is_some_and(|session| matches!(session.stage, Stage::Verify))
        {
            return;
        }
        let (response, notice) =
            type_protection_prefix(&challenge, &view.get_protection_response(), key);
        view.set_protection_response(response.into());
        view.set_protection_notice(notice.into());
    }

    pub(super) fn unlock_protection(&mut self, view: &WebsitesWindow, response: &str) {
        let Some(session) = self.mindful.as_mut() else {
            return;
        };
        let challenge = view.get_protection_challenge();
        if self.protection_target != Some(session.id)
            || !matches!(session.stage, Stage::Verify)
            || response.is_empty()
            || (!challenge.is_empty()
                && (response != challenge.as_str()
                    || response != view.get_protection_response().as_str()))
        {
            return;
        }
        let command = if session.allowance {
            Command::AuthorizeAllowanceUnlock {
                id: session.id,
                started_at: session.started_at,
                response: response.into(),
            }
        } else {
            Command::AuthorizeProtectionUnlock {
                list_id: session.id,
                scheduled: session.scheduled,
                started_at: session.started_at,
                response: response.into(),
            }
        };
        let result = execute(&self.state, command);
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
                session.set_stage(
                    view,
                    if session.allowance {
                        Stage::Confirm
                    } else {
                        Stage::Duration
                    },
                );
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
        if self.protection_target != Some(session.id) {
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
                let allowance = view.get_protection_allowance();
                self.close_protection(view);
                if allowance {
                    self.refresh_allowances(view);
                } else {
                    feedback(view, message, false);
                    self.refresh(view);
                }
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
        view.set_protection_allowance(false);
        view.set_protection_title("".into());
        view.set_protection_response("".into());
        view.set_protection_challenge("".into());
        view.set_protection_notice("".into());
    }
}
