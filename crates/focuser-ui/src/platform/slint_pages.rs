//! Slint models and command callbacks for the modern settings window.
#[path = "slint_pages/allowances.rs"]
mod allowances;
#[path = "slint_pages/applications.rs"]
mod applications;
#[path = "slint_pages/dashboard.rs"]
mod dashboard;
#[path = "slint_pages/focus.rs"]
mod focus;
#[path = "slint_pages/focus_preferences.rs"]
pub(crate) mod focus_preferences;
#[path = "slint_pages/override_settings.rs"]
mod override_settings;
#[path = "slint_pages/protection.rs"]
mod protection;
#[path = "slint_pages/schedule.rs"]
pub(crate) mod schedule;
#[path = "slint_pages/settings.rs"]
mod settings;
fn format_usage_duration(seconds: u64) -> String {
    let parts = [
        (seconds / 3600, "h"),
        (seconds / 60 % 60, "m"),
        (seconds % 60, "s"),
    ];
    if seconds == 0 {
        return "0s".into();
    }
    parts
        .into_iter()
        .filter(|(value, _)| *value != 0)
        .map(|(value, unit)| format!("{value}{unit}"))
        .collect::<Vec<_>>()
        .join(" ")
}

use super::{ListRow, RuleRow, Theme, WebsitesWindow, navigation};
use crate::platform::{
    slint_backend::{Backend, ListRules, ListSnapshot, ListSummary, Request, execute},
    slint_commands::{self, EXCEPTION_KINDS, Starter, WEBSITE_KINDS},
    slint_startup::Timing,
};
use focuser_app::{Command, CommandResult};
use focuser_common::types::{
    BlockList, EntityId, ExceptionType, ScheduledLockState, WebsiteMatchType,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) fn bind_startup(
    view: &WebsitesWindow,
    state: Arc<Backend>,
    timing: Timing,
    list_path: Option<PathBuf>,
) -> anyhow::Result<()> {
    bind_timed(view, state, Instant::now, timing, list_path)
}

#[cfg(test)]
fn bind(view: &WebsitesWindow, state: Arc<Backend>) -> anyhow::Result<()> {
    bind_startup(view, state, Timing::default(), None)
}

#[cfg(test)]
fn bind_with_clock(
    view: &WebsitesWindow,
    state: Arc<Backend>,
    now: impl Fn() -> Instant + 'static,
) -> anyhow::Result<()> {
    bind_timed(view, state, now, Timing::default(), None)
}

fn bind_timed(
    view: &WebsitesWindow,
    state: Arc<Backend>,
    now: impl Fn() -> Instant + 'static,
    timing: Timing,
    list_path: Option<PathBuf>,
) -> anyhow::Result<()> {
    timing.mark("model_bind_started");
    let page = Rc::new(RefCell::new(Page {
        now: Box::new(now),
        first_filter: timing,
        mindful: None,
        protection_target: None,
        override_target: None,
        state,
        lists: Vec::new(),
        rules: ListRules::default(),
        rules_dirty: false,
        models: ListModels::default(),
        focus_lock: None,
        selected: list_path.as_deref().and_then(navigation::saved_list),
        list_path,
        query: String::new(),
        tab: 0,
        filter: 0,
        pending: None,
        schedule: schedule::Draft::default(),
        allowances: allowances::PageState::default(),
        dashboard: dashboard::Dashboard::default(),
        dashboard_refreshed: None,
        applications: applications::Applications::default(),
        starters: slint_commands::starter_lists()?,
    }));

    // Callbacks hold a weak view so closing drops the page and all its models.
    macro_rules! on {
        ($event:ident, |$page:ident, $view:ident $(, $arg:ident)*| $body:block) => {{
            let weak = view.as_weak();
            let page = Rc::clone(&page);
            view.$event(move |$($arg),*| {
                if let Some($view) = weak.upgrade() {
                    let $page = &mut *page.borrow_mut();
                    $body
                }
            });
        }};
    }
    on!(on_app_search, |page, view, query, discovery| {
        page.applications.search(&view, &query, discovery);
    });
    on!(on_app_discover, |page, view| {
        page.applications.discover(&view);
    });
    on!(on_app_discovery_ready, |page, view| {
        page.applications.finish_discovery(&view);
    });
    on!(on_app_icons_ready, |page, view| {
        page.applications.finish_icons(&view);
    });
    let weak = view.as_weak();
    view.on_app_request_icon(move |path| {
        let _ = weak.upgrade_in_event_loop(move |view| view.invoke_app_load_icon(path));
    });
    on!(on_app_load_icon, |page, view, path| {
        if view.get_page() == navigation::APPLICATIONS {
            page.applications.request_icon(&view, &path);
        }
    });
    on!(on_app_block, |page, view, path| {
        if let Some(rule) = page.applications.discovered_rule(&path) {
            page.add_application(&view, rule);
        }
    });
    on!(on_app_browse, |_page, view| {
        match crate::platform::settings_files::Picker::Application.pick(&view) {
            Ok(Some(path)) => {
                let value = if view.get_app_kind() == 1 {
                    path.to_string_lossy().into_owned()
                } else {
                    view.set_app_kind(0);
                    focuser_common::process::name_for_path(&path.to_string_lossy())
                };
                view.set_app_value(value.into());
            }
            Ok(None) => {}
            Err(error) => application_feedback(&view, Err(error.to_string()), ""),
        }
    });
    on!(on_app_add, |page, view| {
        let kind = view.get_app_kind();
        let kind = if kind == 3 && view.get_app_subfolders() {
            4
        } else {
            kind
        };
        match applications::rule(kind, &view.get_app_value()) {
            Ok(rule) => {
                if page.add_application(&view, rule) {
                    view.set_app_value("".into());
                }
            }
            Err(error) => application_feedback(&view, Err(error.to_owned()), ""),
        }
    });
    on!(on_app_remove, |page, view, id| {
        if let (Some(list_id), Ok(rule_id)) = (page.selected, id.parse()) {
            match execute(&page.state, Command::RemoveAppRule { list_id, rule_id }) {
                Ok(_) => {
                    view.global::<Theme>().set_removed_row(id.clone());
                    application_feedback(&view, Ok(()), "Rule removed.");
                    page.applications.refresh(&view, &page.state, page.selected);
                }
                Err(error) => application_feedback(&view, Err(error.to_string()), ""),
            }
        }
    });
    on!(on_app_clear, |page, view| {
        if view.get_app_clear_confirm() {
            match execute(&page.state, Command::ClearAllApps) {
                Ok(_) => {
                    application_feedback(&view, Ok(()), "Unprotected application rules cleared.");
                    page.applications.refresh(&view, &page.state, page.selected);
                }
                Err(error) => application_feedback(&view, Err(error.to_string()), ""),
            }
        }
    });
    page.borrow().allowances.bind_model(view);
    page.borrow().models.bind(view);
    view.set_filter_kinds(rule_kinds(false));
    view.on_chart_path_length(|commands, width, height| {
        dashboard::chart_path_length(&commands, width, height)
    });
    on!(on_dashboard_visibility_changed, |_page, view| {
        if view.get_dashboard_visible() {
            view.window().request_redraw();
        } else {
            view.set_dashboard_ready(false);
        }
    });
    on!(on_dashboard_frame_presented, |page, view| {
        if view.get_dashboard_visible() && !view.get_dashboard_ready() {
            view.set_dashboard_ready(true);
            if let Err(error) = page.dashboard.focus.initialize(&view, &page.state) {
                view.set_dashboard_focus_error(error.to_string().into());
            }
            page.dashboard.live(&view, &page.state);
            page.refresh_dashboard(&view);
        }
    });
    on!(on_dashboard_refresh, |page, view| {
        if page.dashboard_refresh_due(&view) {
            page.refresh_dashboard(&view);
        }
    });
    on!(on_dashboard_live, |page, view| {
        if view.get_dashboard_visible() && view.get_dashboard_ready() {
            page.dashboard.live(&view, &page.state);
        }
    });
    on!(on_dashboard_preset_selected, |page, view, index| {
        page.dashboard.focus.choose(&view, index);
        view.set_dashboard_focus_error("".into());
    });
    on!(
        on_dashboard_focus_duration,
        |page, view, index, value, seconds| {
            let result = page
                .dashboard
                .focus
                .duration(&view, index, value.as_str(), seconds);
            view.set_dashboard_focus_error(
                result
                    .err()
                    .map_or_else(String::new, |error| error.to_string())
                    .into(),
            );
        }
    );
    on!(on_dashboard_focus_manage, |page, view, action, value| {
        let result =
            page.dashboard
                .focus
                .manage(&view, &page.state, action.as_str(), value.as_str());
        view.set_dashboard_focus_error(
            result
                .err()
                .map_or_else(String::new, |error| error.to_string())
                .into(),
        );
    });
    on!(on_dashboard_history_changed, |page, view| {
        page.dashboard.focus.history(&view, &page.state);
    });
    on!(on_dashboard_focus_action, |page, view, action| {
        if view.get_dashboard_visible() && view.get_dashboard_ready() {
            let result = page
                .dashboard
                .focus_command(&view, &page.state, page.selected, action);
            view.set_dashboard_focus_error(
                result
                    .err()
                    .map_or_else(String::new, |error| error.to_string())
                    .into(),
            );
        }
    });
    on!(on_dashboard_range_changed, |page, view| {
        if view.get_dashboard_visible() && view.get_dashboard_ready() {
            let result = page.dashboard.statistics(&view, &page.state);
            view.set_dashboard_stats_error(result.err().unwrap_or_default().into());
        }
    });
    on!(on_dashboard_chart_changed, |page, view| {
        if view.get_dashboard_visible() && view.get_dashboard_ready() {
            page.dashboard.publish_chart(&view);
        }
    });
    on!(on_dashboard_target_selected, |page, view, index| {
        if view.get_dashboard_visible() && view.get_dashboard_ready() {
            page.dashboard.choose_target(&view, index);
        }
    });
    on!(on_dashboard_clear, |page, view| {
        if view.get_dashboard_visible() && view.get_dashboard_ready() {
            let error = execute(&page.state, Command::ClearStatistics)
                .err()
                .map_or_else(String::new, |error| error.to_string());
            view.set_dashboard_clear_error(error.into());
            page.refresh_dashboard(&view);
        }
    });
    on!(on_dashboard_retry, |page, view| {
        page.refresh_dashboard(&view);
    });
    let weak = view.as_weak();
    view.on_duplicate_name_error(move |name| {
        let name = name.trim();
        if name.is_empty() {
            return "Enter a name for the duplicate.".into();
        }
        let normalized = name.to_lowercase();
        if weak.upgrade().is_some_and(|view| {
            view.get_lists()
                .iter()
                .any(|existing| existing.trim().to_lowercase() == normalized)
        }) {
            return "A block list with this name already exists.".into();
        }
        "".into()
    });
    on!(on_duplicate_list, |page, view, id, name| {
        let result = id
            .parse::<EntityId>()
            .map_err(|_| "Choose a block list to copy.".to_owned())
            .and_then(|source_id| {
                execute(
                    &page.state,
                    Command::DuplicateBlockList {
                        source_id,
                        name: name.to_string(),
                    },
                )
                .map_err(|error| error.to_string())
            });
        if result.is_ok() {
            page.refresh(&view);
        }
        settings::feedback(&view, result.map(|_| "Block list duplicated."));
    });
    on!(on_settings_refresh, |page, view| {
        page.load_list_status(&view, false);
        let result = settings::refresh(&view, &page.state);
        settings::feedback(&view, result.map(|()| ""));
    });
    on!(on_settings_save, |page, view, key, value| {
        let result = settings::save(&page.state, &key, &value);
        let refresh = settings::refresh(&view, &page.state);
        settings::feedback(&view, result.and(refresh).map(|()| "Preference saved."));
    });
    on!(on_settings_action, |page, view, action| {
        let result = settings::action(&view, &page.state, &action);
        let changed = result.as_ref().is_ok_and(|message| !message.is_empty());
        if changed && matches!(action.as_str(), "import" | "delete") {
            page.refresh(&view);
        }
        let result = if changed
            && matches!(
                action.as_str(),
                "import" | "delete" | "reset" | "builtin-sound" | "choose-sound"
            ) {
            result.and_then(|message| settings::refresh(&view, &page.state).map(|()| message))
        } else {
            result
        };
        settings::feedback(&view, result);
    });
    on!(on_settings_browser_action, |page, view, index| {
        settings::feedback(
            &view,
            settings::browser_action(&page.state, index).map(|()| ""),
        );
    });
    on!(on_open_protection, |page, view, id| {
        page.open_protection(&view, &id);
    });
    on!(on_save_protection, |page,
                             view,
                             method,
                             duration,
                             length,
                             password,
                             uninstall,
                             service,
                             editing| {
        page.save_protection(
            &view,
            &duration,
            protection::lock_setup(method, &length, &password),
            [uninstall, service, editing],
        );
    });
    on!(on_type_protection_challenge, |page, view, key| {
        page.type_protection_challenge(&view, &key);
    });
    on!(on_mindful_action, |page, view, action, value| {
        page.mindful_action(&view, &action, value, (page.now)());
    });
    on!(on_confirm_unlock, |page, view, minutes, permanent| {
        page.confirm_unlock(&view, &minutes, permanent);
    });
    on!(on_unlock_protection, |page, view, response| {
        page.unlock_protection(&view, &response);
    });
    on!(on_close_protection, |page, view| {
        page.close_protection(&view);
    });
    on!(on_open_list_rules, |page, view, id, destination, tab| {
        if matches!(destination, navigation::WEBSITES | navigation::APPLICATIONS)
            && let Ok(id) = id.parse()
            && page.list(id).is_some()
        {
            page.cancel(&view);
            page.set_selected(Some(id));
            view.set_page(destination);
            view.set_remembered_rules_page(destination);
            if destination == navigation::WEBSITES {
                view.invoke_set_website_tab(tab.clamp(0, 1));
                page.tab = view.get_tab();
                page.filter = 0;
                page.rules_dirty = true;
                view.set_filter_kinds(rule_kinds(page.tab == 1));
                view.set_kind_filter(0);
            }
            view.set_app_notice("".into());
            feedback(&view, "", false);
            page.refresh(&view);
        }
    });
    on!(on_refresh_list_status, |page, view| {
        if view.get_page() == 2 {
            // A visible schedule countdown uses the cached deadline. Reload only
            // when protection resumes, leaving in-progress grid edits alone.
            let remaining = page
                .selected_list()
                .map(protection::remaining)
                .unwrap_or_default();
            if remaining.is_empty() {
                page.refresh(&view);
            } else {
                set_schedule_countdown(&view, remaining);
            }
        } else if page.load_list_status(&view, false) {
            page.publish_list_rows();
        }
    });
    on!(on_open_allowance_protection, |page, view, id| {
        page.open_allowance_protection(&view, &id);
    });
    on!(on_refresh_allowances, |page, view| {
        page.refresh_allowances(&view);
    });
    on!(on_open_allowance, |page, view, kind, value| {
        page.open_allowance(&view, kind, &value);
    });
    on!(on_allowance_filter_changed, |page, view| {
        page.allowances.filter(view.get_allowance_filter());
    });
    on!(on_add_allowance, |page,
                           view,
                           kind,
                           target,
                           minutes,
                           focused| {
        page.add_allowance(&view, kind, &target, minutes, focused);
    });
    on!(on_set_allowance_minutes, |page, view, id, minutes| {
        page.edit_allowance(&view, &id, allowances::Edit::Minutes(minutes));
    });
    on!(on_set_allowance_enabled, |page, view, id, enabled| {
        page.edit_allowance(&view, &id, allowances::Edit::Enabled(enabled));
    });
    on!(on_set_allowance_focused, |page, view, id, focused| {
        page.edit_allowance(&view, &id, allowances::Edit::Focused(focused));
    });
    on!(on_reset_allowance, |page, view, id| {
        if let Ok(id) = id.parse() {
            page.confirm(
                &view,
                Command::AllowanceResetToday { id },
                "Reset today's usage for this allowance?",
                "Allowance usage reset.",
            );
        }
    });
    on!(on_delete_allowance, |page, view, id| {
        page.edit_allowance(&view, &id, allowances::Edit::Delete);
    });
    on!(on_set_shared_allowance, |page, view, id, minutes| {
        page.set_shared_allowance(&view, &id, minutes);
    });
    view.on_detect_rule_kind(|value, exception| {
        slint_commands::detect_rule_kind(&value, exception)
    });
    view.set_website_kinds(labels(WEBSITE_KINDS));
    view.set_exception_kinds(labels(EXCEPTION_KINDS));
    view.set_import_kinds(labels(WEBSITE_KINDS[..4].iter().copied()));
    view.set_starters(model(
        page.borrow()
            .starters
            .iter()
            .map(|starter| {
                format!(
                    "{} · {} sites",
                    starter.name,
                    starter.domains.len() + starter.wildcards.len()
                )
                .into()
            })
            .collect(),
    ));

    view.set_starter_descriptions(model(
        page.borrow()
            .starters
            .iter()
            .map(|starter| starter.description.as_str().into())
            .collect(),
    ));
    view.set_schedule_hours(model(
        (0..schedule::HOURS)
            .map(|hour| schedule::hour_label(hour).into())
            .collect(),
    ));
    on!(on_open_schedule, |page, view, id| {
        if !id.is_empty() {
            let Some(list) = id.parse::<EntityId>().ok().and_then(|id| {
                page.lists
                    .iter()
                    .map(|summary| &summary.list)
                    .find(|list| list.id == id)
            }) else {
                return;
            };
            page.schedule
                .sync(Some(list), !schedule::ending_hours(list));
            page.set_selected(Some(list.id));
            feedback(&view, "", false);
        }
        view.set_page(2);
        page.cancel(&view);
        page.refresh(&view);
    });
    on!(on_schedule_open_exact, |page, view| {
        page.open_exact_schedule(&view);
    });
    on!(on_schedule_save_exact, |page, view, input| {
        page.save_exact_schedule(&view, &input);
    });
    on!(on_schedule_mode, |page, view, always| {
        page.schedule.always = always;
        page.schedule.paint = None;
        page.publish_schedule_grid(&view);
    });
    on!(on_schedule_preset, |page, view, preset| {
        page.schedule.week = schedule::Week::preset(preset);
        page.publish_schedule_grid(&view);
    });
    on!(on_schedule_day, |page, view, day| {
        if (0..7).contains(&day) {
            let start = day as usize * schedule::HOURS;
            page.schedule.week.toggle(start..start + schedule::HOURS);
            page.publish_schedule_grid(&view);
        }
    });
    on!(on_schedule_hour, |page, view, hour| {
        if (0..schedule::HOURS as i32).contains(&hour) {
            page.schedule
                .week
                .toggle((hour as usize..schedule::WEEK).step_by(schedule::HOURS));
            page.publish_schedule_grid(&view);
        }
    });
    on!(on_schedule_toggle_cell, |page, view, index| {
        if let Some(index) = schedule::cell_index(index) {
            page.schedule.start_paint(index);
            page.schedule.paint = None;
            page.publish_schedule_grid(&view);
        }
    });
    on!(on_schedule_start_paint, |page, view, index| {
        if let Some(index) = schedule::cell_index(index) {
            page.schedule.start_paint(index);
            page.publish_schedule_grid(&view);
        }
    });
    on!(on_schedule_paint_to, |page, view, index| {
        if let Some(index) = schedule::cell_index(index)
            && page.schedule.paint_to(index)
        {
            page.publish_schedule_grid(&view);
        }
    });
    on!(on_schedule_end_paint, |page, view| {
        page.schedule.paint = None;
        let _ = view;
    });
    on!(on_schedule_save, |page, view| {
        page.save_schedule(&view);
    });
    on!(on_schedule_close_dialog, |page, view| {
        page.close_schedule_dialog(&view);
    });
    on!(on_schedule_lock_toggle, |page, view| {
        if let Some(list) = page.selected_list() {
            let list_id = list.id;
            if list.scheduled_protection.is_some() {
                page.apply(
                    &view,
                    Command::ConfigureScheduledProtection {
                        list_id,
                        enabled: false,
                        lock: None,
                    },
                    "Scheduled protection turned off.",
                );
            } else {
                page.setup_schedule_lock(&view);
            }
        }
    });
    on!(on_schedule_lock_setup, |page, view| {
        page.setup_schedule_lock(&view);
    });
    on!(
        on_schedule_lock_save,
        |page, view, method, length, password| {
            page.save_schedule_lock(&view, method, &length, &password);
        }
    );
    on!(on_schedule_unlock, |page, view| {
        if view.get_page() == 2 && page.load_list_status(&view, false) {
            page.start_mindful(&view);
        }
    });
    on!(on_schedule_relock, |page, view| {
        if let Some(list) = page.selected_list() {
            let list_id = list.id;
            let command = if list.temporary_unlock_until().is_some() {
                Command::RelockProtection { list_id }
            } else {
                Command::RelockScheduledProtection { list_id }
            };
            page.apply(&view, command, "Protection locked again.");
        }
    });
    on!(on_open_override_settings, |page, view, id| {
        if let Ok(id) = id.parse::<EntityId>()
            && page.list(id).is_some()
            && !view.get_modal_active()
        {
            page.override_target = Some(id);
            page.publish_override_settings(&view);
            view.set_override_open(true);
        }
    });
    on!(
        on_save_override_settings,
        |page, view, enabled, question, answer| {
            if let Some(list_id) = page.override_target {
                let command = Command::SetIntentionalOverride {
                    list_id,
                    enabled,
                    question: question.into(),
                    answer: (!answer.is_empty()).then(|| answer.into()),
                };
                match execute(&page.state, command) {
                    Ok(_) => {
                        page.cancel(&view);
                        feedback(&view, "Intentional Override settings saved.", false);
                        page.refresh(&view);
                    }
                    Err(error) => {
                        view.set_override_notice(error.to_string().into());
                        page.load_list_status(&view, false);
                        page.publish_override_settings(&view);
                    }
                }
            }
        }
    );
    on!(on_toggle_override, |page, view, id| {
        if let Ok(list_id) = id.parse::<EntityId>()
            && let Some(config) = page
                .list(list_id)
                .and_then(|list| list.intentional_override.as_ref())
        {
            page.apply(
                &view,
                Command::SetIntentionalOverride {
                    list_id,
                    enabled: !config.enabled,
                    question: config.question.clone(),
                    answer: None,
                },
                "Intentional Override updated.",
            );
        }
    });
    on!(on_start_override_unlock, |page, view| {
        page.prepare_override_unlock(&view);
    });
    on!(on_cancel_override_unlock, |page, view| {
        page.close_override_unlock(&view);
    });
    on!(on_type_override_challenge, |page, view, key| {
        let (response, notice) = schedule::type_challenge(
            &view.get_override_challenge(),
            &view.get_override_response(),
            &key,
        );
        view.set_override_notice(notice.into());
        view.set_override_response(response.into());
        let _ = page;
    });
    on!(on_unlock_override_settings, |page, view, response| {
        page.unlock_override_settings(&view, &response);
    });
    on!(on_select_list, |page, view, index| {
        if let Some(id) = usize::try_from(index)
            .ok()
            .and_then(|index| page.lists.get(index))
            .map(|summary| summary.list.id)
        {
            page.select(&view, id);
        }
    });
    on!(on_change_tab, |page, view, tab| {
        if (page.tab == 1) != (tab == 1) {
            view.set_filter_kinds(rule_kinds(tab == 1));
        }
        page.rules_dirty |= page.tab != tab || page.filter != 0;
        page.tab = tab;
        page.filter = 0;
        view.set_kind_filter(0);
        page.cancel(&view);
        page.publish_rules(&view);
    });
    on!(on_filter, |page, view, query| {
        let timing = std::mem::take(&mut page.first_filter);
        let edit_started = timing.stamp();
        let query = query.trim().to_lowercase();
        if page.query != query {
            page.query = query;
            page.rules_dirty = true;
            page.publish_rules(&view);
        }
        let edit_handled = timing.stamp();
        edit_started.mark("first_filter_edit_started");
        edit_handled.mark("first_filter_edit_handled");
    });
    on!(on_filter_kind, |page, view, index| {
        if page.filter != index {
            page.filter = index;
            page.rules_dirty = true;
            page.publish_rules(&view);
        }
    });
    on!(on_refresh, |page, view| {
        page.cancel(&view);
        feedback(&view, "", false);
        page.refresh(&view);
    });
    on!(on_window_activated, |page, view| {
        if !view.get_modal_active() {
            match view.get_page() {
                3 => page.refresh_dashboard_on_focus(&view),
                4 => {
                    page.load_list_status(&view, false);
                    if let Err(error) = settings::refresh(&view, &page.state) {
                        settings::feedback(&view, Err(error));
                    }
                }
                _ => page.refresh(&view),
            }
        }
    });
    on!(on_add_rule, |page, view, kind, input| {
        if let Some(id) = page.selected {
            let prepared = if page.tab == 1 {
                slint_commands::add_exception(id, kind, &input).map(|cmd| (cmd, false))
            } else {
                slint_commands::add_website(id, kind, &input)
            };
            page.prepare(
                &view,
                prepared,
                "Add a rule that may block all websites?",
                "Rule saved.",
            );
        }
    });
    on!(on_import_rules, |page, view, kind, input| {
        if let Some(id) = page.selected {
            page.prepare(
                &view,
                slint_commands::bulk_import(id, kind, &input),
                "Import rules that may block all websites?",
                "Rules imported.",
            );
        }
    });
    on!(on_import_starter, |page, view, index| {
        if let Some(list_id) = page.selected
            && let Ok(index) = usize::try_from(index)
            && let Some(starter) = page.starters.get(index)
        {
            let mut count = 0;
            let mut failure = None;
            for command in starter.commands(list_id) {
                match execute(&page.state, command) {
                    Ok(CommandResult::Count(added)) => count += added,
                    result => {
                        failure = Some(result.err().map_or_else(
                            || "Unexpected import response.".to_owned(),
                            |error| error.to_string(),
                        ));
                        break;
                    }
                }
            }
            if let Some(error) = failure {
                feedback(
                    &view,
                    &format!("Imported {count} rules before the import stopped. {error}"),
                    true,
                );
            } else {
                feedback(&view, &format!("Imported {count} starter rules."), false);
            }
            page.refresh(&view);
        }
    });
    on!(on_remove_rule, |page, view, id, _title| {
        if let Some(list_id) = page.selected
            && let Ok(rule_id) = id.parse()
        {
            let command = if page.tab == 1 {
                Command::RemoveException {
                    list_id,
                    exception_id: rule_id,
                }
            } else {
                Command::RemoveWebsiteRule { list_id, rule_id }
            };
            page.apply(&view, command, "Rule removed.");
        }
    });
    on!(on_create_list, |page, view, name| {
        let name = name.trim();
        let command = if let Ok(id) = view.get_rename_target().parse() {
            Command::RenameBlockList {
                id,
                name: name.into(),
            }
        } else {
            Command::CreateBlockList { name: name.into() }
        };
        let creating = matches!(&command, Command::CreateBlockList { .. });
        match execute(&page.state, command) {
            Ok(result) => {
                if creating && let CommandResult::BlockList(list) = result {
                    view.global::<Theme>()
                        .set_added_row(list.id.to_string().into());
                }
                page.cancel(&view);
                feedback(&view, "Block list saved.", false);
                page.refresh(&view);
            }
            Err(error) if view.get_name_open() || !view.get_rename_target().is_empty() => {
                view.set_name_notice(error.to_string().into());
            }
            Err(error) => feedback(&view, &error.to_string(), true),
        }
    });
    on!(on_toggle_list, |page, view, id| {
        if let Ok(id) = id.parse()
            && let Some(list) = page.list(id)
        {
            let enabled = !list.enabled;
            let accepted = page.apply(
                &view,
                Command::ToggleBlockList { id, enabled },
                if enabled {
                    "List enabled."
                } else {
                    "List disabled."
                },
            );
            if enabled && accepted {
                view.invoke_celebrate_enable();
            }
        }
    });
    on!(on_delete_list, |page, view, id| {
        if let Ok(id) = id.parse()
            && page.list(id).is_some()
        {
            page.apply(
                &view,
                Command::DeleteBlockList { id },
                "Block list deleted.",
            );
        }
    });
    on!(on_confirm_pending, |page, view| {
        if let Some((command, message)) = page.pending.take() {
            page.cancel(&view);
            page.apply(&view, command, message);
        }
    });
    on!(on_cancel_pending, |page, view| {
        page.cancel(&view);
    });
    timing.mark("model_bind_completed");
    page.borrow_mut().refresh_timed(view, timing);
    match view.get_page() {
        navigation::DASHBOARD => view.invoke_dashboard_visibility_changed(),
        navigation::SETTINGS => view.invoke_settings_refresh(),
        _ => {}
    }
    timing.mark("initial_models_completed");
    Ok(())
}

