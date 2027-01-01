//! Commands shared by the Slint client and the resident enforcement owner.
use super::{slint_process::Client, slint_websites::pages::focus_preferences, tray};
use crate::{AppState, autostart, sound};
use chrono::NaiveDate;
use focuser_app::{Command, CommandResult, command::AllowanceProtectionStatus};
use focuser_common::{
    allowance::{AllowanceMatch, AllowanceStatus},
    pomodoro::PomodoroStatus,
    types::{AppMatchType, BlockList, EntityId, ExceptionRule, Lock, UsageStat, WebsiteRule},
};
use focuser_core::intentional_override::{OverrideReply, OverrideRequest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(test)]
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Command(Box<Command>),
    Override(Override),
    OverrideSites {
        from_extension: bool,
    },
    DashboardOverview {
        date: NaiveDate,
        known: Option<(i64, u64)>,
        statistics_from: NaiveDate,
        statistics_known: Option<(i64, u64)>,
        ranking_known: Option<(i64, u64)>,
    },
    DashboardLive,
    FocusHistory {
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    },
    DashboardStatistics {
        from: NaiveDate,
        to: NaiveDate,
        known: Option<(i64, u64)>,
        ranking_known: Option<(i64, u64)>,
    },
    ListSnapshot {
        selected: Option<EntityId>,
        include_rules: bool,
    },
    ListRules {
        id: EntityId,
    },
    ApplicationRules {
        id: EntityId,
    },
    AllowanceLists,
    Settings,
    SetStartup(bool),
    WindowOpenFailed,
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
pub(super) struct ListSummary {
    // Rule collections are empty. Keep the metadata used by the shared
    // schedule and protection methods.
    pub list: BlockList,
    pub website_count: usize,
    pub application_count: usize,
    pub exception_count: usize,
    pub list_allowance: bool,
}

impl From<&BlockList> for ListSummary {
    fn from(list: &BlockList) -> Self {
        Self {
            list: redact_list_credentials(BlockList {
                id: list.id,
                name: list.name.clone(),
                enabled: list.enabled,
                websites: Vec::new(),
                applications: Vec::new(),
                exceptions: Vec::new(),
                lock: list.lock.clone(),
                protection: list.protection.clone(),
                schedule: list.schedule.clone(),
                scheduled_protection: list.scheduled_protection.clone(),
                schedule_unlocked_until: list.schedule_unlocked_until,
                manual_edit_until: list.manual_edit_until,
                scheduled_edit_until: list.scheduled_edit_until,
                breaks: None,
                shared_allowance: None,
                intentional_override: list.intentional_override.clone(),
                intentional_override_protection: list.intentional_override_protection.clone(),
                created_at: list.created_at,
                updated_at: list.updated_at,
            }),
            website_count: list.websites.len(),
            application_count: list.applications.len(),
            exception_count: list.exceptions.len(),
            list_allowance: list.shared_allowance.is_some()
                || matches!(
                    list.breaks,
                    Some(focuser_common::types::BreakConfig::Allowance { .. })
                ),
        }
    }
}

// Preserve the lock method and override question for the existing editors.
fn redact_list_credentials(mut list: BlockList) -> BlockList {
    fn redact(lock: &mut Option<Lock>) {
        if let Some(Lock::Password { hash }) = lock {
            hash.clear();
        }
    }

    redact(&mut list.lock);
    if let Some(scope) = &mut list.scheduled_protection {
        redact(&mut scope.lock);
    }
    if let Some(scope) = &mut list.intentional_override_protection {
        redact(&mut scope.lock);
    }
    if let Some(config) = &mut list.intentional_override {
        config.answer_hash.clear();
    }
    list
}

#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ListRules {
    pub websites: Vec<WebsiteRule>,
    pub exceptions: Vec<ExceptionRule>,
}

