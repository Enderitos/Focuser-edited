//! Commands shared by the Slint client and the resident enforcement owner.
use super::{slint_process::Client, tray};
use crate::{AppState, autostart, sound};
use focuser_app::{Command, CommandResult};
use focuser_common::types::{BlockList, EntityId};
use focuser_core::intentional_override::{OverrideReply, OverrideRequest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(test)]
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Command(Box<Command>),
    Override(Override),
    OverrideSites { from_extension: bool },
    OverrideGrants,
    AllowanceLists,
    Settings,
    SetStartup(bool),
    ClassicSchedule(EntityId),
    ClassicWebsites,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Override {
    Question {
        url: String,
    },
    Answer {
        url: String,
        list_id: EntityId,
        answer: String,
    },
    Grant {
        url: String,
        list_id: EntityId,
        ticket: EntityId,
        minutes: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) enum OverrideResult {
    Unavailable,
    AlreadyActive {
        hostname: String,
        expires_at_ms: i64,
        still_blocked: bool,
    },
    Question {
        list_id: EntityId,
        list_name: String,
        question: String,
    },
    IncorrectAnswer,
    Verified {
        ticket: EntityId,
    },
    InvalidDuration,
    Granted,
}

impl From<OverrideReply> for OverrideResult {
    fn from(reply: OverrideReply) -> Self {
        match reply {
            OverrideReply::Unavailable => Self::Unavailable,
            OverrideReply::AlreadyActive {
                hostname,
                expires_at_ms,
                still_blocked,
            } => Self::AlreadyActive {
                hostname,
                expires_at_ms,
                still_blocked,
            },
            OverrideReply::Question {
                list_id,
                list_name,
                question,
            } => Self::Question {
                list_id,
                list_name,
                question,
            },
            OverrideReply::IncorrectAnswer => Self::IncorrectAnswer,
            OverrideReply::Verified { ticket } => Self::Verified { ticket },
            OverrideReply::InvalidDuration => Self::InvalidDuration,
            OverrideReply::Granted => Self::Granted,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct SettingsStatus {
    pub locked: bool,
    pub startup_locked: bool,
    pub restore_locked: bool,
    pub startup: Option<bool>,
    pub recovery: String,
}

pub(super) enum ClassicRequest {
    Websites,
    Schedule(EntityId),
}

pub(super) type Reply = Result<serde_json::Value, String>;

pub(super) enum Backend {
    Child(Client),
    #[cfg(test)]
    Local(Arc<AppState>, std::sync::mpsc::SyncSender<ClassicRequest>),
}

impl Backend {
    #[cfg(test)]
    pub(super) fn local(
        state: Arc<AppState>,
        classic: std::sync::mpsc::SyncSender<ClassicRequest>,
    ) -> Arc<Self> {
        Arc::new(Self::Local(state, classic))
    }

    pub(super) fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T, String> {
        let reply = match self {
            Self::Child(client) => client.call(request),
            #[cfg(test)]
            Self::Local(state, classic) => dispatch(state, request, classic),
        }?;
        serde_json::from_value(reply).map_err(|error| error.to_string())
    }
}

pub(super) fn execute(state: &Backend, command: Command) -> anyhow::Result<CommandResult> {
    state
        .call(Request::Command(Box::new(command)))
        .map_err(anyhow::Error::msg)
}

fn reply<T: Serialize>(value: T) -> Reply {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

pub(super) fn dispatch(
    state: &AppState,
    request: Request,
    classic: &std::sync::mpsc::SyncSender<ClassicRequest>,
) -> Reply {
    match request {
        Request::Command(command) => {
            if !allowed(&command) {
                return Err("That command is unavailable to the desktop window.".into());
            }
            let refresh_tray = matches!(
                command.as_ref(),
                Command::DeleteBlockList { .. }
                    | Command::ToggleBlockList { .. }
                    | Command::UpdateSchedule { .. }
                    | Command::SetIntentionalOverride { .. }
                    | Command::ImportConfiguration { .. }
                    | Command::DeleteAllData
            );
            let response =
                focuser_app::execute(state, *command).map_err(|error| error.to_string())?;
            if refresh_tray {
                tray::notify_overrides_changed();
            }
            reply(response)
        }
        Request::Override(action) => {
            let request = match action {
                Override::Question { url } => OverrideRequest::question_with_status(url),
                Override::Answer {
                    url,
                    list_id,
                    answer,
                } => OverrideRequest::answer(url, list_id, answer),
                Override::Grant {
                    url,
                    list_id,
                    ticket,
                    minutes,
                } => OverrideRequest::grant(url, list_id, ticket, minutes),
            };
            let response = state
                .website_override(request)
                .map_err(|error| error.to_string())?;
            if matches!(response, OverrideReply::Granted) {
                tray::notify_overrides_changed();
            }
            reply(OverrideResult::from(response))
        }
        Request::OverrideSites { from_extension } => {
            let sites = if from_extension {
                state.take_website_override_offer()
            } else {
                state.recent_website_override_sites()
            }
            .map_err(|error| error.to_string())?;
            reply(sites.unwrap_or_default())
        }
        Request::OverrideGrants => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let grants = engine
                .active_website_overrides(chrono::Local::now())
                .map_err(|error| error.to_string())?;
            let grants: Vec<_> = grants
                .into_iter()
                .map(|grant| (grant.hostname, grant.expires_at_ms))
                .collect();
            drop(engine);
            reply(grants)
        }
        Request::AllowanceLists => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let lists: Vec<(BlockList, bool)> = engine
                .block_lists()
                .iter()
                .map(|list| (list.clone(), engine.is_block_list_protected(list.id)))
                .collect();
            drop(engine);
            reply(lists)
        }
        Request::Settings => {
            let (locked, startup_locked, restore_locked) = {
                let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
                let locked = engine
                    .block_lists()
                    .iter()
                    .any(|list| engine.is_block_list_protected(list.id));
                let allowance_locked = engine
                    .db()
                    .has_active_allowance_protection()
                    .map_err(|error| error.to_string())?;
                let restore_locked = allowance_locked
                    || locked
                    || engine.has_any_active_protection()
                    || engine.locked_focus_session().is_some()
                    || engine.block_lists().iter().any(|list| {
                        list.temporary_unlock_until().is_some()
                            || list
                                .intentional_override_protection
                                .as_ref()
                                .is_some_and(|scope| scope.is_active())
                    });
                (
                    locked || allowance_locked,
                    engine.has_service_protection(),
                    restore_locked,
                )
            };
            reply(SettingsStatus {
                locked,
                startup_locked,
                restore_locked,
                startup: autostart::native_startup(state)?,
                recovery: super::startup_recovery::summary(),
            })
        }
        Request::SetStartup(enabled) => reply(autostart::set_native_startup(state, enabled)?),
        Request::ClassicSchedule(list) => show_classic(classic, ClassicRequest::Schedule(list)),
        Request::ClassicWebsites => show_classic(classic, ClassicRequest::Websites),
    }
}

pub(super) fn show_classic(
    classic: &std::sync::mpsc::SyncSender<ClassicRequest>,
    request: ClassicRequest,
) -> Reply {
    classic
        .try_send(request)
        .map_err(|_| "The Focuser tray is unavailable.")?;
    tray::notify();
    reply(())
}

fn allowed(command: &Command) -> bool {
    use focuser_app::{
        SETTING_CLOSE_BROWSERS as CLOSE, SETTING_GRACE_PERIOD as GRACE,
        SETTING_GUARD_EXTENSIONS_PAGE as GUARD, SETTING_SPARE_AUTOMATION as SPARE,
    };
    match command {
        Command::ListBlockLists
        | Command::CreateBlockList { .. }
        | Command::RenameBlockList { .. }
        | Command::DeleteBlockList { .. }
        | Command::ToggleBlockList { .. }
        | Command::AddWebsiteRule { .. }
        | Command::RemoveWebsiteRule { .. }
        | Command::BulkImportWebsites { .. }
        | Command::AddException { .. }
        | Command::RemoveException { .. }
        | Command::UpdateSchedule { .. }
        | Command::GetStats { .. }
        | Command::ClearStatistics
        | Command::GetStatsRetention
        | Command::SetStatsRetention { .. }
        | Command::EnableProtection { .. }
        | Command::SetIntentionalOverride { .. }
        | Command::RequestIntentionalOverrideUnlockChallenge { .. }
        | Command::UnlockIntentionalOverride { .. }
        | Command::ConfigureScheduledProtection { .. }
        | Command::RelockScheduledProtection { .. }
        | Command::ConfigureSharedAllowance { .. }
        | Command::GetSharedAllowanceStatus
        | Command::GetProtectionStatus
        | Command::RequestUnlockChallenge { .. }
        | Command::AuthorizeProtectionUnlock { .. }
        | Command::ConfirmProtectionUnlock { .. }
        | Command::CancelProtectionUnlock { .. }
        | Command::RelockProtection { .. }
        | Command::RecordMindfulRatings { .. }
        | Command::ResetSettings
        | Command::GetBlockingHealth
        | Command::PomodoroStatus
        | Command::PomodoroStart { .. }
        | Command::PomodoroPause
        | Command::PomodoroResume
        | Command::PomodoroSkip
        | Command::PomodoroStop
        | Command::AllowanceList
        | Command::GetAllowanceProtectionStatus
        | Command::ProtectAllowance { .. }
        | Command::RequestAllowanceUnlockChallenge { .. }
        | Command::AuthorizeAllowanceUnlock { .. }
        | Command::AllowanceCreate { .. }
        | Command::AllowanceUpdate { .. }
        | Command::AllowanceDelete { .. }
        | Command::AllowanceResetToday { .. }
        | Command::ExportConfiguration
        | Command::ImportConfiguration { .. }
        | Command::DeleteAllData
        | Command::GetBrowserStatus
        | Command::AppVersion => true,
        Command::GetSetting { key, .. } => matches!(
            key.as_str(),
            CLOSE | GRACE | GUARD | SPARE | sound::ENABLED | sound::VOLUME | sound::FILE
        ),
        Command::SetSetting { key, value } => match key.as_str() {
            CLOSE | GUARD | SPARE | sound::ENABLED => matches!(value.as_str(), "true" | "false"),
            GRACE => value
                .parse::<u16>()
                .is_ok_and(|seconds| (5..=3600).contains(&seconds)),
            sound::VOLUME => value.parse::<u8>().is_ok_and(|volume| volume <= 100),
            sound::FILE => true,
            _ => false,
        },
        _ => false,
    }
}