#[derive(Default)]
struct ListModels {
    names: Rc<VecModel<slint::SharedString>>,
    rules: Rc<VecModel<RuleRow>>,
    lists: Rc<VecModel<ListRow>>,
}

impl ListModels {
    fn bind(&self, view: &WebsitesWindow) {
        view.set_lists(self.names.clone().into());
        view.set_rules(self.rules.clone().into());
        view.set_block_lists(self.lists.clone().into());
    }
}

struct Page {
    now: Box<dyn Fn() -> Instant>,
    first_filter: Timing,
    mindful: Option<protection::Session>,
    protection_target: Option<EntityId>,
    override_target: Option<EntityId>,
    state: Arc<Backend>,
    lists: Vec<ListSummary>,
    rules: ListRules,
    rules_dirty: bool,
    models: ListModels,
    focus_lock: Option<EntityId>,
    selected: Option<EntityId>,
    list_path: Option<PathBuf>,
    query: String,
    tab: i32,
    filter: i32,
    pending: Option<(Command, &'static str)>,
    schedule: schedule::Draft,
    allowances: allowances::PageState,
    dashboard: dashboard::Dashboard,
    dashboard_refreshed: Option<Instant>,
    applications: applications::Applications,
    starters: Vec<Starter>,
}

fn application_feedback(view: &WebsitesWindow, result: Result<(), String>, success: &str) {
    view.set_app_failed(result.is_err());
    view.set_app_notice(result.err().as_deref().unwrap_or(success).into());
}

impl Page {
    fn dashboard_refresh_due(&self, view: &WebsitesWindow) -> bool {
        view.get_dashboard_visible()
            && view.get_dashboard_ready()
            && !self.dashboard_refreshed.is_some_and(|at| {
                (self.now)().saturating_duration_since(at) < Duration::from_millis(250)
            })
    }

    fn refresh_dashboard_on_focus(&mut self, view: &WebsitesWindow) {
        if self.dashboard_refresh_due(view) {
            self.load_list_status(view, false);
            self.refresh_dashboard(view);
        }
    }

    fn refresh_dashboard(&mut self, view: &WebsitesWindow) {
        if !view.get_dashboard_visible() || !view.get_dashboard_ready() {
            return;
        }
        self.dashboard_refreshed = Some((self.now)());
        match self.dashboard.refresh(view, &self.state) {
            Ok(statistics) => {
                view.set_dashboard_overview_error("".into());
                view.set_dashboard_stats_error(statistics.err().unwrap_or_default().into());
            }
            Err(error) => view.set_dashboard_overview_error(error.into()),
        }
    }

    fn list(&self, id: EntityId) -> Option<&BlockList> {
        self.lists
            .iter()
            .map(|summary| &summary.list)
            .find(|list| list.id == id)
    }

    fn load_list_status(&mut self, view: &WebsitesWindow, include_rules: bool) -> bool {
        self.load_list_status_timed(view, include_rules, Timing::default())
    }