impl From<&BlockList> for ListRules {
    fn from(list: &BlockList) -> Self {
        Self {
            websites: list.websites.clone(),
            exceptions: list.exceptions.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct ListSnapshot {
    pub lists: Vec<ListSummary>,
    pub selected: Option<EntityId>,
    pub rules: Option<ListRules>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct DashboardOverview {
    pub list_count: usize,
    pub active: usize,
    pub rules: usize,
    pub locks: usize,
    pub next_unlock_secs: Option<u64>,
    pub activity_revision: (i64, u64),
    pub activity: Option<[(u64, u64); 7]>,
    pub statistics: Result<DashboardStatistics, String>,
}

// Keep rule collections, paths and lock verifiers out of the worker. The
// allowance editor only needs list identity, display flags and current usage.
#[derive(Serialize, Deserialize)]
pub(super) struct AllowanceListRow {
    pub id: EntityId,
    pub name: String,
    pub locked: bool,
    pub has_hours: bool,
    pub minutes: u32,
    pub remaining: Option<u32>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct AllowancePage {
    pub rows: Vec<AllowanceStatus>,
    pub protections: Vec<AllowanceProtectionStatus>,
    pub lists: Vec<AllowanceListRow>,
    pub website_warning: bool,
    pub app_warning: bool,
}

fn allowance_page(state: &AppState) -> Result<AllowancePage, String> {
    let run = |command| focuser_app::execute(state, command).map_err(|error| error.to_string());
    let CommandResult::Allowances(rows) = run(Command::AllowanceList)? else {
        return Err("Unexpected allowance response.".into());
    };
    let CommandResult::AllowanceProtectionStatus(protections) =
        run(Command::GetAllowanceProtectionStatus)?
    else {
        return Err("Unexpected allowance protection response.".into());
    };

    let mut websites = rows
        .iter()
        .any(|row| matches!(row.allowance.target, AllowanceMatch::Domain(_)));
    let mut applications = rows
        .iter()
        .any(|row| !matches!(row.allowance.target, AllowanceMatch::Domain(_)));
    let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
    let focus_lock = engine.locked_focus_session().map(|(id, _)| id);
    let now = focuser_common::blocking_time::local_now();
    let mut lists = Vec::with_capacity(engine.block_lists().len());
    for list in engine.block_lists() {
        if list.shared_allowance.is_some() {
            websites |= list.websites.iter().any(|rule| rule.enabled);
            applications |= list.applications.iter().any(|rule| rule.enabled);
        }
        let remaining = engine
            .db()
            .shared_status_at(list, now)
            .map_err(|error| error.to_string())?
            .filter(|status| status.active)
            .map(|status| status.remaining_secs);
        lists.push(AllowanceListRow {
            id: list.id,
            name: list.name.clone(),
            locked: focus_lock == Some(list.id) || list.is_modification_protected(),
            has_hours: super::slint_websites::pages::schedule::ending_hours(list),
            minutes: list.shared_allowance.as_ref().map_or(0, |cfg| cfg.minutes),
            remaining,
        });
    }
    drop(engine);

    // The warning depends only on known extension heartbeats. No running
    // process inventory, hosts-file probe or extension rule compilation.
    let website_warning = websites && {
        let connected = state.connected_browsers();
        !focuser_common::browser::KNOWN_BROWSERS
            .iter()
            .any(|info| connected.contains(&format!("{:?}", info.browser_type)))
    };
    Ok(AllowancePage {
        rows,
        protections,
        lists,
        website_warning,
        app_warning: applications && !focuser_common::session::app_usage_measurable(),
    })
}

#[derive(Serialize, Deserialize)]
pub(super) struct DashboardLive {
    pub grants: Result<Vec<(String, i64)>, String>,
    pub focus: Result<Option<PomodoroStatus>, String>,
    pub history_revision: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct DashboardStatistics {
    pub revision: (i64, u64),
    pub rows: Option<Vec<UsageStat>>,
    pub ranking_revision: (i64, u64),
    pub ranking: Option<Vec<UsageStat>>,
}

fn dashboard_statistics(
    engine: &focuser_core::BlockEngine,
    from: NaiveDate,
    to: NaiveDate,
    known: Option<(i64, u64)>,
    ranking_known: Option<(i64, u64)>,
) -> Result<DashboardStatistics, String> {
    if !(0..90).contains(&(to - from).num_days()) {
        return Err("Invalid dashboard statistics range.".into());
    }
    let (revision, rows) = engine
        .db()
        .dashboard_history_if_changed(Some((from, to)), known)
        .map_err(|error| error.to_string())?;
    finish_statistics(engine, revision, rows, ranking_known)
}

fn finish_statistics(
    engine: &focuser_core::BlockEngine,
    revision: (i64, u64),
    rows: Option<Vec<UsageStat>>,
    ranking_known: Option<(i64, u64)>,
) -> Result<DashboardStatistics, String> {
    let (ranking_revision, ranking) = engine
        .db()
        .dashboard_history_if_changed(None, ranking_known)
        .map_err(|error| error.to_string())?;
    Ok(DashboardStatistics {
        revision,
        rows,
        ranking_revision,
        ranking,
    })
}

#[derive(Serialize, Deserialize)]
pub(super) struct SettingsStatus {
    pub locked: bool,
    pub startup_locked: bool,
    pub restore_locked: bool,
    pub startup: Option<bool>,
    pub recovery: String,
}

pub(super) type Reply = Result<serde_json::Value, String>;

pub(super) enum Backend {
    Child(Client),
    #[cfg(test)]
    Local(Arc<AppState>),
}

#[cfg(test)]
thread_local! {
    static DASHBOARD_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_dashboard_requests() -> usize {
    DASHBOARD_REQUESTS.with(|count| count.replace(0))
}

impl Backend {
    #[cfg(test)]
    pub(super) fn local(state: Arc<AppState>) -> Arc<Self> {
        Arc::new(Self::Local(state))
    }

    pub(super) fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T, String> {
        let reply = match self {
            Self::Child(client) => client.call(request),
            #[cfg(test)]
            Self::Local(state) => {
                if matches!(
                    &request,
                    Request::DashboardOverview { .. }
                        | Request::DashboardLive
                        | Request::DashboardStatistics { .. }
                ) {
                    DASHBOARD_REQUESTS.with(|count| count.set(count.get() + 1));
                }
                dispatch(state, request)
            }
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

pub(super) fn dispatch(state: &AppState, request: Request) -> Reply {
    match request {
        Request::Command(command) => {
            if !allowed(&command) {
                return Err("That command is unavailable to the desktop window.".into());
            }
            let refresh_tray = matches!(
                command.as_ref(),
                Command::DeleteBlockList { .. }
                    | Command::DuplicateBlockList { .. }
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
            match response {
                CommandResult::BlockLists(lists) => reply(CommandResult::BlockLists(
                    lists.into_iter().map(redact_list_credentials).collect(),
                )),
                _ => reply(response),
            }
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
        Request::DashboardOverview {
            date,
            known,
            statistics_from,
            statistics_known,
            ranking_known,
        } => {
            let start = date
                .checked_sub_days(chrono::Days::new(6))
                .ok_or("Invalid dashboard activity range.")?;
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let (activity_revision, days) = engine
                .db()
                .dashboard_history_if_changed(Some((start, date)), known)
                .map_err(|error| error.to_string())?;
            let activity = days.as_ref().map(|days| {
                let mut week = [(0, 0); 7];
                for row in days {
                    if let Some(day) = week.get_mut((row.date - start).num_days() as usize) {
                        day.0 += row.blocked_attempts;
                        day.1 += row.duration_seconds;
                    }
                }
                week
            });
            let mut overview = DashboardOverview {
                list_count: engine.block_lists().len(),
                active: 0,
                rules: 0,
                locks: 0,
                next_unlock_secs: None,
                activity_revision,
                activity,
                // Only share the result when both readers requested the same
                // week and revision. A range change may need rows even when
                // the activity summary is already current.
                statistics: if statistics_from == start && statistics_known == known {
                    finish_statistics(&engine, activity_revision, days, ranking_known)
                } else {
                    dashboard_statistics(
                        &engine,
                        statistics_from,
                        date,
                        statistics_known,
                        ranking_known,
                    )
                },
            };
            let now = focuser_common::blocking_time::local_now();
            let focus_lock = engine.locked_focus_session().map(|(list_id, _)| list_id);
            for list in engine.block_lists() {
                if list.is_effectively_active_at(now) {
                    overview.active += 1;
                    overview.rules += list.websites.iter().filter(|rule| rule.enabled).count()
                        + list.applications.iter().filter(|rule| rule.enabled).count();
                }
                let protection = list.effective_protection();
                if protection.is_some() || focus_lock == Some(list.id) {
                    overview.locks += 1;
                    if let Some(seconds) = protection.and_then(|lock| lock.remaining_seconds()) {
                        overview.next_unlock_secs = Some(
                            overview
                                .next_unlock_secs
                                .map_or(seconds, |soonest| soonest.min(seconds)),
                        );
                    }
                }
            }
            drop(engine);
            reply(overview)
        }
        Request::DashboardLive => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let grants = engine
                .active_website_overrides(focuser_common::blocking_time::local_now())
                .map(|grants| {
                    grants
                        .into_iter()
                        .map(|grant| (grant.hostname, grant.expires_at_ms))
                        .collect()
                })
                .map_err(|error| error.to_string());
            let focus = focuser_core::pomodoro::build_status(engine.db())
                .map_err(|error| error.to_string());
            let history_revision = engine.db().focus_history_revision().ok();
            drop(engine);
            reply(DashboardLive {
                grants,
                focus,
                history_revision,
            })
        }
        Request::FocusHistory { from, to } => {
            if to <= from || (to - from).num_days() > 8 {
                return Err("Invalid Focus Session history range.".into());
            }
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let records = engine
                .db()
                .focus_history(from, to)
                .map_err(|error| error.to_string())?;
            drop(engine);
            reply(records)
        }
        Request::DashboardStatistics {
            from,
            to,
            known,
            ranking_known,
        } => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let statistics = dashboard_statistics(&engine, from, to, known, ranking_known)?;
            drop(engine);
            reply(statistics)
        }
        Request::ListSnapshot {
            selected,
            include_rules,
        } => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let lists = engine.block_lists();
            let selected = lists
                .iter()
                .find(|list| Some(list.id) == selected)
                .or_else(|| lists.iter().find(|list| list.enabled))
                .or_else(|| lists.first());
            let snapshot = ListSnapshot {
                lists: lists.iter().map(ListSummary::from).collect(),
                selected: selected.map(|list| list.id),
                rules: selected.filter(|_| include_rules).map(ListRules::from),
            };
            drop(engine);
            reply(snapshot)
        }
        Request::ListRules { id } => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let list = engine
                .block_lists()
                .iter()
                .find(|list| list.id == id)
                .ok_or("This block list no longer exists.")?;
            let rules = ListRules::from(list);
            drop(engine);
            reply(rules)
        }
        Request::ApplicationRules { id } => {
            let engine = state.engine.lock().map_err(|_| "engine lock poisoned")?;
            let list = engine
                .block_lists()
                .iter()
                .find(|l| l.id == id)
                .ok_or("This block list no longer exists.")?;
            let rules = list.applications.clone();
            drop(engine);
            reply(rules)
        }
        Request::AllowanceLists => reply(allowance_page(state)?),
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
        Request::WindowOpenFailed => {
            tray::notify_window_open_failed();
            reply(())
        }
    }
}

fn allowed(command: &Command) -> bool {
    use focuser_app::{
        SETTING_CLOSE_BROWSERS as CLOSE, SETTING_GRACE_PERIOD as GRACE,
        SETTING_GUARD_EXTENSIONS_PAGE as GUARD, SETTING_SPARE_AUTOMATION as SPARE,
    };
    match command {
        Command::ListBlockLists
        | Command::CreateBlockList { .. }
        | Command::DuplicateBlockList { .. }
        | Command::RenameBlockList { .. }
        | Command::DeleteBlockList { .. }
        | Command::ToggleBlockList { .. }
        | Command::AddWebsiteRule { .. }
        | Command::RemoveWebsiteRule { .. }
        | Command::RemoveAppRule { .. }
        | Command::ClearAllApps
        | Command::BulkImportWebsites { .. }
        | Command::AddException { .. }
        | Command::RemoveException { .. }
        | Command::UpdateSchedule { .. }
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
        Command::AddAppRule { rule, .. } => match rule {
            AppMatchType::ExecutableName(target)
            | AppMatchType::ExecutablePath(target)
            | AppMatchType::WindowTitle(target) => {
                !target.trim().is_empty() && target.len() <= 32768 && !target.contains('\0')
            }
            AppMatchType::ExecutableFolder { path, .. } => {
                path.len() <= 32768
                    && focuser_common::block::normalized_windows_path(path).is_some()
            }
            AppMatchType::BundleId(_) => false,
        },
        Command::GetSetting { key, .. } => matches!(
            key.as_str(),
            CLOSE
                | GRACE
                | GUARD
                | SPARE
                | sound::ENABLED
                | sound::VOLUME
                | sound::FILE
                | focus_preferences::KEY
        ),
        Command::SetSetting { key, value } => match key.as_str() {
            CLOSE | GUARD | SPARE | sound::ENABLED => matches!(value.as_str(), "true" | "false"),
            GRACE => value
                .parse::<u16>()
                .is_ok_and(|seconds| (5..=3600).contains(&seconds)),
            sound::VOLUME => value.parse::<u8>().is_ok_and(|volume| volume <= 100),
            sound::FILE => true,
            focus_preferences::KEY => focus_preferences::Preferences::decode(value).is_ok(),
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::AppRule;
    use focuser_core::{BlockEngine, Database};

    #[test]
    fn application_commands_use_the_existing_list_protection() {
        let db = Database::open_in_memory().unwrap();
        let locked = BlockList::new("Protected");
        let editable = BlockList::new("Editable");
        db.create_block_list(&locked).unwrap();
        db.create_block_list(&editable).unwrap();
        let state = AppState::new_headless(BlockEngine::new(db).unwrap());
        let request = |command| dispatch(&state, Request::Command(Box::new(command)));
        request(Command::EnableProtection {
            list_id: locked.id,
            duration_minutes: Some(5),
            prevent_uninstall: true,
            prevent_service_stop: true,
            prevent_modification: true,
            lock: None,
        })
        .unwrap();

        let add = |list_id, rule| {
            let response = request(Command::AddAppRule { list_id, rule }).unwrap();
            let CommandResult::AppRule(rule) = serde_json::from_value(response).unwrap() else {
                panic!("expected an application rule");
            };
            rule.id
        };
        let protected_rule = add(locked.id, AppMatchType::ExecutableName("game.exe".into()));
        let path = add(
            editable.id,
            AppMatchType::ExecutablePath(r"C:\Games\game.exe".into()),
        );
        add(editable.id, AppMatchType::WindowTitle("Puzzle".into()));
        let remove = |list_id, rule_id| request(Command::RemoveAppRule { list_id, rule_id });
        assert!(
            remove(locked.id, protected_rule)
                .unwrap_err()
                .contains("protected")
        );
        assert!(remove(locked.id, path).is_err());
        remove(editable.id, path).unwrap();
        assert!(
            request(Command::RemoveBlocks)
                .unwrap_err()
                .contains("unavailable")
        );
        let cleared: CommandResult =
            serde_json::from_value(request(Command::ClearAllApps).unwrap()).unwrap();
        assert!(matches!(cleared, CommandResult::Count(1)));
        let engine = state.engine.lock().unwrap();
        assert_eq!(
            engine.db().get_block_list(locked.id).unwrap().applications[0].id,
            protected_rule
        );
        assert!(
            engine
                .db()
                .get_block_list(editable.id)
                .unwrap()
                .applications
                .is_empty()
        );
    }

    #[test]
    fn duplicate_block_list_ipc_keeps_verifiers_in_the_backend() {
        use focuser_common::types::{IntentionalOverride, Protection};

        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Original");
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "What is the goal?".into(),
            answer_hash: "private-answer-verifier".into(),
        });
        list.lock = Some(Lock::Password {
            hash: "private-lock-verifier".into(),
        });
        list.protection = Some(Protection::for_duration(60));
        db.create_block_list(&list).unwrap();
        let state = AppState::new_headless(BlockEngine::new(db).unwrap());

        let response = dispatch(
            &state,
            Request::Command(Box::new(Command::DuplicateBlockList {
                source_id: list.id,
                name: "Copy".into(),
            })),
        )
        .unwrap();
        assert_eq!(response, serde_json::to_value(CommandResult::Unit).unwrap());
        for request in [
            Request::ListSnapshot {
                selected: None,
                include_rules: false,
            },
            Request::Command(Box::new(Command::ListBlockLists)),
            Request::AllowanceLists,
        ] {
            let response = dispatch(&state, request).unwrap().to_string();
            assert!(!response.contains("private-answer-verifier"));
            assert!(!response.contains("private-lock-verifier"));
        }
        let page = allowance_page(&state).unwrap();
        assert_eq!(page.lists.len(), 2);
        assert!(page.lists[0].locked);
        assert!(!page.lists[1].locked);
        let engine = state.engine.lock().unwrap();
        assert!(engine.block_lists()[0].has_active_protection());
        assert!(!engine.block_lists()[1].has_active_protection());
        assert_eq!(
            engine.block_lists()[1].intentional_override,
            list.intentional_override
        );
    }

    #[test]
    fn startup_snapshot_transfers_only_the_selected_lists_rules() {
        let db = Database::open_in_memory().unwrap();
        let mut first = BlockList::new("First");
        first.websites.push(WebsiteRule::domain("first.example"));
        db.create_block_list(&first).unwrap();
        let mut second = BlockList::new("Second");
        second.created_at = first.created_at + chrono::Duration::seconds(1);
        second
            .websites
            .extend((0..1_000).map(|i| WebsiteRule::domain(format!("site-{i}.example"))));
        second.applications.push(AppRule::executable("second.exe"));
        second
            .exceptions
            .push(ExceptionRule::domain("allowed.example"));
        db.create_block_list(&second).unwrap();
        let state = AppState::new_headless(BlockEngine::new(db).unwrap());

        let full = dispatch(&state, Request::Command(Box::new(Command::ListBlockLists))).unwrap();
        let initial = dispatch(
            &state,
            Request::ListSnapshot {
                selected: None,
                include_rules: true,
            },
        )
        .unwrap();
        let full_bytes = serde_json::to_vec(&full).unwrap().len();
        let initial_bytes = serde_json::to_vec(&initial).unwrap().len();
        eprintln!("Startup list response: {full_bytes} bytes before, {initial_bytes} after");
        assert!(
            initial_bytes < full_bytes / 10,
            "{initial_bytes} vs {full_bytes} bytes"
        );

        let snapshot: ListSnapshot = serde_json::from_value(initial).unwrap();
        assert_eq!(snapshot.selected, Some(first.id));
        assert_eq!(snapshot.rules.unwrap().websites.len(), 1);
        let summary = &snapshot.lists[1];
        assert_eq!(summary.website_count, 1_000);
        assert_eq!(summary.application_count, 1);
        assert_eq!(summary.exception_count, 1);
        assert!(summary.list.applications.is_empty());
        assert!(summary.list.exceptions.is_empty());
        assert!(
            snapshot
                .lists
                .iter()
                .all(|summary| summary.list.websites.is_empty())
        );

        let snapshot = dispatch(
            &state,
            Request::ListSnapshot {
                selected: Some(second.id),
                include_rules: false,
            },
        )
        .unwrap();
        let snapshot: ListSnapshot = serde_json::from_value(snapshot).unwrap();
        assert_eq!(snapshot.selected, Some(second.id));
        assert!(snapshot.rules.is_none());
        let app_rules: Vec<focuser_common::types::AppRule> = serde_json::from_value(
            dispatch(&state, Request::ApplicationRules { id: second.id }).unwrap(),
        )
        .unwrap();
        assert_eq!(app_rules.len(), 1);
        assert!(
            matches!(&app_rules[0].match_type, focuser_common::types::AppMatchType::ExecutableName(name) if name == "second.exe")
        );
        assert!(
            dispatch(
                &state,
                Request::ApplicationRules {
                    id: focuser_common::types::new_id()
                }
            )
            .is_err()
        );
        let rules = dispatch(&state, Request::ListRules { id: second.id }).unwrap();
        let rules: ListRules = serde_json::from_value(rules).unwrap();
        assert_eq!(rules.websites.len(), 1_000);
        assert_eq!(rules.exceptions.len(), 1);
    }
}
