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
    deadline: Option<Instant>,
    ticket: Option<EntityId>,
    lights: [bool; 9],
}

impl Session {
    // Each tap affects a cross. Scramble by playing legal moves from the goal,
    // so every board has a solution (the same taps in reverse).
    fn tap(&mut self, cell: usize) {
        for (index, light) in self.lights.iter_mut().enumerate() {
            if (index / 3).abs_diff(cell / 3) + (index % 3).abs_diff(cell % 3) <= 1 {
                *light = !*light;
            }
        }
    }

    fn new_board(&mut self) {
        self.lights.fill(false);
        let moves = new_id().as_u128();
        for i in 0..9 {
            if moves & (1 << i) != 0 {
                self.tap(i);
            }
        }
        if !self.lights.contains(&true) {
            self.tap(4);
        }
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
        self.select(view, Some(id));
        self.refresh(view);
        let Some(list) = self.selected_list() else {
            return;
        };
        if list.temporary_unlock_until().is_some() {
            self.apply(
                view,
                Command::RelockProtection { list_id: id },
                "Temporary unlock ended.",
            );
        } else if !list.has_active_protection() {
            view.set_protection_title(format!("Lock {}", list.name).into());
            view.set_protection_dialog(1);
        } else {
            self.start_mindful(view);
        }
    }

    pub(super) fn start_mindful(&mut self, view: &WebsitesWindow) {
        let Some(list) = self.selected_list() else {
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
        view.set_mindful_step("before".into());
        view.set_protection_notice("".into());
        view.set_protection_dialog(2);
        self.mindful = Some(Session {
            list_id: list.id,
            started_at: protection.started_at,
            deadline: None,
            ticket: None,
            lights: [false; 9],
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
        match (view.get_mindful_step().as_str(), action) {
            ("before", "rate") if (0..=10).contains(&value) => {
                view.set_mindful_before(value);
                view.set_mindful_prompt(
                    PROMPTS[new_id().as_u128() as usize % PROMPTS.len()].into(),
                );
                view.set_mindful_seconds(20);
                session.deadline = Some(now + Duration::from_secs(20));
                view.set_mindful_step("reflect".into());
            }
            ("reflect" | "move" | "puzzle" | "solved", "tick") => {
                let Some(end) = session.deadline else { return };
                let left = end.saturating_duration_since(now).as_secs_f64().ceil() as i32;
                view.set_mindful_seconds(left);
                if left == 0 {
                    session.deadline = None;
                    view.set_mindful_step(
                        if view.get_mindful_step() == "reflect" {
                            "choose"
                        } else {
                            "after"
                        }
                        .into(),
                    );
                }
            }
            ("choose", "move" | "puzzle") => {
                if action == "puzzle" {
                    session.new_board();
                    view.set_mindful_lights(model(session.lights.to_vec()));
                }
                session.deadline = Some(now + Duration::from_secs(180));
                view.set_mindful_seconds(180);
                view.set_mindful_step(action.into());
            }
            ("puzzle", "tap") if (0..9).contains(&value) => {
                session.tap(value as usize);
                view.set_mindful_lights(model(session.lights.to_vec()));
                if !session.lights.contains(&true) {
                    view.set_mindful_step("solved".into());
                }
            }
            ("solved", "again") => {
                session.new_board();
                view.set_mindful_lights(model(session.lights.to_vec()));
                view.set_mindful_step("puzzle".into());
            }
            ("after", "rate") if (0..=10).contains(&value) => {
                view.set_mindful_after(value);
                let history = match execute(
                    &self.state,
                    Command::RecordMindfulRatings {
                        before: view.get_mindful_before() as u8,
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
                view.set_mindful_step("results".into());
            }
            ("results", "continue") => self.prepare_protection_unlock(view),
            ("duration", "permanent") => {
                view.set_protection_notice("".into());
                view.set_mindful_step("confirm".into());
            }
            ("confirm", "back") => view.set_mindful_step("duration".into()),
            _ => {}
        }
    }

    fn prepare_protection_unlock(&self, view: &WebsitesWindow) {
        let Some(list) = self.selected_list() else {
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
            || manual.is_none() != view.get_mindful_scheduled()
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
        view.set_mindful_step("verify".into());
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
        let Some(list_id) = self.selected.filter(|_| view.get_protection_dialog() == 1) else {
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
        if view.get_mindful_step() != "verify"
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
                scheduled: view.get_mindful_scheduled(),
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
                view.set_mindful_step("duration".into());
            }
            Err(error) => {
                if !challenge.is_empty() {
                    // A consumed or expired typing challenge cannot be retried.
                    view.set_mindful_step("results".into());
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
        let minutes = match (view.get_mindful_step().as_str(), permanent) {
            ("duration", false) => match duration.trim().parse::<u32>() {
                Ok(minutes) if minutes > 0 => Some(minutes),
                _ => {
                    view.set_protection_notice("Enter a positive whole number of minutes.".into());
                    return;
                }
            },
            ("confirm", true) => None,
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
            view.set_mindful_step("results".into());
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
        if let Some(ticket) = self.mindful.take().and_then(|session| session.ticket) {
            let _ = execute(&self.state, Command::CancelProtectionUnlock { ticket });
        }
        view.set_mindful_seconds(0);
        view.set_mindful_step("".into());
        view.set_mindful_before(0);
        view.set_mindful_after(0);
        view.set_mindful_history("".into());
        view.set_protection_dialog(0);
        view.set_protection_title("".into());
        view.set_protection_response("".into());
        view.set_protection_challenge("".into());
        view.set_protection_notice("".into());
    }
}