    fn load_list_status_timed(
        &mut self,
        view: &WebsitesWindow,
        include_rules: bool,
        timing: Timing,
    ) -> bool {
        timing.mark("list_snapshot_read_started");
        let snapshot = self.state.call(Request::ListSnapshot {
            selected: self.selected,
            include_rules,
        });
        timing.mark("list_snapshot_read_returned");
        let snapshot: ListSnapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                feedback(view, &error, true);
                return false;
            }
        };
        let selection_changed = self.selected != snapshot.selected;
        if selection_changed && self.selected.is_some() {
            self.close_protection(view);
        }
        self.set_selected(snapshot.selected);
        if self.lists.len() == snapshot.lists.len() {
            for (index, (old, new)) in self.lists.iter().zip(&snapshot.lists).enumerate() {
                if old.list.name != new.list.name {
                    self.models
                        .names
                        .set_row_data(index, new.list.name.as_str().into());
                }
            }
        } else {
            let names = snapshot
                .lists
                .iter()
                .map(|summary| summary.list.name.as_str().into())
                .collect();
            sync_rows(&self.models.names, names, |a, b| a == b);
        }
        self.lists = snapshot.lists;
        match snapshot.rules {
            Some(rules) => self.update_rules(rules),
            None if selection_changed => self.update_rules(ListRules::default()),
            None => {}
        }
        let index = self
            .lists
            .iter()
            .position(|summary| Some(summary.list.id) == self.selected);
        view.set_selected(index.map_or(-1, |index| index as i32));
        timing.mark("pomodoro_status_read_started");
        let status = execute(&self.state, Command::PomodoroStatus);
        timing.mark("pomodoro_status_read_returned");
        self.focus_lock = match status {
            Ok(CommandResult::PomodoroStatus(Some(status))) if status.locked_rounds_left > 0 => {
                Some(status.block_list_id)
            }
            _ => None,
        };
        if view.get_page() == 4 {
            settings::publish_duplicate_sources(view, &self.lists, self.focus_lock);
        }
        true
    }

    fn refresh(&mut self, view: &WebsitesWindow) {
        self.refresh_timed(view, Timing::default());
    }

    fn refresh_timed(&mut self, view: &WebsitesWindow, timing: Timing) {
        if !self.load_list_status_timed(view, view.get_page() == 0, timing) {
            timing.mark("initial_snapshot_failed");
            return;
        }
        timing.mark("blocking_health_read_started");
        let health = execute(&self.state, Command::GetBlockingHealth);
        timing.mark("blocking_health_read_returned");
        let warning = match health {
            Ok(CommandResult::BlockingHealth(health)) if health.is_failing() => {
                "Blocking is unavailable. Check the browser extension or hosts-file access."
            }
            Ok(CommandResult::BlockingHealth(health))
                if health.extension_only_rules && !health.extension_connected =>
            {
                "The browser extension is disconnected. Pattern rules may not be enforced."
            }
            Ok(CommandResult::BlockingHealth(health)) if !health.extension_connected => {
                "Browser extension disconnected. Domain blocking may still work through the hosts file."
            }
            _ => "",
        };
        timing.mark("model_publish_started");
        view.set_warning(warning.into());
        self.publish_rules(view);
        self.publish_list_rows();
        self.refresh_schedule(view);
        self.publish_override_settings(view);
        self.refresh_allowances(view);
        if view.get_page() == 5 {
            self.applications.refresh(view, &self.state, self.selected);
        }
    }

    fn add_application(
        &mut self,
        view: &WebsitesWindow,
        rule: focuser_common::types::AppMatchType,
    ) -> bool {
        let result = self
            .selected
            .ok_or_else(|| "Choose a block list.".to_owned())
            .and_then(|list_id| {
                if self.applications.has_rule(&rule) {
                    return Err("This rule already exists in the selected list.".into());
                }
                execute(&self.state, Command::AddAppRule { list_id, rule })
                    .map(|result| {
                        if let CommandResult::AppRule(rule) = result {
                            view.global::<Theme>()
                                .set_added_row(rule.id.to_string().into());
                        }
                    })
                    .map_err(|error| format!("Could not add application rule: {error}"))
            });
        let saved = result.is_ok();
        application_feedback(view, result, "Rule added.");
        if saved {
            self.applications.refresh(view, &self.state, self.selected);
        }
        saved
    }

    fn set_selected(&mut self, selected: Option<EntityId>) {
        if self.selected != selected {
            self.selected = selected;
            if let Some(path) = self.list_path.as_deref()
                && let Err(error) = navigation::save_list(path, selected)
            {
                tracing::warn!(%error, "Could not save the selected block list");
            }
        }
    }

    fn select(&mut self, view: &WebsitesWindow, id: EntityId) {
        if self.selected == Some(id) {
            return;
        }
        let rules = if view.get_page() == 0 {
            match self.state.call(Request::ListRules { id }) {
                Ok(rules) => rules,
                Err(error) => {
                    self.refresh(view);
                    feedback(view, &error, true);
                    return;
                }
            }
        } else {
            ListRules::default()
        };
        self.set_selected(Some(id));
        self.update_rules(rules);
        let index = self.lists.iter().position(|summary| summary.list.id == id);
        view.set_selected(index.map_or(-1, |index| index as i32));
        self.cancel(view);
        feedback(view, "", false);
        self.publish_rules(view);
        self.refresh_schedule(view);
        self.publish_override_settings(view);
        if view.get_page() == 5 {
            view.set_app_notice("".into());
            self.applications.refresh(view, &self.state, self.selected);
        }
    }

    fn cancel(&mut self, view: &WebsitesWindow) {
        self.pending = None;
        view.set_app_clear_confirm(false);
        self.schedule.paint = None;
        self.close_protection(view);
        self.close_schedule_dialog(view);
        self.close_override_unlock(view);
        self.override_target = None;
        view.set_override_open(false);
        view.set_name_open(false);
        view.set_rename_target("".into());
        view.set_name_notice("".into());
        view.set_list_name("".into());
        view.set_confirmation("".into());
    }

    fn confirm(
        &mut self,
        view: &WebsitesWindow,
        command: Command,
        prompt: &str,
        message: &'static str,
    ) {
        self.pending = Some((command, message));
        view.set_confirmation(prompt.into());
    }

    fn prepare(
        &mut self,
        view: &WebsitesWindow,
        prepared: Result<(Command, bool), &'static str>,
        prompt: &str,
        message: &'static str,
    ) {
        match prepared {
            Ok((command, true)) => self.confirm(view, command, prompt, message),
            Ok((command, false)) => {
                self.apply(view, command, message);
            }
            Err(error) => feedback(view, error, true),
        }
    }

    fn apply(&mut self, view: &WebsitesWindow, command: Command, message: &str) -> bool {
        let removed = match &command {
            Command::RemoveWebsiteRule { rule_id, .. } => Some(*rule_id),
            Command::RemoveException { exception_id, .. } => Some(*exception_id),
            Command::DeleteBlockList { id } => Some(*id),
            _ => None,
        };
        let added_rule = matches!(
            &command,
            Command::AddWebsiteRule { .. } | Command::AddException { .. }
        );
        let result = execute(&self.state, command);
        let accepted = result.is_ok();
        match result {
            Ok(result) => {
                let theme = view.global::<Theme>();
                if let Some(id) = removed {
                    theme.set_removed_row(id.to_string().into());
                }
                if added_rule {
                    let id = match &result {
                        CommandResult::WebsiteRule(rule) => Some(rule.id),
                        CommandResult::Exception(rule) => Some(rule.id),
                        _ => None,
                    };
                    if let Some(id) = id {
                        theme.set_added_row(id.to_string().into());
                    }
                }
                let status = match result {
                    CommandResult::BlockList(_) => {
                        view.set_list_name("".into());
                        message.to_owned()
                    }
                    CommandResult::Count(count) => {
                        view.set_bulk_text("".into());
                        format!("Imported {count} rules.")
                    }
                    CommandResult::WebsiteRule(_) | CommandResult::Exception(_) => {
                        view.invoke_clear_rule_draft();
                        message.to_owned()
                    }
                    _ => message.to_owned(),
                };
                feedback(view, &status, false);
            }
            Err(error) => feedback(view, &error.to_string(), true),
        }
        self.refresh(view);
        accepted
    }

    fn update_rules(&mut self, rules: ListRules) {
        if self.rules != rules {
            self.rules = rules;
            self.rules_dirty = true;
        }
    }

    fn publish_rules(&mut self, view: &WebsitesWindow) {
        view.set_blocked_count(self.rules.websites.len() as i32);
        view.set_exception_count(self.rules.exceptions.len() as i32);
        view.set_empty_message(
            match self.selected {
                None => "",
                _ if !self.query.is_empty() || self.filter > 0 => "No rules match these filters.",
                _ if self.tab == 1 => "This list has no exceptions.",
                _ => "This list has no blocked websites.",
            }
            .into(),
        );
        if self.tab == 2 || !std::mem::take(&mut self.rules_dirty) {
            return;
        }
        let filter_kinds = if self.tab == 1 {
            &EXCEPTION_KINDS[..]
        } else {
            &WEBSITE_KINDS[..]
        };
        let selected_kind = usize::try_from(self.filter - 1)
            .ok()
            .and_then(|index| filter_kinds.get(index).copied());
        let row = |id: EntityId, title: &str, kind: &str, paused| {
            slint_commands::matches_rule(title, kind, &self.query, selected_kind).then(|| RuleRow {
                id: id.to_string().into(),
                title: title.into(),
                kind: kind.into(),
                paused,
                mark: monogram(title).into(),
                tint: tile_tint(title),
            })
        };
        let rows = {
            if self.tab == 1 {
                self.rules
                    .exceptions
                    .iter()
                    .filter_map(|exception| {
                        let (kind, title) = match &exception.exception_type {
                            ExceptionType::Domain(title) => ("Domain", title.as_str()),
                            ExceptionType::Wildcard(title) => ("Wildcard", title.as_str()),
                            ExceptionType::UrlPath(title) => ("URL path", title.as_str()),
                            ExceptionType::LocalFiles => ("Local files", "Local file URLs"),
                        };
                        row(exception.id, title, kind, false)
                    })
                    .collect()
            } else {
                self.rules
                    .websites
                    .iter()
                    .filter_map(|rule| {
                        let (kind, title) = match &rule.match_type {
                            WebsiteMatchType::Domain(title) => ("Domain", title.as_str()),
                            WebsiteMatchType::Keyword(title) => ("Keyword", title.as_str()),
                            WebsiteMatchType::Wildcard(title) => ("Wildcard", title.as_str()),
                            WebsiteMatchType::UrlPath(title) => ("URL path", title.as_str()),
                            WebsiteMatchType::EntireInternet => ("Entire internet", "All websites"),
                        };
                        row(rule.id, title, kind, !rule.enabled)
                    })
                    .collect()
            }
        };
        sync_rows(&self.models.rules, rows, |a, b| a.id == b.id);
    }

    fn publish_list_rows(&self) {
        let rows: Vec<_> = self
            .lists
            .iter()
            .map(|summary| {
                let list = &summary.list;
                let lock = list.effective_protection();
                let scheduled = list.scheduled_lock_state() == ScheduledLockState::Locked;
                let focus = self.focus_lock == Some(list.id);
                let restricted = focus || lock.as_ref().is_some_and(|p| p.prevent_modification);
                let active_lock = lock.as_ref().filter(|_| list.enabled);
                let protection = if let Some(lock) = active_lock {
                    lock.remaining_seconds().map_or_else(
                        || "Protected until unlocked".into(),
                        |seconds| format!("Protected · {} min left", seconds.div_ceil(60)),
                    )
                } else if scheduled {
                    "Scheduled protection".into()
                } else if focus {
                    "Focus session lock".into()
                } else {
                    String::new()
                };
                let protected = active_lock.is_some() || scheduled || focus;
                let remaining = protection::remaining(list);
                let temporary = !remaining.is_empty();
                let protection = match (temporary, protection.is_empty()) {
                    (true, false) => format!("{remaining} · {protection}"),
                    (true, true) => remaining,
                    _ => protection,
                };
                let (lock_action, can_change_lock) = if temporary {
                    ("Relock now", true)
                } else if !protected {
                    ("Lock", true)
                } else if active_lock.is_some() && list.effective_lock().is_some() {
                    ("Unlock", true)
                } else {
                    let label = if list.manual_protection().is_some() {
                        "Locked until expiry"
                    } else {
                        "Protected"
                    };
                    (label, false)
                };
                let legacy_override = list
                    .intentional_override_protection
                    .as_ref()
                    .is_some_and(|p| p.is_active());
                let override_locked = lock.is_some() || focus || legacy_override;
                ListRow {
                    legacy_override,
                    override_locked,
                    override_configured: list.intentional_override.is_some(),
                    override_enabled: list
                        .intentional_override
                        .as_ref()
                        .is_some_and(|config| config.enabled),
                    id: list.id.to_string().into(),
                    title: list.name.as_str().into(),
                    enabled: list.enabled,
                    active: list.is_effectively_active(),
                    protection: protection.into(),
                    restricted,
                    can_delete: !restricted && !temporary && !legacy_override,
                    protected,
                    // Temporary unlock permits editing while the list stays enabled.
                    can_toggle: !list.enabled || (!temporary && !restricted),
                    temporary,
                    lock_action: lock_action.into(),
                    can_change_lock,
                    sites: summary.website_count as i32,
                    apps: summary.application_count as i32,
                    exceptions: summary.exception_count as i32,
                }
            })
            .collect();
        sync_rows(&self.models.lists, rows, |a, b| a.id == b.id);
    }
}

