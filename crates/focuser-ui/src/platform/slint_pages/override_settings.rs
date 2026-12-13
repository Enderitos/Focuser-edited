//! Per-list override configuration and its independent native protection.
use super::{Page, WebsitesWindow, feedback};
use focuser_app::{Command, CommandResult, command::LockSetup, execute};
use focuser_common::types::Lock;

impl Page {
    pub(super) fn publish_override_settings(&self, view: &WebsitesWindow) {
        if view.get_page() != 3 {
            return;
        }
        let Some(list) = self.selected_list() else {
            return;
        };
        let config = list.intentional_override.as_ref();
        let protection = list
            .intentional_override_protection
            .as_ref()
            .filter(|p| p.is_active());
        view.set_override_configured(config.is_some());
        view.set_override_enabled(config.is_some_and(|config| config.enabled));
        view.set_override_question(config.map_or("", |config| config.question.as_str()).into());
        view.set_override_locked(protection.is_some());
        view.set_override_list_locked(
            list.is_modification_protected() || self.focus_lock == Some(list.id),
        );
        view.set_override_unlockable(protection.is_some_and(|p| p.lock.is_some()));
        view.set_override_protection(
            match protection {
                Some(protection) => match protection.protection.expires_at {
                    Some(end) => format!(
                        "Locked until {}.",
                        end.with_timezone(&chrono::Local)
                            .format("%a %Y-%m-%d %H:%M")
                    ),
                    None => "Locked until unlocked.".into(),
                },
                None if view.get_override_list_locked() => {
                    "This block list is currently protected.".into()
                }
                None => "Override settings are currently unlocked.".into(),
            }
            .into(),
        );
    }

    pub(super) fn protect_override_settings(
        &mut self,
        view: &WebsitesWindow,
        method: i32,
        duration: &str,
        length: &str,
        password: &str,
    ) {
        let Some(list_id) = self.selected else { return };
        let duration_minutes = match duration.trim() {
            "" => None,
            duration => match duration.parse::<u32>() {
                Ok(minutes) => Some(minutes),
                Err(_) => {
                    feedback(
                        view,
                        "Enter a whole number of minutes or leave the duration blank.",
                        true,
                    );
                    return;
                }
            },
        };
        let lock = match method {
            0 => None,
            1 => Some(LockSetup::Password {
                password: password.into(),
            }),
            2 => {
                let Ok(length) = length.parse::<u32>() else {
                    feedback(
                        view,
                        "Enter the typing challenge length in characters.",
                        true,
                    );
                    return;
                };
                Some(LockSetup::RandomText { length })
            }
            _ => return,
        };
        self.apply(
            view,
            Command::ProtectIntentionalOverride {
                list_id,
                duration_minutes,
                lock,
            },
            "Override settings locked.",
        );
    }

    pub(super) fn prepare_override_unlock(&self, view: &WebsitesWindow) {
        let Some(list) = self.selected_list() else {
            return;
        };
        let lock = list
            .intentional_override_protection
            .as_ref()
            .filter(|p| p.is_active())
            .and_then(|p| p.lock.as_ref());
        let challenge = match lock {
            Some(Lock::RandomText { .. }) => match execute(
                &self.state,
                Command::RequestIntentionalOverrideUnlockChallenge { list_id: list.id },
            ) {
                Ok(CommandResult::Text(text)) => text,
                Err(error) => {
                    feedback(view, &error.to_string(), true);
                    return;
                }
                _ => {
                    feedback(view, "Unexpected unlock challenge response.", true);
                    return;
                }
            },
            Some(Lock::Password { .. }) => String::new(),
            None => return,
        };
        view.set_override_challenge(challenge.into());
        view.set_override_response("".into());
        view.set_override_notice("".into());
        view.set_override_unlocking(true);
    }

    pub(super) fn unlock_override_settings(&mut self, view: &WebsitesWindow, response: &str) {
        let Some(list_id) = self.selected else { return };
        let challenge = view.get_override_challenge();
        if !view.get_override_unlocking()
            || (!challenge.is_empty() && response != challenge.as_str())
        {
            return;
        }
        let command = Command::UnlockIntentionalOverride {
            list_id,
            response: response.into(),
        };
        match execute(&self.state, command) {
            Ok(_) => {
                self.close_override_unlock(view);
                feedback(view, "Override settings unlocked.", false);
                self.refresh(view);
            }
            Err(error) => {
                if !challenge.is_empty() {
                    self.prepare_override_unlock(view);
                }
                view.set_override_notice(error.to_string().into());
            }
        }
    }

    pub(super) fn close_override_unlock(&self, view: &WebsitesWindow) {
        view.set_override_unlocking(false);
        view.set_override_challenge("".into());
        view.set_override_response("".into());
        view.set_override_notice("".into());
    }
}
