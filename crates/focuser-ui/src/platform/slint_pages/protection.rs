//! Manual list protection. The command layer owns lock setup and verification.
use super::{Page, WebsitesWindow, feedback, schedule};
use crate::platform::slint_backend::execute;
use focuser_app::{Command, CommandResult, command::LockSetup};
use focuser_common::types::Lock;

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
        if !list.has_active_protection() {
            view.set_protection_title(format!("Lock {}", list.name).into());
            view.set_protection_dialog(1);
        } else if list.manual_protection().is_some() {
            self.prepare_protection_unlock(view);
        }
    }

    fn prepare_protection_unlock(&self, view: &WebsitesWindow) {
        let Some(list) = self.selected_list() else {
            return;
        };
        let challenge = match list.effective_lock() {
            Some(Lock::RandomText { .. }) => match execute(
                &self.state,
                Command::RequestUnlockChallenge { list_id: list.id },
            ) {
                Ok(CommandResult::Text(challenge)) => challenge,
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
        view.set_protection_title(format!("Unlock {}", list.name).into());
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
        let Some(list_id) = self.selected.filter(|_| view.get_protection_dialog() == 2) else {
            return;
        };
        let challenge = view.get_protection_challenge();
        if response.is_empty() || (!challenge.is_empty() && response != challenge.as_str()) {
            return;
        }
        let result = execute(
            &self.state,
            Command::UnlockProtection {
                list_id,
                response: response.into(),
            },
        )
        .map(|_| ())
        .map_err(anyhow::Error::from);
        if result.is_err() && !challenge.is_empty() {
            // A consumed or expired challenge must be requested again from the engine.
            self.close_protection(view);
            self.prepare_protection_unlock(view);
        }
        self.finish_protection(view, result, "Block list unlocked.");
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

    pub(super) fn close_protection(&self, view: &WebsitesWindow) {
        view.set_protection_dialog(0);
        view.set_protection_title("".into());
        view.set_protection_response("".into());
        view.set_protection_challenge("".into());
        view.set_protection_notice("".into());
    }
}