// Preserve existing items for content edits and single insertions/deletions.
// A bulk replacement or reordering can reset the contents of the same model.
fn sync_rows<T: Clone + PartialEq + 'static>(
    model: &VecModel<T>,
    rows: Vec<T>,
    same_id: impl Fn(&T, &T) -> bool,
) {
    let old_len = model.row_count();
    let unchanged = model
        .iter()
        .zip(&rows)
        .take_while(|(old, new)| old == *new)
        .count();
    let prefix = unchanged
        + model
            .iter()
            .skip(unchanged)
            .zip(&rows[unchanged..])
            .take_while(|(old, new)| same_id(old, new))
            .count();
    match (old_len - prefix, rows.len() - prefix) {
        (0, 0) => {}
        (old, new)
            if new == old + 1
                && model
                    .iter()
                    .skip(prefix)
                    .zip(&rows[prefix + 1..])
                    .all(|(old, new)| same_id(&old, new)) =>
        {
            model.insert(prefix, rows[prefix].clone());
        }
        (old, new)
            if old == new + 1
                && model
                    .iter()
                    .skip(prefix + 1)
                    .zip(&rows[prefix..])
                    .all(|(old, new)| same_id(&old, new)) =>
        {
            model.remove(prefix);
        }
        _ => {
            model.set_vec(rows);
            return;
        }
    }
    for (index, row) in rows.into_iter().enumerate().skip(unchanged) {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}

fn rule_kinds(exceptions: bool) -> ModelRc<slint::SharedString> {
    let kinds = if exceptions {
        &EXCEPTION_KINDS[..]
    } else {
        &WEBSITE_KINDS[..]
    };
    labels(std::iter::once("All types").chain(kinds.iter().copied()))
}

fn feedback(view: &WebsitesWindow, message: &str, failed: bool) {
    view.set_status(message.into());
    view.set_failed(failed);
}

fn publish_countdown(
    text: &str,
    current: ModelRc<slint::SharedString>,
    set: impl FnOnce(ModelRc<slint::SharedString>),
) {
    // A tick usually changes just the last digit. Keep the model and the
    // other strings intact, including across pauses and repeated refreshes.
    if let Some(rows) = current
        .as_any()
        .downcast_ref::<VecModel<slint::SharedString>>()
        && rows.row_count() == text.chars().count()
    {
        for (index, ch) in text.chars().enumerate() {
            let mut buf = [0; 4];
            let digit: &str = ch.encode_utf8(&mut buf);
            if rows.row_data(index).as_deref() != Some(digit) {
                rows.set_row_data(index, digit.into());
            }
        }
        return;
    }
    dashboard::publish_rows(
        current,
        set,
        text.chars().map(|ch| ch.to_string().into()).collect(),
    );
}

fn set_schedule_countdown(view: &WebsitesWindow, text: String) {
    let time = text
        .strip_prefix("Editing unlocked · ")
        .and_then(|label| label.strip_suffix(" left"))
        .unwrap_or_default();
    publish_countdown(time, view.get_schedule_remaining_digits(), |digits| {
        view.set_schedule_remaining_digits(digits);
    });
    view.set_schedule_remaining(text.into());
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn labels<'a>(names: impl IntoIterator<Item = &'a str>) -> ModelRc<slint::SharedString> {
    model(names.into_iter().map(Into::into).collect())
}
fn monogram(title: &str) -> String {
    title
        .trim_start_matches("www.")
        .chars()
        .find(char::is_ascii_alphanumeric)
        .unwrap_or('?')
        .to_ascii_uppercase()
        .to_string()
}

fn tile_tint(title: &str) -> slint::Color {
    // Use the same case-sensitive djb2 bucket as the React target icons.
    const TINTS: [u32; 8] = [
        0x30305b, 0x194044, 0x50391f, 0x492542, 0x194533, 0x572822, 0x254052, 0x382a56,
    ];
    let hash = title
        .encode_utf16()
        .fold(5381i32, |hash, ch| hash.wrapping_mul(33) ^ i32::from(ch));
    slint::Color::from_argb_encoded(0xff000000 | TINTS[hash.unsigned_abs() as usize % TINTS.len()])
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppState;
    use focuser_app::execute;
    use focuser_core::{BlockEngine, Database};
    use slint::{
        Model, PlatformError,
        platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow},
    };

    struct Offscreen;

    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }
    }

    #[test]
    fn countdown_reuses_digits_across_ticks_and_hour_boundaries() {
        let mut digits = ModelRc::default();
        publish_countdown("1:00:00", digits.clone(), |rows| digits = rows);
        for text in ["1:00:00", "59:59", "59:58", ""] {
            publish_countdown(text, digits.clone(), |_| panic!("replaced the digit model"));
            let rendered: String = digits.iter().map(|digit| digit.to_string()).collect();
            assert_eq!(rendered, text);
        }
    }

    #[test]
    fn celebration_requires_a_successful_user_enable() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let list = BlockList::new("Focus");
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        view.set_page(1);
        bind(&view, Backend::local(state.clone())).unwrap();
        let id = slint::SharedString::from(list.id.to_string());
        assert!(!view.get_celebration_running());
        view.invoke_toggle_list(id.clone());
        assert!(!view.get_failed());
        assert!(
            !view.get_celebration_running(),
            "disabling is not a celebration"
        );
        execute(
            &state,
            Command::ToggleBlockList {
                id: list.id,
                enabled: true,
            },
        )
        .unwrap();
        view.invoke_refresh();
        assert!(
            !view.get_celebration_running(),
            "background changes are not celebrations"
        );
        view.invoke_toggle_list(id.clone());
        view.invoke_toggle_list(id.clone());
        assert!(!view.get_failed());
        assert!(view.get_celebration_running());
        view.invoke_stop_celebration();
        execute(
            &state,
            Command::EnableProtection {
                list_id: list.id,
                duration_minutes: Some(10),
                prevent_modification: true,
                prevent_service_stop: false,
                prevent_uninstall: false,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_refresh();
        view.invoke_toggle_list(id);
        assert!(view.get_failed());
        assert!(!view.get_celebration_running());
    }

    #[test]
    fn restored_dashboard_keeps_unopened_website_rules_lazy() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let CommandResult::BlockList(list) = execute(
            &state,
            Command::CreateBlockList {
                name: "Focus".into(),
            },
        )
        .unwrap() else {
            panic!("expected a list")
        };
        execute(
            &state,
            Command::AddWebsiteRule {
                list_id: list.id,
                rule: WebsiteMatchType::Domain("focus.test".into()),
            },
        )
        .unwrap();
        let view = WebsitesWindow::new().unwrap();
        view.set_page(3);
        bind(&view, Backend::local(state)).unwrap();
        assert_eq!(view.get_rules().row_count(), 0);
        view.invoke_show_websites();
        assert_eq!(view.get_page(), 0, "explicit navigation wins");
        assert_eq!(view.get_rules().row_count(), 1);
    }

    #[test]
    fn settings_opens_and_browser_preferences_obey_the_engine_lock() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let CommandResult::BlockList(list) = execute(
            &state,
            Command::CreateBlockList {
                name: "Focus".into(),
            },
        )
        .unwrap() else {
            panic!("expected a list")
        };
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.invoke_show_settings();
        assert_eq!(view.get_page(), 4);
        assert!(view.get_settings_values().ready);
        assert!(view.get_settings_values().version.starts_with("Focuser "));
        view.invoke_settings_save("extension_grace_period".into(), "120".into());
        assert_eq!(view.get_settings_values().grace, "120");

        execute(
            &state,
            Command::EnableProtection {
                list_id: list.id,
                duration_minutes: Some(10),
                prevent_uninstall: false,
                prevent_service_stop: false,
                prevent_modification: true,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_settings_save("extension_grace_period".into(), "180".into());
        assert!(view.get_settings_failed());
        assert!(view.get_settings_values().restore_locked);
        assert_eq!(view.get_settings_values().grace, "120");
        view.invoke_settings_save("extension_grace_period".into(), "60".into());
        assert!(!view.get_settings_failed());
        assert_eq!(view.get_settings_values().grace, "60");
    }

    #[test]
    fn dashboard_loads_details_after_first_frame_and_refreshes_both_summaries_after_delete() {
        use crate::platform::slint_backend::take_dashboard_requests;
        use chrono::{Days, Local};
        use std::cell::Cell;

        use super::super::slint_visual_tests::{draw, setup};
        use slint::{LogicalPosition, PhysicalSize, platform::WindowEvent};

        let (surface, tick) = setup();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let today = Local::now().date_naive();
        {
            let engine = state.engine.lock().unwrap();
            let db = engine.db();
            db.record_usage_on("example.com", &today.to_string(), 4, 90)
                .unwrap();
            db.record_usage_on("editor.exe", &(today - Days::new(5)).to_string(), 7, 100)
                .unwrap();
        }
        let view = WebsitesWindow::new().unwrap();
        let clock = Rc::new(Cell::new(Instant::now()));
        let now = clock.clone();
        bind_with_clock(&view, Backend::local(state.clone()), move || now.get()).unwrap();
        view.set_page(3);
        view.invoke_window_activated();
        assert_eq!(take_dashboard_requests(), 0);
        view.invoke_dashboard_visibility_changed();
        view.invoke_dashboard_refresh();
        view.invoke_dashboard_live();
        assert_eq!(take_dashboard_requests(), 0);
        assert_eq!(view.get_statistics_totals().row_count(), 0);

        let (width, height) = (1100, 800);
        view.show().unwrap();
        surface.set_size(PhysicalSize::new(width as u32, height as u32));
        tick(0);
        let first = draw(&surface, width, height);
        assert_eq!(take_dashboard_requests(), 0);
        view.invoke_dashboard_frame_presented();
        assert_eq!(take_dashboard_requests(), 2);
        let overview = view.get_overview_stats();
        let activity = view.get_activity_summary();
        let totals = view.get_statistics_totals();
        let days = view.get_dashboard_days();
        let ranked = view.get_dashboard_ranked();
        tick(0);
        let loaded = draw(&surface, width, height);
        assert_ne!(first, loaded);
        if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
            let directory = PathBuf::from(directory);
            std::fs::create_dir_all(&directory).unwrap();
            let save = |name, pixels: Vec<slint::Rgb8Pixel>| {
                let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
                ppm.extend(
                    pixels
                        .into_iter()
                        .flat_map(|pixel| [pixel.r, pixel.g, pixel.b]),
                );
                std::fs::write(directory.join(name), ppm).unwrap();
            };
            view.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(700.0, 600.0),
                delta_x: 0.0,
                delta_y: -850.0,
            });
            tick(200);
            view.window().request_redraw();
            let scrolled = draw(&surface, width, height);
            assert_ne!(loaded, scrolled, "statistics are reachable by scrolling");
            save("dashboard.ppm", loaded);
            save("dashboard-statistics.ppm", scrolled);
        }
        view.invoke_dashboard_preset_selected(1);
        assert_eq!(
            view.get_dashboard_focus_dials()
                .row_data(0)
                .unwrap()
                .seconds,
            3000
        );
        tick(450);
        view.window().request_redraw();
        draw(&surface, width, height);
        assert_eq!(
            take_dashboard_requests(),
            0,
            "preset ring motion stays in the UI"
        );
        assert_eq!(overview.row_data(0).unwrap().value, "4");
        assert_eq!(totals.row_data(0).unwrap().value, "11");
        assert_eq!(
            view.get_activity_summary(),
            "11 blocked attempts · 3m 10s tracked activity"
        );
        view.invoke_dashboard_frame_presented();
        view.invoke_window_activated();
        view.invoke_dashboard_refresh();
        assert_eq!(take_dashboard_requests(), 0);
        clock.set(clock.get() + Duration::from_secs(1));
        view.invoke_window_activated();
        assert_eq!(take_dashboard_requests(), 1);
        assert!(view.get_overview_stats() == overview);
        assert_eq!(view.get_activity_summary(), activity);
        assert!(view.get_statistics_totals() == totals);
        assert!(view.get_dashboard_days() == days);
        assert!(view.get_dashboard_ranked() == ranked);
        assert_eq!(days.row_count(), 7);
        assert_eq!(
            view.get_dashboard_ranked().row_data(0).unwrap().name,
            "editor.exe"
        );

        view.set_dashboard_chart(1);
        view.invoke_dashboard_chart_changed();
        view.invoke_dashboard_target_selected(1);
        assert_eq!(
            view.get_dashboard_lines().row_data(0).unwrap().label,
            "example.com  4"
        );

        let capture_metric = |name, ms| {
            if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
                // Preview time advances the existing 1-second live timer.
                // Chart changes themselves do not read dashboard data.
                assert_eq!(take_dashboard_requests(), 0);
                tick(ms);
                assert_eq!(take_dashboard_requests(), 1);
                view.window().request_redraw();
                super::super::slint_visual_tests::save_frame(
                    &PathBuf::from(directory),
                    name,
                    width,
                    height,
                    draw(&surface, width, height),
                );
            }
        };
        capture_metric("statistics-individual-blocked-attempts.ppm", 1400);
        view.set_dashboard_metric(1);
        view.invoke_dashboard_chart_changed();
        assert_eq!(
            view.get_dashboard_lines().row_data(0).unwrap().label,
            "example.com  1m 30s"
        );
        assert!(
            view.get_dashboard_chart_summary()
                .contains("1m 30s recorded")
        );
        assert_eq!(totals.row_data(1).unwrap().value, "3m 10s");
        capture_metric("statistics-individual-time-recorded.ppm", 2700);

        assert_eq!(ranked.row_data(0).unwrap().recorded, "1m 40s");
        view.set_dashboard_range(0);
        view.invoke_dashboard_range_changed();
        assert_eq!(view.get_dashboard_days().row_count(), 1);
        assert!(view.get_dashboard_ranked() == ranked);
        assert_eq!(ranked.row_data(0).unwrap().recorded, "1m 40s");
        assert_eq!(ranked.row_data(0).unwrap().attempts, "7");
        assert_eq!(view.get_statistics_totals().row_data(0).unwrap().value, "4");

        assert_eq!(take_dashboard_requests(), 1);
        view.set_page(0);
        view.invoke_dashboard_visibility_changed();
        view.invoke_dashboard_clear();
        state
            .engine
            .lock()
            .unwrap()
            .db()
            .record_usage_on("example.com", &today.to_string(), 9, 90)
            .unwrap();
        view.invoke_dashboard_refresh();
        view.invoke_dashboard_live();
        assert_eq!(take_dashboard_requests(), 0);
        assert_eq!(view.get_statistics_totals().row_data(0).unwrap().value, "4");

        view.set_page(3);
        view.invoke_dashboard_visibility_changed();
        assert_eq!(take_dashboard_requests(), 0);
        view.invoke_dashboard_frame_presented();
        assert_eq!(take_dashboard_requests(), 2);
        assert_eq!(totals.row_data(0).unwrap().value, "9");
        view.invoke_dashboard_clear();
        assert_eq!(view.get_dashboard_ranked().row_count(), 0);
        assert_eq!(view.get_statistics_totals().row_data(0).unwrap().value, "0");
        assert_eq!(view.get_overview_stats().row_data(0).unwrap().value, "0");
    }

    #[test]
    fn all_time_count_time_can_be_enabled_in_native_allowances() {
        use super::super::slint_visual_tests::{draw, save_frame, setup};
        use slint::PhysicalSize;

        let (surface, tick) = setup();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("All Time focus");
        list.websites
            .push(focuser_common::types::WebsiteRule::domain("example.com"));
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state)).unwrap();
        view.global::<Theme>().set_reduced_motion(true);
        view.invoke_navigate_page(navigation::ALLOWANCES);
        view.invoke_set_shared_allowance(list.id.to_string().into(), 30);
        let shared = view.get_shared_allowance_rows().row_data(0).unwrap();
        assert_eq!(shared.minutes, 30);
        assert!(!shared.has_hours);
        assert_eq!(shared.status, "30m left");

        if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
            view.show().unwrap();
            for (width, height, time) in [(1200, 850, 0), (760, 740, 300)] {
                surface.set_size(PhysicalSize::new(width as u32, height as u32));
                tick(time);
                view.window().request_redraw();
                save_frame(
                    &PathBuf::from(&directory),
                    &format!("allowance-card-all-time-{width}.ppm"),
                    width,
                    height,
                    draw(&surface, width, height),
                );
            }
        }
    }

    #[test]
    fn unified_allowances_filter_edit_and_capture_candidate_pages() {
        use super::super::{
            Theme,
            offscreen_loop::{Event, Proxy, in_isolated_process},
            slint_visual_tests::{draw, save_frame, setup_with_proxy},
        };
        use focuser_common::{
            allowance::{Allowance, AllowanceMatch},
            types::{AppRule, ExceptionRule, WebsiteRule},
        };
        use slint::{
            LogicalPosition, PhysicalSize,
            platform::{PointerEventButton, WindowEvent},
        };

        if !in_isolated_process(concat!(
            module_path!(),
            "::unified_allowances_filter_edit_and_capture_candidate_pages"
        )) {
            return;
        }
        let (events, loop_events) = std::sync::mpsc::channel();
        let (surface, tick) = setup_with_proxy(Some(Proxy(events)));
        let drain_callbacks = || {
            let mut dispatched = 0;
            while let Ok(event) = loop_events.try_recv() {
                let Event::Run(callback) = event else {
                    panic!("unexpected quit while capturing the candidate pages");
                };
                callback();
                dispatched += 1;
            }
            dispatched
        };
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Weekday focus and personal projects");
        list.applications.push(AppRule::path(
            r"C:\Program Files\Creative Studio\studio.exe",
        ));
        list.applications
            .push(AppRule::window_title("Distraction workspace"));
        list.websites.push(WebsiteRule::domain("example.com"));
        list.exceptions.push(ExceptionRule {
            id: focuser_common::types::new_id(),
            exception_type: ExceptionType::Domain("docs.example.com".into()),
            enabled: true,
        });
        list.applications.push(AppRule {
            id: focuser_common::types::new_id(),
            match_type: focuser_common::types::AppMatchType::ExecutableFolder {
                path: r"C:\Creative Tools".into(),
                include_subfolders: true,
            },
            enabled: true,
        });
        db.create_block_list(&list).unwrap();
        for (target, minutes, used) in [
            (AllowanceMatch::Domain("example.com".into()), 30, 483),
            (
                AllowanceMatch::AppFolder {
                    path: r"C:\Creative Tools".into(),
                    include_subfolders: true,
                },
                25,
                290,
            ),
            (
                AllowanceMatch::AppPath(r"C:\Program Files\Creative Studio\studio.exe".into()),
                45,
                766,
            ),
            (
                AllowanceMatch::AppWindowTitle("Distraction workspace".into()),
                10,
                600,
            ),
        ] {
            let row = Allowance::new(target, minutes * 60, true);
            db.create_allowance(&row).unwrap();
            db.increment_allowance_usage(row.id, used).unwrap();
        }
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.global::<Theme>().set_reduced_motion(true);
        view.show().unwrap();
        view.invoke_open_allowance(2, r"C:\Program Files\Creative Studio\studio.exe".into());
        assert_eq!(view.get_page(), navigation::ALLOWANCES);
        assert!(!view.get_allowance_edit_id().is_empty());
        view.invoke_add_allowance(2, view.get_allowance_target(), 35, true);
        let model = view.get_allowance_rows();
        assert_eq!(model.row_count(), 4);
        assert!(model.iter().any(|row| row.app && row.minutes == 35));
        view.set_allowance_filter(1);
        view.invoke_allowance_filter_changed();
        assert_eq!(model.row_count(), 1);
        assert!(!model.row_data(0).unwrap().app);
        view.set_allowance_filter(2);
        view.invoke_allowance_filter_changed();
        assert_eq!(model.row_count(), 3);
        assert!(model.iter().all(|row| row.app));
        view.set_allowance_filter(0);
        view.invoke_allowance_filter_changed();
        assert_eq!(model.row_count(), 4);
        view.invoke_open_allowance(1, "reader.exe".into());
        assert!(view.get_allowance_edit_id().is_empty());
        view.invoke_add_allowance(1, view.get_allowance_target(), 15, true);
        assert_eq!(model.row_count(), 5);

        let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW").map(PathBuf::from)
        else {
            return;
        };
        let website = model.iter().find(|row| !row.app).unwrap();
        view.invoke_open_allowance_protection(website.id.clone());
        view.invoke_save_protection(
            1,
            "".into(),
            "16".into(),
            "preview".into(),
            false,
            false,
            false,
        );
        view.invoke_set_allowance_minutes(website.id.clone(), 7);
        assert!(
            model
                .iter()
                .any(|row| !row.app && row.protected && row.spent)
        );
        let today = chrono::Local::now().date_naive().to_string();
        let engine = state.engine.lock().unwrap();
        for (target, attempts) in [
            ("example.com", 24),
            ("studio.exe", 12),
            ("docs.example.com", 7),
        ] {
            engine
                .db()
                .record_usage_on(target, &today, attempts, 40)
                .unwrap();
        }
        drop(engine);
        let mut application_callbacks = 0;
        let mut at = 0;
        for (width, height) in [(1200, 850), (760, 700)] {
            surface.set_size(PhysicalSize::new(width as u32, height as u32));
            for (page, label, tab) in [
                (navigation::DASHBOARD, "dashboard-default", 0),
                (navigation::BLOCK_LISTS, "block-lists", 0),
                (navigation::WEBSITES, "websites", 0),
                (navigation::WEBSITES, "exceptions", 1),
                (navigation::APPLICATIONS, "applications", 0),
                (navigation::ALLOWANCES, "mixed-allowances", 0),
                (navigation::SCHEDULE, "schedule", 0),
                (navigation::SETTINGS, "settings", 0),
            ] {
                if page == navigation::WEBSITES {
                    view.invoke_open_list_rules(list.id.to_string().into(), page, tab);
                } else {
                    view.invoke_navigate_page(page);
                }
                view.window().request_redraw();
                at += 100;
                tick(at);
                let first = draw(&surface, width, height);
                let dispatched = drain_callbacks();
                if page == navigation::APPLICATIONS {
                    application_callbacks += dispatched;
                }
                if page == navigation::DASHBOARD {
                    view.invoke_dashboard_frame_presented();
                }
                if page == navigation::APPLICATIONS {
                    for y in (215..310).step_by(8) {
                        let position = LogicalPosition::new(110.0, y as f32);
                        view.window().dispatch_event(WindowEvent::PointerPressed {
                            position,
                            button: PointerEventButton::Left,
                        });
                        view.window().dispatch_event(WindowEvent::PointerReleased {
                            position,
                            button: PointerEventButton::Left,
                        });
                        view.window().dispatch_event(WindowEvent::KeyPressed {
                            text: slint::platform::Key::DownArrow.into(),
                        });
                        if view.get_app_kind() == 1 {
                            view.set_app_kind(0);
                            break;
                        }
                    }
                }
                view.window().request_redraw();
                at += 100;
                tick(at);
                let frame = draw(&surface, width, height);
                save_frame(
                    &directory,
                    &format!("{label}-{width}.ppm"),
                    width,
                    height,
                    frame.clone(),
                );
                if page == navigation::DASHBOARD {
                    view.set_dashboard_focus_running(true);
                    view.set_dashboard_focus_time("24:58".into());
                    view.set_dashboard_focus_digits(labels(["2", "4", ":", "5", "8"]));
                    view.set_dashboard_focus_progress(0.34);
                    view.set_dashboard_focus_phase("Focus".into());
                    view.set_dashboard_focus_detail("Round 1 of 4".into());
                    view.window().request_redraw();
                    at += 100;
                    tick(at);
                    save_frame(
                        &directory,
                        &format!("focus-countdown-{width}.ppm"),
                        width,
                        height,
                        draw(&surface, width, height),
                    );
                    view.global::<Theme>().set_reduced_motion(false);
                    view.set_dashboard_focus_time("24:57".into());
                    publish_countdown("24:57", view.get_dashboard_focus_digits(), |digits| {
                        view.set_dashboard_focus_digits(digits);
                    });
                    view.window().request_redraw();
                    tick(at);
                    draw(&surface, width, height);
                    at += 75;
                    tick(at);
                    view.window().request_redraw();
                    save_frame(
                        &directory,
                        &format!("focus-countdown-transition-{width}.ppm"),
                        width,
                        height,
                        draw(&surface, width, height),
                    );
                    view.global::<Theme>().set_reduced_motion(true);
                    view.set_dashboard_focus_running(false);
                    view.window().dispatch_event(WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(width as f32 / 2.0, height as f32 / 2.0),
                        delta_x: 0.0,
                        delta_y: -850.0,
                    });
                    for (mode, name) in [(0, "bars"), (1, "individual"), (2, "detailed")] {
                        view.set_dashboard_chart(mode);
                        view.window().request_redraw();
                        at += 100;
                        tick(at);
                        save_frame(
                            &directory,
                            &format!("statistics-{name}-{width}.ppm"),
                            width,
                            height,
                            draw(&surface, width, height),
                        );
                    }
                    view.set_dashboard_chart(0);
                }
                let dispatched = drain_callbacks();
                if page == navigation::APPLICATIONS {
                    application_callbacks += dispatched;
                    assert_ne!(
                        first, frame,
                        "the rule type selector responds to pointer input"
                    );
                    view.window().dispatch_event(WindowEvent::PointerPressed {
                        position: LogicalPosition::new(width as f32 - 30.0, 100.0),
                        button: PointerEventButton::Left,
                    });
                    view.window().dispatch_event(WindowEvent::PointerReleased {
                        position: LogicalPosition::new(width as f32 - 30.0, 100.0),
                        button: PointerEventButton::Left,
                    });
                }
                if page == navigation::SETTINGS {
                    view.window().dispatch_event(WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(width as f32 / 2.0, height as f32 / 2.0),
                        delta_x: 0.0,
                        delta_y: -430.0,
                    });
                    view.window().request_redraw();
                    at += 100;
                    tick(at);
                    save_frame(
                        &directory,
                        &format!("settings-extensions-{width}.ppm"),
                        width,
                        height,
                        draw(&surface, width, height),
                    );
                    view.window().dispatch_event(WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(width as f32 / 2.0, height as f32 / 2.0),
                        delta_x: 0.0,
                        delta_y: -6000.0,
                    });
                    view.window().request_redraw();
                    at += 100;
                    tick(at);
                    let bottom = draw(&surface, width, height);
                    save_frame(
                        &directory,
                        &format!("settings-bottom-{width}.ppm"),
                        width,
                        height,
                        bottom.clone(),
                    );
                    assert_ne!(first, bottom, "Settings scrolls to the bottom content");
                    if width == 760 {
                        let (scaled_width, scaled_height) = (width * 3 / 2, height * 3 / 2);
                        view.window()
                            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
                        surface
                            .set_size(PhysicalSize::new(scaled_width as u32, scaled_height as u32));
                        view.window().request_redraw();
                        at += 100;
                        tick(at);
                        save_frame(
                            &directory,
                            "settings-bottom-760-150.ppm",
                            scaled_width,
                            scaled_height,
                            draw(&surface, scaled_width, scaled_height),
                        );
                        view.window()
                            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
                    }
                }
                if page == navigation::ALLOWANCES {
                    view.invoke_open_allowance_protection(website.id.clone());
                    assert_eq!(view.get_mindful_step(), "before");
                    view.window().request_redraw();
                    at += 100;
                    tick(at);
                    save_frame(
                        &directory,
                        &format!("allowance-mindful-{width}.ppm"),
                        width,
                        height,
                        draw(&surface, width, height),
                    );
                    view.invoke_cancel_pending();
                    view.set_allowance_action_error(
                        "This allowance could overlap rules in the protected block list “Weekday focus”.".into(),
                    );
                    view.window().request_redraw();
                    at += 100;
                    tick(at);
                    save_frame(
                        &directory,
                        &format!("allowance-conflict-{width}.ppm"),
                        width,
                        height,
                        draw(&surface, width, height),
                    );
                    view.set_allowance_action_error("".into());
                    view.set_allowance_kind(4);
                    view.window().request_redraw();
                    at += 100;
                    tick(at);
                    save_frame(
                        &directory,
                        &format!("allowance-folder-{width}.ppm"),
                        width,
                        height,
                        draw(&surface, width, height),
                    );
                    view.set_allowance_kind(0);
                }
            }
        }
        assert!(
            application_callbacks > 0,
            "Applications must dispatch queued icon requests"
        );
        drain_callbacks();
    }

    #[test]
    fn mindful_unlock_requires_both_timers_authorization_and_confirmation() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let time = clock.clone();
        bind_with_clock(&view, Backend::local(state.clone()), move || time.get()).unwrap();
        let elapse = |seconds| clock.set(clock.get() + std::time::Duration::from_secs(seconds));
        let advance = |seconds| {
            elapse(seconds);
            view.invoke_mindful_action("tick".into(), 0);
        };
        let complete_break = |activity: &str| {
            assert_eq!(view.get_mindful_step(), "before");
            view.invoke_mindful_action("rate".into(), 10);
            let focus = |active| super::super::set_mindful_window_focus(&view, active);
            advance(19);
            focus(false);
            assert_eq!(view.get_mindful_seconds(), 20);
            advance(100);
            assert_eq!(view.get_mindful_step(), "reflect");
            focus(true);
            advance(19);
            super::super::interrupt_mindful_countdown();
            super::super::interrupt_mindful_countdown();
            advance(3600);
            assert_eq!(view.get_mindful_seconds(), 20);
            assert_eq!(view.get_mindful_step(), "reflect");
            advance(19);
            view.invoke_mindful_action(activity.into(), 0);
            assert_eq!(view.get_mindful_step(), "reflect");
            advance(1);
            view.invoke_mindful_action(activity.into(), 0);
            assert_eq!(view.get_mindful_seconds(), 180);
            if activity == "puzzle" {
                assert_eq!(view.get_mindful_board().row_count(), 64);
                view.invoke_mindful_action("place".into(), 0);
                assert!(view.get_mindful_board().iter().any(|occupied| occupied));
                view.invoke_mindful_action("place".into(), 0);
            }
            let board: Vec<_> = view.get_mindful_board().iter().collect();
            let pieces: Vec<_> = view.get_mindful_pieces().iter().collect();

            advance(75);
            assert_eq!(view.get_mindful_seconds(), 105);
            focus(false);
            assert_eq!(view.get_mindful_seconds(), 180);
            advance(180);
            assert_eq!(view.get_mindful_step(), activity);
            focus(true);
            assert_eq!(view.get_mindful_seconds(), 180);
            advance(179);
            assert_eq!(view.get_mindful_seconds(), 1);

            let update = slint::platform::update_timers_and_animations;
            view.window().set_minimized(true);
            update();
            advance(180);
            assert_eq!(view.get_mindful_seconds(), 180);
            assert_eq!(view.get_mindful_step(), activity);
            view.window().set_minimized(false);
            update();
            advance(179);
            assert_eq!(view.get_mindful_seconds(), 1);
            assert!(view.get_mindful_board().iter().eq(board));
            assert!(view.get_mindful_pieces().iter().eq(pieces));

            // Losing focus after the deadline but before the next tick still resets.
            elapse(1);
            focus(false);
            focus(true);
            assert_eq!(view.get_mindful_seconds(), 180);
            advance(179);
            view.invoke_mindful_action("rate".into(), 0);
            assert_eq!(view.get_mindful_step(), activity);
            advance(1);
            assert_eq!(view.get_mindful_step(), "after");
            view.invoke_unlock_protection("secret".into());
            view.invoke_confirm_unlock("".into(), true);
            assert_eq!(view.get_mindful_step(), "after");
            view.invoke_mindful_action("rate".into(), 0);
            assert_eq!(view.get_mindful_step(), "results");
            assert_eq!(
                (view.get_mindful_before(), view.get_mindful_after()),
                (10, 0)
            );
        };
        view.set_page(1);
        view.invoke_create_list("Focus".into());
        let id = view.get_block_lists().row_data(0).unwrap().id;
        view.invoke_open_protection(id.clone());
        assert_eq!(view.get_protection_dialog(), 1);

        view.invoke_save_protection(2, "".into(), "16".into(), "".into(), true, true, true);
        assert_eq!(view.get_protection_dialog(), 1);
        assert!(!view.get_protection_notice().is_empty());
        view.invoke_save_protection(
            1,
            "".into(),
            "16".into(),
            "secret".into(),
            false,
            true,
            true,
        );
        assert_eq!(view.get_protection_dialog(), 0);
        assert_eq!(
            view.get_block_lists().row_data(0).unwrap().lock_action,
            "Unlock"
        );
        let CommandResult::ProtectionStatus(locks) =
            execute(&state, Command::GetProtectionStatus).unwrap()
        else {
            panic!("expected protection status");
        };
        assert_eq!(locks.len(), 1);
        assert!(!locks[0].prevent_uninstall);
        assert!(locks[0].prevent_service_stop);
        assert!(locks[0].prevent_modification);
        assert_eq!(locks[0].remaining_seconds, None);

        view.invoke_open_protection(id.clone());
        view.invoke_unlock_protection("secret".into());
        assert_eq!(view.get_mindful_step(), "before");
        view.invoke_mindful_action("rate".into(), 10);
        advance(20);
        view.invoke_mindful_action("step-away".into(), 0);
        advance(90);
        view.invoke_close_protection();
        advance(180);
        assert_eq!(view.get_protection_dialog(), 0);
        view.invoke_open_protection(id.clone());
        complete_break("step-away");
        view.invoke_close_protection();
        assert!(view.get_block_lists().row_data(0).unwrap().protected);
        view.invoke_open_protection(id.clone());
        complete_break("puzzle");
        view.invoke_mindful_action("continue".into(), 0);
        view.invoke_unlock_protection("wrong".into());
        assert_eq!(view.get_protection_dialog(), 2);
        assert!(!view.get_protection_notice().is_empty());
        assert_eq!(view.get_mindful_step(), "verify");
        view.invoke_unlock_protection("secret".into());
        assert_eq!(view.get_mindful_step(), "duration");
        view.invoke_navigate_page(navigation::ALLOWANCES);
        assert_eq!(view.get_protection_dialog(), 0);
        view.invoke_navigate_page(navigation::BLOCK_LISTS);
        view.invoke_open_protection(id.clone());
        complete_break("step-away");
        view.invoke_mindful_action("continue".into(), 0);
        view.invoke_unlock_protection("secret".into());
        view.invoke_confirm_unlock("".into(), true);
        assert_eq!(view.get_mindful_step(), "duration");
        view.invoke_mindful_action("permanent".into(), 0);
        view.invoke_confirm_unlock("".into(), true);
        assert_eq!(
            view.get_block_lists().row_data(0).unwrap().lock_action,
            "Lock"
        );

        view.invoke_open_protection(id.clone());
        view.invoke_save_protection(0, "60".into(), "8".into(), "".into(), true, true, true);
        view.invoke_open_protection(id.clone());
        assert!(view.get_protection_challenge().is_empty());
        complete_break("puzzle");
        assert!(view.get_mindful_history().contains("-10.0"));
        view.invoke_mindful_action("continue".into(), 0);
        let challenge = view.get_protection_challenge();
        assert_eq!(challenge.len(), 8);
        view.invoke_type_protection_challenge(challenge.clone());
        assert!(view.get_protection_response().is_empty());
        for key in challenge.chars().take(2) {
            view.invoke_type_protection_challenge(key.to_string().into());
        }
        assert_eq!(view.get_protection_response(), &challenge[..2]);
        view.invoke_type_protection_challenge(slint::platform::Key::LeftArrow.into());
        assert_eq!(view.get_protection_response(), &challenge[..2]);
        view.invoke_type_protection_challenge("".into());
        assert_eq!(view.get_protection_response(), &challenge[..1]);
        view.invoke_type_protection_challenge("!".into());
        assert!(view.get_protection_response().is_empty());
        assert!(view.get_protection_notice().contains("Start typing"));
        view.invoke_unlock_protection(challenge.clone());
        assert_eq!(view.get_mindful_step(), "verify");
        for key in challenge.chars() {
            view.invoke_type_protection_challenge(key.to_string().into());
        }
        view.invoke_unlock_protection(view.get_protection_response());
        view.invoke_confirm_unlock("15".into(), false);
        assert_eq!(
            view.get_block_lists().row_data(0).unwrap().lock_action,
            "Relock now"
        );
        view.invoke_open_protection(id.clone());
        assert!(view.get_block_lists().row_data(0).unwrap().protected);
        view.invoke_open_protection(id.clone());
        complete_break("step-away");
        view.invoke_mindful_action("continue".into(), 0);
        for key in view.get_protection_challenge().chars() {
            view.invoke_type_protection_challenge(key.to_string().into());
        }
        view.invoke_unlock_protection(view.get_protection_response());
        view.invoke_mindful_action("permanent".into(), 0);
        view.invoke_confirm_unlock("".into(), true);
        assert_eq!(
            view.get_block_lists().row_data(0).unwrap().lock_action,
            "Lock"
        );

        view.invoke_open_protection(id.clone());
        view.invoke_save_protection(2, "60".into(), "16".into(), "".into(), true, true, true);
        assert_eq!(
            view.get_block_lists().row_data(0).unwrap().lock_action,
            "Locked until expiry"
        );
        assert!(!view.get_block_lists().row_data(0).unwrap().can_change_lock);
    }

    #[test]
    fn block_list_controls_follow_temporary_unlock_and_relock() {
        use chrono::{Duration, Utc};
        use focuser_common::types::{Lock, Protection};

        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.protection = Some(Protection::until_unlocked());
        list.lock = Some(Lock::RandomText { length: 8 });
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.set_page(1);
        view.invoke_refresh();
        let row = || view.get_block_lists().row_data(0).unwrap();
        let assert_locked = || {
            let row = row();
            assert!(row.restricted && row.protected && !row.temporary);
            assert!(!row.can_toggle && !row.can_delete);
            assert_eq!(row.lock_action, "Unlock");
        };
        assert_locked();

        let set_deadline = |deadline| {
            let mut engine = state.engine.lock().unwrap();
            let mut stored = engine.db().get_block_list(list.id).unwrap();
            stored.manual_edit_until = Some(deadline);
            engine.db().update_block_list(&stored).unwrap();
            engine.refresh().unwrap();
        };
        let assert_editable = || {
            let row = row();
            assert!(row.temporary && !row.restricted && !row.protected);
            assert!(row.enabled && !row.can_toggle && !row.can_delete);
            assert_eq!(row.lock_action, "Relock now");
        };

        set_deadline(Utc::now() + Duration::minutes(5));
        view.invoke_refresh_list_status();
        assert_editable();
        view.invoke_toggle_list(row().id);
        assert!(view.get_failed());
        assert!(row().enabled);
        view.set_rename_target(row().id);
        view.invoke_create_list("Renamed while unlocked".into());
        assert_eq!(row().title, "Renamed while unlocked");

        set_deadline(Utc::now() - Duration::seconds(1));
        view.invoke_refresh_list_status();
        assert_locked();

        set_deadline(Utc::now() + Duration::minutes(5));
        view.invoke_refresh_list_status();
        assert_editable();
        view.invoke_open_protection(row().id);
        assert_locked();
    }

    #[test]
    fn block_list_toggle_respects_the_modification_flag() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        let mut protection = focuser_common::types::Protection::for_duration(5);
        protection.prevent_modification = false;
        list.protection = Some(protection);
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state)).unwrap();
        view.set_page(1);
        view.invoke_refresh();

        let row = view.get_block_lists().row_data(0).unwrap();
        assert!(row.enabled && row.protected && row.can_toggle);
        view.invoke_toggle_list(row.id);
        assert!(!view.get_failed());
        assert!(!view.get_block_lists().row_data(0).unwrap().enabled);
    }

    #[test]
    fn daily_allowance_lock_uses_the_centered_mindful_modal() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let time = clock.clone();
        bind_with_clock(&view, Backend::local(state), move || time.get()).unwrap();
        view.invoke_navigate_page(navigation::ALLOWANCES);
        view.invoke_add_allowance(0, "example.com".into(), 30, true);
        let row = || view.get_allowance_rows().row_data(0).unwrap();

        view.invoke_open_allowance_protection(row().id);
        assert!(view.get_modal_active());
        assert_eq!(view.get_page(), navigation::ALLOWANCES);
        assert_eq!(view.get_protection_dialog(), 1);
        view.invoke_save_protection(0, "".into(), "16".into(), "".into(), false, false, false);
        assert!(!view.get_modal_active());
        assert!(row().protected && row().can_unlock);
        assert_eq!(row().protection_status, "Locked until unlocked");
        view.invoke_set_allowance_minutes(row().id, 60);
        assert_eq!(row().minutes, 30);
        view.invoke_set_allowance_minutes(row().id, 15);
        assert_eq!(row().minutes, 15);
        assert!(row().protected);

        view.invoke_open_allowance_protection(row().id);
        assert_eq!(view.get_protection_dialog(), 2);
        assert_eq!(view.get_mindful_step(), "before");
        view.invoke_cancel_pending();
        assert!(!view.get_modal_active());
        assert!(row().protected);

        view.invoke_open_allowance_protection(row().id);
        view.invoke_mindful_action("rate".into(), 5);
        clock.set(clock.get() + std::time::Duration::from_secs(15));
        super::super::set_mindful_window_focus(&view, false);
        assert_eq!(view.get_mindful_seconds(), 20);
        clock.set(clock.get() + std::time::Duration::from_secs(60));
        view.invoke_mindful_action("tick".into(), 0);
        assert_eq!(view.get_mindful_step(), "reflect");
        super::super::set_mindful_window_focus(&view, true);
        clock.set(clock.get() + std::time::Duration::from_secs(20));
        view.invoke_mindful_action("tick".into(), 0);
        view.invoke_mindful_action("step-away".into(), 0);
        clock.set(clock.get() + std::time::Duration::from_secs(180));
        view.invoke_mindful_action("tick".into(), 0);
        view.invoke_mindful_action("rate".into(), 2);
        view.invoke_mindful_action("continue".into(), 0);
        let challenge = view.get_protection_challenge();
        let first = challenge.chars().next().unwrap().to_string();
        view.invoke_type_protection_challenge(first.as_str().into());
        assert_eq!(view.get_protection_response(), first.as_str());
        view.invoke_type_protection_challenge("☃".into());
        assert!(view.get_protection_response().is_empty());
        assert!(row().protected);
        for character in challenge.chars() {
            view.invoke_type_protection_challenge(character.to_string().into());
        }
        view.invoke_unlock_protection(view.get_protection_response());
        assert_eq!(view.get_mindful_step(), "confirm");
        assert!(row().protected);
        view.invoke_confirm_unlock("".into(), true);
        assert!(!view.get_modal_active());
        assert!(view.get_showing_allowances());
        assert!(!row().protected);
    }

    #[test]
    fn allowances_use_engine_usage_and_keep_shared_edits_scoped() {
        use chrono::{Datelike, Local, NaiveTime};
        use focuser_common::types::{Schedule, TimeSlot, WebsiteRule};

        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut work = BlockList::new("Work");
        work.websites.push(WebsiteRule::domain("example.com"));
        let today = Local::now().weekday();
        work.schedule = Some(Schedule {
            id: work.id,
            name: "Work hours".into(),
            enabled: true,
            time_slots: [today, today.succ()]
                .into_iter()
                .map(|day| TimeSlot::new(day, NaiveTime::MIN, NaiveTime::MIN))
                .collect(),
        });
        db.create_block_list(&work).unwrap();
        let other = BlockList::new("Other");
        db.create_block_list(&other).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();

        view.invoke_navigate_page(navigation::ALLOWANCES);
        assert!(view.get_showing_allowances());
        let shared_row = |id: EntityId| {
            view.get_shared_allowance_rows()
                .iter()
                .find(|row| row.id == id.to_string().as_str())
                .unwrap()
        };
        let work_id = work.id.to_string();
        let other_id = other.id.to_string();
        assert_eq!(view.get_shared_allowance_rows().row_count(), 2);
        assert_eq!(shared_row(work.id).name, "Work");
        assert_eq!(shared_row(other.id).name, "Other");
        assert_eq!(view.get_allowance_rows().row_count(), 0);
        view.invoke_add_allowance(0, " example.com ".into(), 30, true);
        view.invoke_add_allowance(1, "steam.exe".into(), 15, false);

        let find_row = |target: &str| {
            view.get_allowance_rows()
                .iter()
                .find(|row| row.target == target)
                .unwrap()
        };
        let site = find_row("example.com");
        let app = find_row("steam.exe");
        assert!(site.focused);
        assert!(!app.focused);
        assert!(view.get_allowance_website_warning());

        let site_id = site.id.parse().unwrap();
        state
            .engine
            .lock()
            .unwrap()
            .db()
            .increment_allowance_usage(site_id, 1800)
            .unwrap();
        view.invoke_refresh_allowances();
        assert!(find_row("example.com").spent);
        assert_eq!(find_row("example.com").progress, 1.0);
        view.invoke_reset_allowance(site.id.clone());
        assert!(!view.get_confirmation().is_empty());
        assert!(find_row("example.com").spent);
        view.invoke_confirm_pending();
        assert_eq!(find_row("example.com").usage, "0s used · 30m left");
        view.invoke_set_allowance_minutes(app.id.clone(), 25);
        view.invoke_set_allowance_enabled(app.id.clone(), false);
        view.invoke_set_allowance_focused(app.id.clone(), true);
        let app = find_row("steam.exe");
        assert_eq!(app.minutes, 25);
        assert!(!app.enabled);
        assert!(app.focused);

        view.invoke_navigate_page(navigation::BLOCK_LISTS);
        assert!(!view.get_showing_allowances());
        view.invoke_navigate_page(navigation::ALLOWANCES);
        assert!(view.get_showing_allowances());
        view.invoke_show_websites();
        assert_eq!(view.get_page(), 0);
        assert!(!view.get_showing_allowances());
        view.invoke_navigate_page(navigation::ALLOWANCES);
        view.invoke_set_shared_allowance(work_id.as_str().into(), 30);
        assert_eq!(shared_row(work.id).status, "30m left");
        assert!(find_row("example.com").shared_pause);
        assert!(!shared_row(other.id).has_hours);
        assert_eq!(shared_row(other.id).minutes, 0);
        view.invoke_set_shared_allowance(other_id.into(), 30);
        assert!(view.get_allowance_action_error().is_empty());
        assert_eq!(shared_row(other.id).minutes, 30);
        assert_eq!(shared_row(other.id).status, "30m left");
        assert_eq!(shared_row(work.id).minutes, 30);
        view.invoke_set_shared_allowance(work_id.as_str().into(), 0);
        assert!(!find_row("example.com").shared_pause);
        view.invoke_set_shared_allowance(work_id.as_str().into(), 15);

        execute(
            &state,
            Command::ConfigureScheduledProtection {
                list_id: work.id,
                enabled: true,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_refresh_list_status();
        let locked_row = view
            .get_block_lists()
            .iter()
            .find(|row| row.id == work_id.as_str())
            .unwrap();
        assert!(locked_row.protected);
        assert!(!locked_row.can_change_lock);
        assert!(!locked_row.can_toggle);
        // The command guard also applies to actions sent directly.
        view.invoke_reset_allowance(site.id);
        view.invoke_confirm_pending();
        assert!(view.get_failed());
        assert!(shared_row(work.id).locked);
        assert!(!shared_row(other.id).locked);
        view.invoke_set_shared_allowance(work_id.as_str().into(), 20);
        assert_eq!(shared_row(work.id).minutes, 15);
        view.invoke_set_shared_allowance(work_id.into(), 10);
        assert_eq!(shared_row(work.id).minutes, 10);
        view.invoke_add_allowance(0, "sub.example.com".into(), 30, true);
        assert!(view.get_allowance_action_error().contains("Work"));
        assert_eq!(view.get_allowance_rows().row_count(), 2);
        view.invoke_add_allowance(0, "unrelated.example".into(), 30, true);
        assert_eq!(view.get_allowance_rows().row_count(), 3);
        view.invoke_delete_allowance(app.id);
        assert_eq!(view.get_allowance_rows().row_count(), 2);
    }

    #[test]
    fn schedule_actions_keep_list_scope_and_exact_saved_boundaries() {
        use super::super::slint_visual_tests::setup;
        use chrono::{NaiveTime, Weekday};
        use slint::{
            LogicalPosition, PhysicalSize,
            platform::{PointerEventButton, WindowEvent},
        };

        let (surface, tick) = setup();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.show().unwrap();
        surface.set_size(PhysicalSize::new(1440, 960));

        view.invoke_create_list("First".into());
        let first = view
            .get_block_lists()
            .row_data(view.get_selected() as usize)
            .unwrap();
        view.invoke_create_list("Second".into());
        let second = view
            .get_block_lists()
            .iter()
            .find(|row| row.title == "Second")
            .unwrap();
        let second_id = second.id.parse().unwrap();

        view.invoke_open_schedule("".into());
        assert_eq!(view.get_page(), 2);
        assert!(view.get_schedule_always());
        view.invoke_open_schedule(first.id.clone());
        assert!(!view.get_schedule_always());
        view.invoke_schedule_preset(0);
        assert_eq!(view.get_schedule_total(), "40h");
        view.invoke_open_schedule(second.id.clone());
        assert!(!view.get_schedule_always());
        assert!(view.get_schedule_empty());
        view.invoke_schedule_hour(9);
        view.invoke_schedule_day(6);
        assert_eq!(view.get_schedule_total(), "30h");
        view.invoke_schedule_save();
        assert!(!view.get_schedule_dirty());

        let start = NaiveTime::from_hms_opt(22, 15, 12).unwrap();
        let end = NaiveTime::from_hms_milli_opt(1, 45, 10, 150).unwrap();
        view.invoke_schedule_open_exact();
        view.invoke_schedule_save_exact("invalid".into());
        assert_eq!(view.get_schedule_dialog(), 3);
        assert!(view.get_schedule_notice().contains("Line 1"));
        view.invoke_schedule_save_exact(format!("Sun {start} {end}").into());
        assert_eq!(view.get_schedule_dialog(), 0);
        assert_eq!(
            view.get_schedule_cells()
                .row_data(0)
                .unwrap()
                .parts
                .row_count(),
            1
        );
        assert!(
            view.get_schedule_cells()
                .row_data(1)
                .unwrap()
                .parts
                .row_data(0)
                .unwrap()
                .coverage
                < 1.0
        );
        view.invoke_schedule_start_paint(9);
        view.invoke_schedule_paint_to(12);
        view.invoke_schedule_end_paint();
        view.invoke_schedule_paint_to(14);
        assert!(view.get_schedule_cells().row_data(10).unwrap().on);
        assert!(!view.get_schedule_cells().row_data(14).unwrap().on);
        view.invoke_schedule_save();

        let lists = execute(&state, Command::ListBlockLists).unwrap();
        let lists = lists.as_block_lists().unwrap();
        assert!(
            lists
                .iter()
                .find(|list| list.id.to_string() == first.id.as_str())
                .unwrap()
                .schedule
                .is_none()
        );
        let slots = &lists
            .iter()
            .find(|list| list.id == second_id)
            .unwrap()
            .schedule
            .as_ref()
            .unwrap()
            .time_slots;
        assert!(
            slots
                .iter()
                .any(|slot| slot.day == Weekday::Sun && slot.start == start && slot.end == end)
        );

        execute(
            &state,
            Command::ConfigureSharedAllowance {
                list_id: second_id,
                minutes: Some(30),
            },
        )
        .unwrap();
        view.invoke_refresh();
        view.invoke_schedule_open_exact();
        let exact_hours = view.get_schedule_exact_text();
        view.invoke_schedule_close_dialog();

        view.invoke_schedule_mode(true);
        view.invoke_schedule_save();
        assert_eq!(view.get_schedule_dialog(), 0);
        assert!(view.get_schedule_always());
        assert!(!view.get_schedule_dirty());
        assert_eq!(
            view.get_block_lists()
                .row_data(view.get_selected() as usize)
                .unwrap()
                .id,
            second.id
        );
        {
            let engine = state.engine.lock().unwrap();
            let list = engine.db().get_block_list(second_id).unwrap();
            assert!(list.schedule.is_none());
            assert_eq!(list.shared_allowance.unwrap().minutes, 30);
        }

        // Restore the saved hours for the rendered cell and protection checks.
        view.invoke_schedule_open_exact();
        view.invoke_schedule_save_exact(exact_hours);
        assert_eq!(view.get_schedule_dialog(), 0);
        assert!(!view.get_schedule_always());
        let lists = execute(&state, Command::ListBlockLists).unwrap();
        let restored = lists
            .as_block_lists()
            .unwrap()
            .iter()
            .find(|list| list.id == second_id)
            .unwrap();
        assert_eq!(&restored.schedule.as_ref().unwrap().time_slots, slots);

        // Start the page entry at the current tick before advancing to its end.
        tick(0);
        tick(0);
        assert_eq!(view.get_page_entry_opacity(), 0.0);
        tick(250);
        assert_eq!(view.get_page_entry_opacity(), 1.0);

        // Isolate each cell's painted span in the rendered frame. This accounts for
        // the sidebar, both scroll views, and the physical-to-logical scale.
        let size = surface.size();
        let width = size.width as usize;
        let render = || {
            let mut pixels = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
            surface.request_redraw();
            assert!(surface.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, width);
            }));
            pixels
        };
        let full = render();
        let cells = view.get_schedule_cells();
        let probe = Rc::new(VecModel::from(cells.iter().collect::<Vec<_>>()));
        view.set_schedule_cells(ModelRc::new(probe.clone()));
        let point = |index| {
            let cell = cells.row_data(index).unwrap();
            assert!(cell.on);
            let mut hidden = cell.clone();
            hidden.parts = ModelRc::default();
            probe.set_row_data(index, hidden);
            let without_span = render();
            probe.set_row_data(index, cell);

            let (mut left, mut top, mut right, mut bottom) = (width, size.height as usize, 0, 0);
            for (offset, (before, after)) in full.iter().zip(&without_span).enumerate() {
                if before != after {
                    let (x, y) = (offset % width, offset / width);
                    left = left.min(x);
                    top = top.min(y);
                    right = right.max(x);
                    bottom = bottom.max(y);
                }
            }
            assert!(
                left < right && top < bottom,
                "schedule cell {index} is visible"
            );
            let (x, y) = ((left + right) / 2, (top + bottom) / 2);
            assert_ne!(full[y * width + x], without_span[y * width + x]);
            LogicalPosition::new(
                (x as f32 + 0.5) / view.window().scale_factor(),
                (y as f32 + 0.5) / view.window().scale_factor(),
            )
        };
        let first_cell = point(0);
        let second_cell = point(1);
        let untouched_cell = point(9);
        view.set_schedule_cells(cells);

        // Exercise pointer dispatch through the nested scroll views and release the grid grab outside.
        view.window().dispatch_event(WindowEvent::PointerPressed {
            position: first_cell,
            button: PointerEventButton::Left,
        });
        view.window().dispatch_event(WindowEvent::PointerMoved {
            position: second_cell,
        });
        view.window().dispatch_event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(0.0, first_cell.y),
            button: PointerEventButton::Left,
        });
        view.window().dispatch_event(WindowEvent::PointerMoved {
            position: untouched_cell,
        });
        assert!(!view.get_schedule_cells().row_data(0).unwrap().on);
        assert!(!view.get_schedule_cells().row_data(1).unwrap().on);
        assert!(view.get_schedule_cells().row_data(9).unwrap().on);
        execute(
            &state,
            Command::EnableProtection {
                list_id: second_id,
                duration_minutes: Some(5),
                prevent_uninstall: true,
                prevent_service_stop: true,
                prevent_modification: true,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_schedule_save();
        assert!(view.get_failed());
        assert!(view.get_schedule_dirty());
        assert!(view.get_schedule_locked());
    }

    #[test]
    fn individual_row_changes_avoid_resetting_the_model() {
        use std::cell::Cell;

        let mut rows: Vec<_> = (0..120).map(|id| (id, false)).collect();
        let model = Rc::new(VecModel::from(rows.clone()));
        let visits = Rc::new(Cell::new(0));
        let count = visits.clone();
        let observer = slint::FilterModel::new(model.clone(), move |_| {
            count.set(count.get() + 1);
            true
        });
        assert_eq!(observer.row_count(), 120);
        assert_eq!(visits.replace(0), 120);
        model.set_vec(rows.clone());
        assert_eq!(visits.replace(0), 120);

        let same_id = |old: &(i32, bool), new: &(i32, bool)| old.0 == new.0;
        sync_rows(&model, rows.clone(), same_id);
        assert_eq!(visits.get(), 0);

        rows[60].1 = true;
        sync_rows(&model, rows.clone(), same_id);
        assert_eq!(visits.replace(0), 1);
        assert_eq!(observer.row_data(60), Some((60, true)));

        rows.insert(60, (120, false));
        sync_rows(&model, rows.clone(), same_id);
        assert_eq!(visits.replace(0), 1);
        assert_eq!(observer.row_data(61), Some((60, true)));

        rows.remove(61);
        sync_rows(&model, rows.clone(), same_id);
        assert_eq!(visits.get(), 0);
        assert!(observer.iter().eq(rows));
    }

    #[test]
    fn first_search_edit_is_recorded_even_when_filter_is_unchanged() {
        use crate::platform::slint_startup::capture_test_markers;
        use focuser_common::types::WebsiteRule;

        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Reading");
        list.websites.push(WebsiteRule::domain("first.test"));
        list.websites.push(WebsiteRule::domain("last.test"));
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        let markers = capture_test_markers(|timing| {
            bind_startup(&view, Backend::local(state), timing, None).unwrap();
            let rules = view.get_rules();
            view.invoke_filter(" ".into());
            assert_eq!(rules.row_count(), 2);
            view.invoke_filter("LAST".into());
            assert_eq!(rules.row_count(), 1);
            assert_eq!(rules.row_data(0).unwrap().title, "last.test");
        });
        assert_eq!(
            markers
                .into_iter()
                .filter(|phase| phase.starts_with("first_filter"))
                .collect::<Vec<_>>(),
            ["first_filter_edit_started", "first_filter_edit_handled"],
        );
    }

    #[test]
    fn website_models_reuse_rows_and_apply_external_edits() {
        use focuser_common::types::WebsiteRule;

        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Reading");
        list.websites.push(WebsiteRule::domain("first.test"));
        list.websites.push(WebsiteRule::domain("last.test"));
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.show().unwrap();
        let rules = view.get_rules();
        let names = view.get_lists();
        let lists = view.get_block_lists();
        let kinds = view.get_filter_kinds();
        view.set_draft("unfinished.test".into());

        view.invoke_window_activated();
        assert!(rules == view.get_rules());
        assert!(names == view.get_lists());
        assert!(lists == view.get_block_lists());
        assert!(kinds == view.get_filter_kinds());
        assert_eq!(view.get_draft(), "unfinished.test");

        view.invoke_filter("last".into());
        assert_eq!(rules.row_count(), 1);
        assert_eq!(rules.row_data(0).unwrap().title, "last.test");
        {
            let engine = &mut *state.engine.lock().unwrap();
            list.name = "Reading later".into();
            list.websites[1].match_type = WebsiteMatchType::Domain("changed.test".into());
            engine.db().update_block_list(&list).unwrap();
            engine.refresh().unwrap();
        }
        view.invoke_window_activated();
        assert_eq!(rules.row_count(), 0);
        assert_eq!(names.row_data(0).unwrap(), "Reading later");
        assert_eq!(view.get_selected(), 0);
        view.invoke_filter("".into());
        assert_eq!(rules.row_data(1).unwrap().title, "changed.test");
        view.invoke_add_rule(0, "added.test".into());
        assert_eq!(rules.row_count(), 3);
        let first = rules.row_data(0).unwrap();
        view.invoke_remove_rule(first.id, first.title);
        assert_eq!(rules.row_count(), 2);
        assert_eq!(rules.row_data(0).unwrap().title, "changed.test");
        assert_eq!(rules.row_data(1).unwrap().title, "added.test");
        assert!(rules == view.get_rules());
    }

    #[test]
    fn websites_updates_after_first_and_last_list_and_window_activation() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.show().unwrap();
        assert_eq!(view.get_selected(), -1);
        assert_eq!(view.get_lists().row_count(), 0);

        view.invoke_create_block_list();
        assert!(view.get_name_open());
        view.invoke_create_list("Reading".into());
        assert_eq!(view.get_page(), 0);
        assert!(!view.get_name_open());
        assert_eq!(view.get_selected(), 0);
        assert_eq!(view.get_lists().row_count(), 1);
        let reading = view.get_block_lists().row_data(0).unwrap().id;
        view.invoke_add_rule(0, "example.com".into());
        assert_eq!(view.get_blocked_count(), 1);

        let CommandResult::BlockList(other) = execute(
            &state,
            Command::CreateBlockList {
                name: "Second".into(),
            },
        )
        .unwrap() else {
            panic!("expected a block list")
        };
        view.invoke_window_activated();
        assert_eq!(view.get_lists().row_count(), 2);
        assert_eq!(view.get_blocked_count(), 1);
        assert_eq!(
            view.get_lists()
                .row_data(view.get_selected() as usize)
                .unwrap(),
            "Reading"
        );

        let second_index = view
            .get_lists()
            .iter()
            .position(|name| name == "Second")
            .unwrap();
        view.invoke_select_list(second_index as i32);
        assert_eq!(view.get_blocked_count(), 0);
        view.invoke_add_rule(0, "second.test".into());
        assert_eq!(view.get_rules().row_data(0).unwrap().title, "second.test");

        let reading_index = view
            .get_lists()
            .iter()
            .position(|name| name == "Reading")
            .unwrap();
        view.invoke_select_list(reading_index as i32);
        assert_eq!(view.get_rules().row_data(0).unwrap().title, "example.com");

        view.invoke_delete_list(reading);
        assert_eq!(view.get_lists().row_count(), 1);
        assert_eq!(view.get_rules().row_data(0).unwrap().title, "second.test");
        view.invoke_delete_list(other.id.to_string().into());
        assert_eq!(view.get_selected(), -1);
        assert_eq!(view.get_lists().row_count(), 0);
        assert_eq!(view.get_rules().row_count(), 0);

        view.invoke_create_block_list();
        view.invoke_create_list("New list".into());
        assert_eq!(view.get_selected(), 0);
        assert_eq!(view.get_lists().row_count(), 1);
    }

    #[test]
    fn inline_rename_preserves_the_page_and_delete_needs_no_confirmation() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        use slint::platform::update_timers_and_animations;

        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state)).unwrap();
        view.show().unwrap();
        view.set_page(1);
        view.invoke_create_list("Focus".into());
        let id = view.get_block_lists().row_data(0).unwrap().id;
        view.set_draft("unfinished.test".into());
        let selection = view.get_selected();

        view.set_list_name("Reading".into());
        view.set_rename_target(id.clone());
        update_timers_and_animations();
        assert!(!view.get_modal_active());
        view.invoke_cancel_pending();
        assert!(view.get_rename_target().is_empty());
        assert_eq!(view.get_block_lists().row_data(0).unwrap().title, "Focus");

        view.set_list_name("Reading".into());
        view.set_rename_target(id.clone());
        view.invoke_create_list(view.get_list_name());
        assert_eq!(view.get_block_lists().row_data(0).unwrap().title, "Reading");
        assert_eq!(view.get_selected(), selection);

        view.invoke_delete_list(id.clone());
        update_timers_and_animations();
        assert_eq!(view.get_block_lists().row_count(), 0);
        assert!(view.get_confirmation().is_empty());
        assert_eq!(view.get_page(), 1);
        assert_eq!(view.get_draft(), "unfinished.test");
    }

    #[test]
    fn inline_rename_keeps_validation_and_native_lock_policy() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.invoke_create_list("First".into());
        view.invoke_create_list("Second".into());
        let first = view
            .get_block_lists()
            .iter()
            .find(|row| row.title == "First")
            .unwrap();
        let second = view
            .get_block_lists()
            .iter()
            .find(|row| row.title == "Second")
            .unwrap();
        view.set_page(1);
        view.set_rename_target(first.id.clone());
        view.invoke_create_list("  ".into());
        assert!(!view.get_name_notice().is_empty());
        assert_eq!(view.get_rename_target(), first.id);
        view.invoke_cancel_pending();
        assert!(view.get_rename_target().is_empty());
        assert_eq!(
            view.get_block_lists()
                .iter()
                .find(|row| row.id == first.id)
                .unwrap()
                .title,
            "First"
        );

        // Duplicate names are permitted by the command core; inline editing
        // uses that same policy rather than adding a UI-only restriction.
        view.set_rename_target(first.id.clone());
        view.invoke_create_list("Second".into());
        assert_eq!(
            view.get_block_lists()
                .iter()
                .filter(|row| row.title == "Second")
                .count(),
            2
        );

        execute(
            &state,
            Command::EnableProtection {
                list_id: second.id.parse().unwrap(),
                duration_minutes: Some(10),
                prevent_uninstall: false,
                prevent_service_stop: false,
                prevent_modification: true,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_refresh();
        view.set_rename_target(second.id.clone());
        view.invoke_create_list("Blocked".into());
        assert!(!view.get_name_notice().is_empty());
        assert_eq!(
            view.get_block_lists()
                .iter()
                .find(|row| row.id == second.id)
                .unwrap()
                .title,
            "Second"
        );
    }

    #[test]
    fn modern_override_settings_target_the_requested_list_and_reuse_its_native_lock() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();

        view.invoke_create_list("Focus".into());
        let focus = view
            .get_block_lists()
            .row_data(view.get_selected() as usize)
            .unwrap();
        view.invoke_create_list("Evening".into());
        view.set_page(1);
        let original_selection = view.get_selected();
        view.set_draft("unsaved.test".into());
        view.invoke_open_override_settings(focus.id.clone());
        assert!(view.get_override_open());
        assert_eq!(view.get_selected(), original_selection);
        view.invoke_save_override_settings(true, "Why?".into(), "Reading".into());
        assert!(!view.get_override_open());
        let list_id = focus.id.parse().unwrap();
        execute(
            &state,
            Command::ProtectIntentionalOverride {
                list_id,
                duration_minutes: None,
                lock: Some(focuser_app::command::LockSetup::RandomText { length: 8 }),
            },
        )
        .unwrap();
        view.invoke_refresh();
        view.invoke_open_override_settings(focus.id.clone());
        assert!(view.get_override_locked());
        view.invoke_save_override_settings(false, "Changed?".into(), "".into());
        assert!(!view.get_override_notice().is_empty());
        assert_eq!(view.get_override_question(), "Why?");
        view.invoke_start_override_unlock();
        assert!(view.get_override_unlocking());
        let challenge = view.get_override_challenge();
        assert_eq!(challenge.len(), 8);
        view.invoke_type_override_challenge(challenge.clone());
        assert!(view.get_override_response().is_empty());
        let wrong = if challenge.starts_with('A') { "B" } else { "A" };
        view.invoke_type_override_challenge(wrong.into());
        assert_eq!(view.get_override_response(), wrong);
        assert!(view.get_override_notice().contains("Mismatch"));
        super::super::set_mindful_window_focus(&view, false);
        super::super::set_mindful_window_focus(&view, true);
        assert_eq!(view.get_override_response(), wrong);
        view.invoke_type_override_challenge("".into());
        for key in challenge.chars() {
            view.invoke_type_override_challenge(key.to_string().into());
        }
        view.invoke_unlock_override_settings(view.get_override_response());
        assert!(!view.get_override_locked());
        view.invoke_save_override_settings(false, "Changed?".into(), "".into());
        assert_eq!(view.get_draft(), "unsaved.test");
        assert_eq!(view.get_selected(), original_selection);
        view.invoke_toggle_override(focus.id.clone());
        view.invoke_toggle_override(focus.id.clone());

        let result = execute(&state, Command::ListBlockLists).unwrap();
        let lists = result.as_block_lists().unwrap();
        let config = lists
            .iter()
            .find(|list| list.id.to_string() == focus.id.as_str())
            .unwrap()
            .intentional_override
            .as_ref()
            .unwrap();
        assert!(!config.enabled);
        assert_eq!(config.question, "Changed?");
        assert!(config.accepts("Reading"));
        assert!(
            lists
                .iter()
                .find(|list| list.name == "Evening")
                .unwrap()
                .intentional_override
                .is_none()
        );
    }

    #[test]
    fn toggling_bottom_lists_keeps_display_order_and_selection() {
        use chrono::{Datelike, Local, NaiveTime};
        use focuser_common::types::{Schedule, TimeSlot};

        use super::super::slint_visual_tests::{draw, save_frame, setup};
        let (surface, tick) = setup();
        let db = Database::open_in_memory().unwrap();
        let mut disabled = BlockList::new("Disabled");
        disabled.enabled = false;
        let mut inactive = BlockList::new("Inactive");
        let tomorrow = Local::now().weekday().succ();
        inactive.schedule = Some(Schedule {
            id: inactive.id,
            name: "Tomorrow".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                tomorrow,
                NaiveTime::MIN,
                NaiveTime::from_hms_opt(0, 1, 0).unwrap(),
            )],
        });
        let active = BlockList::new("Active");
        let active2 = BlockList::new("Active 2");
        for list in [&disabled, &inactive, &active, &active2] {
            db.create_block_list(list).unwrap();
        }
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();
        view.set_page(1);
        view.invoke_refresh();
        let titles = || {
            view.get_block_lists()
                .iter()
                .map(|row| row.title.to_string())
                .collect::<Vec<_>>()
        };
        let capture = |label, ms, width, height| {
            if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
                surface.set_size(slint::PhysicalSize::new(width as u32, height as u32));
                tick(ms);
                view.window().request_redraw();
                save_frame(
                    std::path::Path::new(&directory),
                    label,
                    width,
                    height,
                    draw(&surface, width, height),
                );
            }
        };
        if std::env::var_os("FOCUSER_DASHBOARD_PREVIEW").is_some() {
            view.show().unwrap();
        }
        tick(0);
        capture("block-lists-counts-normal.ppm", 300, 1220, 800);
        capture("block-lists-counts-maximized.ppm", 301, 1920, 1080);
        let model = view.get_block_lists();
        let expected = ["Disabled", "Inactive", "Active", "Active 2"];
        assert_eq!(titles(), expected);
        view.invoke_select_list(3);
        let bottom = active2.id.to_string();
        let neighbor = active.id.to_string();
        for (id, index, enabled) in [
            (&bottom, 3, false),
            (&neighbor, 2, false),
            (&bottom, 3, true),
        ] {
            view.invoke_toggle_list(id.as_str().into());
            assert!(model == view.get_block_lists());
            assert_eq!(titles(), expected);
            if index == 3 && !enabled {
                capture("block-lists-order-after.ppm", 500, 1220, 800);
            }
            let row = view.get_block_lists().row_data(index).unwrap();
            assert_eq!(row.id.as_str(), id.as_str());
            assert_eq!(row.enabled, enabled);
        }
        assert_eq!(view.get_selected(), 3);
        let engine = state.engine.lock().unwrap();
        let stored: Vec<_> = engine
            .block_lists()
            .iter()
            .map(|list| list.name.as_str())
            .collect();
        assert_eq!(stored, ["Disabled", "Inactive", "Active", "Active 2"]);
    }

    #[test]
    fn rapid_navigation_resolves_immediately_and_motion_stops_when_hidden() {
        use super::super::Theme;
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let view = WebsitesWindow::new().unwrap();
        let theme = view.global::<Theme>();
        theme.set_visuals_visible(true);
        view.set_page(navigation::DASHBOARD);
        assert_eq!(view.get_navigation_pill_position(), 0.0);
        view.invoke_navigate_page(navigation::APPLICATIONS);
        view.invoke_navigate_page(navigation::SETTINGS);
        assert_eq!(view.get_page(), navigation::SETTINGS);
        // Turning off visual motion snaps an in-progress slide to the target.
        theme.set_reduced_motion(true);
        assert_eq!(view.get_navigation_pill_position(), 3.0);
        view.invoke_navigate_page(navigation::BLOCK_LISTS);
        assert_eq!(view.get_navigation_pill_position(), 0.0);
        theme.set_reduced_motion(false);
        theme.set_visuals_visible(false);
        view.invoke_navigate_page(navigation::ALLOWANCES);
        assert_eq!(view.get_navigation_pill_position(), 1.0);
    }

    #[test]
    fn list_card_routes_to_the_exact_disabled_list_and_only_loads_the_visible_rules() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let enabled = BlockList::new("Enabled");
        let mut disabled = BlockList::new("Disabled");
        disabled.enabled = false;
        disabled
            .applications
            .push(focuser_common::types::AppRule::executable("test.exe"));
        db.create_block_list(&enabled).unwrap();
        db.create_block_list(&disabled).unwrap();
        let backend = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        focuser_app::execute(
            &backend,
            Command::AllowanceCreate {
                target: focuser_common::allowance::AllowanceMatch::Domain("example.test".into()),
                daily_limit_secs: 60,
                strict_mode: false,
            },
        )
        .unwrap();
        let view = WebsitesWindow::new().unwrap();
        view.set_page(navigation::BLOCK_LISTS);
        bind(&view, Backend::local(backend)).unwrap();
        assert_eq!(view.get_rules().row_count(), 0);
        assert_eq!(view.get_application_rows().row_count(), 0);
        assert_eq!(view.get_allowance_rows().row_count(), 0);
        view.invoke_open_list_rules("missing".into(), navigation::APPLICATIONS, 0);
        assert_eq!(view.get_page(), navigation::BLOCK_LISTS);
        view.invoke_open_list_rules(disabled.id.to_string().into(), navigation::APPLICATIONS, 0);
        assert_eq!(view.get_page(), navigation::APPLICATIONS);
        assert_eq!(view.get_remembered_rules_page(), navigation::APPLICATIONS);
        assert_eq!(
            view.get_application_rows().row_data(0).unwrap().target,
            "test.exe"
        );
        assert_eq!(view.get_allowance_rows().row_count(), 0);
        view.set_app_value("TEST.EXE".into());
        view.invoke_app_add();
        assert!(view.get_app_failed());
        assert_eq!(view.get_application_rows().row_count(), 1);
        view.invoke_navigate_page(navigation::BLOCK_LISTS);
        view.set_draft("stale draft".into());
        view.invoke_open_list_rules(disabled.id.to_string().into(), navigation::WEBSITES, 1);
        assert_eq!(view.get_page(), navigation::WEBSITES);
        assert_eq!(view.get_tab(), 1);
        assert!(view.get_draft().is_empty());
        assert_eq!(view.get_allowance_rows().row_count(), 0);
        view.invoke_navigate_page(navigation::ALLOWANCES);
        assert_eq!(
            view.get_allowance_rows().row_data(0).unwrap().target,
            "example.test"
        );
        assert_eq!(view.get_remembered_rules_page(), navigation::ALLOWANCES);
        assert_eq!(
            view.get_lists()
                .row_data(view.get_selected() as usize)
                .unwrap(),
            "Disabled"
        );
    }

    #[test]
    fn list_selection_survives_navigation_changes_and_reopening() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last-list");
        std::fs::write(&path, "invalid").unwrap();
        let db = Database::open_in_memory().unwrap();
        let enabled = BlockList::new("Enabled");
        let mut disabled = BlockList::new("Disabled");
        disabled.created_at = enabled.created_at - chrono::Duration::seconds(1);
        disabled.enabled = false;
        disabled
            .applications
            .push(focuser_common::types::AppRule::executable("disabled.exe"));
        db.create_block_list(&enabled).unwrap();
        db.create_block_list(&disabled).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let open = |page| {
            let view = WebsitesWindow::new().unwrap();
            view.set_page(page);
            bind_startup(
                &view,
                Backend::local(state.clone()),
                Timing::default(),
                Some(path.clone()),
            )
            .unwrap();
            view
        };
        let title = |view: &WebsitesWindow| {
            view.get_lists()
                .row_data(view.get_selected() as usize)
                .unwrap()
        };
        let index = |view: &WebsitesWindow, name| {
            view.get_lists()
                .iter()
                .position(|title| title == name)
                .unwrap() as i32
        };
        let view = open(5);
        assert_eq!(title(&view), "Enabled");
        view.invoke_select_list(index(&view, "Disabled"));
        assert_eq!(
            view.get_application_rows().row_data(0).unwrap().target,
            "disabled.exe"
        );
        view.set_app_value("notepad.exe".into());
        view.invoke_app_add();
        assert_eq!(view.get_app_notice(), "Rule added.");
        assert_eq!(view.get_application_rows().row_count(), 2);
        assert_eq!(navigation::saved_list(&path), Some(disabled.id));
        view.invoke_open_schedule("".into());
        assert_eq!(title(&view), "Disabled");
        view.invoke_show_websites();
        view.invoke_add_rule(0, "disabled.test".into());
        assert_eq!(view.get_rules().row_data(0).unwrap().title, "disabled.test");
        view.invoke_create_list("New".into());
        assert_eq!(title(&view), "Disabled");
        view.invoke_toggle_list(enabled.id.to_string().into());
        assert_eq!(title(&view), "Disabled");
        view.set_rename_target(disabled.id.to_string().into());
        view.invoke_create_list("Renamed".into());
        assert_eq!(title(&view), "Renamed");
        drop(view);

        let view = open(5);
        assert_eq!(title(&view), "Renamed");
        assert_eq!(view.get_application_rows().row_count(), 2);
        let row = view.get_application_rows().row_data(1).unwrap();
        view.invoke_app_remove(row.id);
        assert_eq!(view.get_application_rows().row_count(), 1);
        view.invoke_delete_list(disabled.id.to_string().into());
        assert_eq!(title(&view), "New");
        assert_eq!(view.get_application_rows().row_count(), 0);
        view.invoke_open_schedule(enabled.id.to_string().into());
        assert_eq!(title(&view), "Enabled");
        assert_eq!(navigation::saved_list(&path), Some(enabled.id));
        let new_list = view
            .get_block_lists()
            .iter()
            .find(|row| row.title == "New")
            .unwrap();
        view.invoke_toggle_list(new_list.id.clone());
        assert_eq!(title(&view), "Enabled");
        view.invoke_delete_list(enabled.id.to_string().into());
        view.invoke_select_list(-1);
        assert_eq!(title(&view), "New");
        assert_eq!(title(&open(3)), "New");
    }

    #[test]
    fn page_callbacks_preserve_selection_confirmations_and_engine_restrictions() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        bind(&view, Backend::local(state.clone())).unwrap();

        view.invoke_create_list("First".into());
        view.invoke_create_list("Second".into());
        assert_eq!(view.get_block_lists().row_count(), 2);
        assert_eq!(
            view.get_lists()
                .row_data(view.get_selected() as usize)
                .unwrap(),
            "First"
        );
        let second_index = view
            .get_lists()
            .iter()
            .position(|name| name == "Second")
            .unwrap();
        view.invoke_select_list(second_index as i32);
        let selected = view.get_selected() as usize;
        let second = view.get_block_lists().row_data(selected).unwrap();
        assert_eq!(second.title, "Second");
        let alternate = if selected == 0 { 1 } else { 0 };
        view.invoke_select_list(alternate);
        assert_eq!(view.get_selected(), alternate);
        view.invoke_select_list(selected as i32);
        view.invoke_show_websites();
        assert_eq!(view.get_page(), 0);
        assert_eq!(view.get_selected() as usize, selected);

        for (kind, value) in ["Example.com", "keyword", "*.test.net", "example.com/path"]
            .into_iter()
            .enumerate()
        {
            view.invoke_add_rule(kind as i32, value.into());
        }
        assert_eq!(view.get_blocked_count(), 4);
        view.invoke_filter("EXAMPLE".into());
        assert_eq!(view.get_rules().row_count(), 2);
        view.invoke_filter_kind(4);
        assert_eq!(view.get_rules().row_count(), 1);
        view.invoke_filter("".into());
        view.invoke_filter_kind(0);

        view.invoke_add_rule(4, "".into());
        assert!(!view.get_confirmation().is_empty());
        assert_eq!(view.get_blocked_count(), 4);
        view.invoke_cancel_pending();
        view.invoke_confirm_pending();
        assert_eq!(view.get_blocked_count(), 4);
        view.invoke_add_rule(4, "".into());
        view.invoke_confirm_pending();
        assert_eq!(view.get_blocked_count(), 5);

        let rule = view.get_rules().row_data(0).unwrap();
        view.invoke_remove_rule(rule.id, rule.title);
        assert!(view.get_confirmation().is_empty());
        assert_eq!(view.get_blocked_count(), 4);

        view.invoke_change_tab(1);
        for (kind, value) in ["example.org", "*.test.org", "example.org/path", ""]
            .into_iter()
            .enumerate()
        {
            view.invoke_add_rule(kind as i32, value.into());
        }
        assert_eq!(view.get_exception_count(), 4);
        let rule = view.get_rules().row_data(0).unwrap();
        view.invoke_remove_rule(rule.id, rule.title);
        assert_eq!(view.get_exception_count(), 3);

        view.invoke_change_tab(2);
        view.invoke_import_rules(0, "## comment\nexample.net\nexample.net".into());
        assert_eq!(view.get_blocked_count(), 5);
        let starter_index = slint_commands::starter_lists()
            .unwrap()
            .iter()
            .position(|starter| !starter.wildcards.is_empty())
            .unwrap() as i32;
        view.invoke_import_starter(starter_index);
        view.invoke_change_tab(0);
        view.invoke_filter_kind(3);
        assert!(view.get_rules().iter().any(|row| row.kind == "Wildcard"));
        let count_after_starter = view.get_blocked_count();
        assert!(count_after_starter > 5);
        view.invoke_import_starter(starter_index);
        assert_eq!(view.get_blocked_count(), count_after_starter);
        view.invoke_import_rules(2, "*.*".into());
        assert!(!view.get_confirmation().is_empty());
        view.invoke_cancel_pending();

        view.invoke_toggle_list(second.id.clone());
        assert!(!view.get_block_lists().row_data(selected).unwrap().enabled);
        view.invoke_toggle_list(second.id.clone());
        assert!(view.get_block_lists().row_data(selected).unwrap().enabled);

        let first = (0..view.get_block_lists().row_count())
            .find_map(|index| {
                view.get_block_lists()
                    .row_data(index)
                    .filter(|row| row.title == "First")
            })
            .unwrap();
        execute(
            &state,
            Command::EnableProtection {
                list_id: first.id.parse().unwrap(),
                duration_minutes: Some(5),
                prevent_uninstall: true,
                prevent_service_stop: true,
                prevent_modification: true,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_refresh();
        assert!((0..view.get_block_lists().row_count()).any(|index| {
            view.get_block_lists()
                .row_data(index)
                .is_some_and(|row| row.id == first.id && row.restricted)
        }));
        view.invoke_toggle_list(first.id.clone());
        assert!(view.get_failed());
        view.invoke_delete_list(first.id);
        assert!(view.get_failed());
        assert_eq!(view.get_block_lists().row_count(), 2);

        view.invoke_delete_list(second.id.clone());
        assert_eq!(view.get_block_lists().row_count(), 1);
        view.invoke_refresh();
        view.invoke_confirm_pending();
        assert_eq!(view.get_block_lists().row_count(), 1);
        view.invoke_delete_list(second.id);
        assert_eq!(view.get_block_lists().row_count(), 1);
    }

    #[test]
    fn hold_action_requires_continuous_pointer_or_keyboard_input() {
        use super::super::{HoldActionTestWindow, Theme};
        use slint::platform::{Key, PointerEventButton, WindowEvent, update_timers_and_animations};
        use slint::{LogicalPosition, PhysicalSize};

        let surface = MinimalSoftwareWindow::new(Default::default());
        struct Surface(Rc<MinimalSoftwareWindow>);
        impl Platform for Surface {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        slint::platform::set_platform(Box::new(Surface(surface.clone()))).unwrap();
        let view = HoldActionTestWindow::new().unwrap();
        view.show().unwrap();
        surface.set_size(PhysicalSize::new(200, 100));
        let inside = LogicalPosition::new(50.0, 30.0);
        let outside = LogicalPosition::new(190.0, 80.0);
        let press = || {
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position: inside,
                button: PointerEventButton::Left,
            })
        };
        let release = || {
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position: inside,
                button: PointerEventButton::Left,
            })
        };
        let elapse = || {
            std::thread::sleep(Duration::from_millis(1650));
            update_timers_and_animations();
        };

        press();
        update_timers_and_animations();
        release();
        elapse();
        assert_eq!(view.get_completions(), 0, "early release cancels");

        press();
        update_timers_and_animations();
        view.window()
            .dispatch_event(WindowEvent::PointerMoved { position: outside });
        elapse();
        assert_eq!(view.get_completions(), 0, "pointer departure cancels");
        release();

        press();
        update_timers_and_animations();
        view.global::<Theme>().set_window_active(false);
        update_timers_and_animations();
        elapse();
        assert_eq!(view.get_completions(), 0, "window focus loss cancels");
        release();
        view.global::<Theme>().set_window_active(true);

        press();
        update_timers_and_animations();
        elapse();
        elapse();
        assert_eq!(
            view.get_completions(),
            1,
            "one completion per continuous hold"
        );
        release();

        view.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Space.into(),
        });
        update_timers_and_animations();
        view.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Space.into(),
        });
        elapse();
        assert_eq!(view.get_completions(), 1, "early key release cancels");

        view.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Return.into(),
        });
        update_timers_and_animations();
        elapse();
        view.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Return.into(),
        });
        elapse();
        assert_eq!(view.get_completions(), 2, "key repeat cannot run it twice");
        view.window().dispatch_event(WindowEvent::KeyReleased {
            text: Key::Return.into(),
        });
    }
}
