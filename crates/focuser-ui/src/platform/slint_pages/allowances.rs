use super::{Page, WebsitesWindow, schedule, tile_tint};
use crate::platform::slint_backend::{Request, execute};
use focuser_app::{Command, CommandResult, command::AllowanceProtectionStatus};
use focuser_common::{
    allowance::{AllowanceMatch, AllowanceStatus},
    types::{BlockList, EntityId},
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

use super::super::{AllowanceRow, SharedAllowanceRow, Theme};

#[derive(Default)]
pub(super) struct PageState {
    rows: Rc<VecModel<AllowanceRow>>,
    all_rows: RefCell<Vec<AllowanceRow>>,
    shared_rows: Rc<VecModel<SharedAllowanceRow>>,
}

impl PageState {
    pub(super) fn filter(&self, selection: i32) {
        let rows = self
            .all_rows
            .borrow()
            .iter()
            .filter(|row| match selection {
                1 => !row.app,
                2 => row.app,
                _ => true,
            })
            .cloned()
            .collect();
        publish_rows(&self.rows, rows, |a, b| a.id == b.id);
    }

    pub(super) fn bind_model(&self, view: &WebsitesWindow) {
        view.set_allowance_rows(ModelRc::from(self.rows.clone()));
        view.set_shared_allowance_rows(ModelRc::from(self.shared_rows.clone()));
    }
}

fn publish_rows<T: Clone + PartialEq + 'static>(
    model: &VecModel<T>,
    rows: Vec<T>,
    same_id: impl Fn(&T, &T) -> bool,
) {
    // Keep existing controls and keyboard focus in place during usage refreshes.
    if model.row_count() == rows.len() && model.iter().zip(&rows).all(|(a, b)| same_id(&a, b)) {
        for (index, row) in rows.into_iter().enumerate() {
            if model.row_data(index).as_ref() != Some(&row) {
                model.set_row_data(index, row);
            }
        }
    } else {
        model.set_vec(rows);
    }
}

pub(super) enum Edit {
    Minutes(i32),
    Enabled(bool),
    Focused(bool),
    Reset,
    Delete,
}

impl Page {
    pub(super) fn refresh_allowances(&self, view: &WebsitesWindow) {
        if view.get_showing_allowances() {
            self.load_allowances(view);
        }
    }

    fn load_allowances(&self, view: &WebsitesWindow) {
        match self.publish_allowances(view) {
            Ok(()) => view.set_allowance_load_error("".into()),
            Err(error) => {
                self.allowances.shared_rows.set_vec(Vec::new());
                view.set_allowance_load_error(error.to_string().into());
            }
        }
    }

    fn daily_allowances(&self) -> anyhow::Result<Vec<AllowanceStatus>> {
        match execute(&self.state, Command::AllowanceList)? {
            CommandResult::Allowances(rows) => Ok(rows),
            _ => anyhow::bail!("Unexpected allowance response."),
        }
    }

    pub(super) fn daily_protection_statuses(
        &self,
    ) -> anyhow::Result<Vec<AllowanceProtectionStatus>> {
        match execute(&self.state, Command::GetAllowanceProtectionStatus)? {
            CommandResult::AllowanceProtectionStatus(rows) => Ok(rows),
            _ => anyhow::bail!("Unexpected allowance protection response."),
        }
    }

    fn publish_allowances(&self, view: &WebsitesWindow) -> anyhow::Result<()> {
        let rows = self.daily_allowances()?;
        let protections: HashMap<_, _> = self
            .daily_protection_statuses()?
            .into_iter()
            .map(|scope| (scope.id, scope))
            .collect();
        let (mut shared, shared_sites, shared_apps) = {
            let lists: Vec<(BlockList, bool)> = self
                .state
                .call(Request::AllowanceLists)
                .map_err(anyhow::Error::msg)?;
            let mut websites = false;
            let mut applications = false;
            let shared: Vec<_> = lists
                .iter()
                .map(|(list, protected)| {
                    let protected = *protected;
                    if list.shared_allowance.is_some() {
                        websites |= list.websites.iter().any(|rule| rule.enabled);
                        applications |= list.applications.iter().any(|rule| rule.enabled);
                    }
                    (
                        list.id,
                        SharedAllowanceRow {
                            id: list.id.to_string().into(),
                            name: list.name.as_str().into(),
                            locked: protected,
                            has_hours: schedule::ending_hours(list),
                            minutes: list
                                .shared_allowance
                                .as_ref()
                                .map_or(0, |cfg| cfg.minutes as i32),
                            status: "".into(),
                            progress: 0.0,
                        },
                    )
                })
                .collect();
            (shared, websites, applications)
        };
        if shared.iter().any(|(_, row)| row.minutes > 0)
            && let CommandResult::SharedAllowanceStatus(statuses) =
                execute(&self.state, Command::GetSharedAllowanceStatus)?
        {
            let remaining: HashMap<_, _> = statuses
                .into_iter()
                .filter(|status| status.active)
                .map(|status| (status.block_list_id, status.remaining_secs))
                .collect();
            for (id, row) in &mut shared {
                if row.minutes > 0 {
                    row.progress = remaining.get(id).map_or(0.0, |secs| {
                        (1.0 - *secs as f32 / (row.minutes as f32 * 60.0)).clamp(0.0, 1.0)
                    });
                    row.status = match remaining.get(id) {
                        Some(0) => "Used up".into(),
                        Some(secs) => {
                            format!("{} left", super::format_usage_duration(u64::from(*secs)))
                                .into()
                        }
                        None => "Outside scheduled hours".into(),
                    };
                }
            }
        }

        let website_warning = (shared_sites
            || rows
                .iter()
                .any(|row| matches!(row.allowance.target, AllowanceMatch::Domain(_))))
            && matches!(
                execute(&self.state, Command::GetBrowserStatus)?,
                CommandResult::BrowserStatus(browsers)
                    if !browsers.iter().any(|browser| browser.extension_connected)
            );
        let app_warning = (shared_apps
            || rows
                .iter()
                .any(|row| !matches!(row.allowance.target, AllowanceMatch::Domain(_))))
            && matches!(
                execute(&self.state, Command::GetBlockingHealth)?,
                CommandResult::BlockingHealth(health) if !health.app_usage_measurable
            );

        *self.allowances.all_rows.borrow_mut() = rows
            .iter()
            .map(|row| daily_row(row, protections.get(&row.allowance.id)))
            .collect();
        self.allowances.filter(view.get_allowance_filter());
        publish_rows(
            &self.allowances.shared_rows,
            shared.into_iter().map(|(_, row)| row).collect(),
            |a, b| a.id == b.id,
        );
        view.set_allowance_protected_edit_limit(
            self.allowances
                .all_rows
                .borrow()
                .iter()
                .find(|row| row.protected && row.id == view.get_allowance_edit_id())
                .map_or(0, |row| row.minutes),
        );
        view.set_allowance_website_warning(website_warning);
        view.set_allowance_app_warning(app_warning);
        Ok(())
    }

    pub(super) fn add_allowance(
        &self,
        view: &WebsitesWindow,
        kind: i32,
        target: &str,
        minutes: i32,
        focused: bool,
    ) {
        let target = target.trim().to_owned();
        let result = (|| {
            let edit = view.get_allowance_edit_id();
            let command = if edit.is_empty() {
                Command::AllowanceCreate {
                    target: allowance_target(kind, target)?,
                    daily_limit_secs: limit_seconds(minutes)?,
                    strict_mode: focused,
                }
            } else {
                let id = edit.parse()?;
                let existing = self
                    .daily_allowances()?
                    .into_iter()
                    .find(|row| row.allowance.id == id)
                    .ok_or_else(|| anyhow::anyhow!("This allowance no longer exists."))?
                    .allowance;
                Command::AllowanceUpdate {
                    id,
                    daily_limit_secs: limit_seconds(minutes)?,
                    strict_mode: focused,
                    enabled: existing.enabled,
                }
            };
            let result = execute(&self.state, command)?;
            if edit.is_empty()
                && let CommandResult::Allowance(allowance) = result
            {
                view.global::<Theme>()
                    .set_added_row(allowance.id.to_string().into());
            }
            view.set_allowance_target("".into());
            view.set_allowance_edit_id("".into());
            view.set_allowance_minutes(30);
            Ok(())
        })();
        self.finish_allowance_action(view, result);
    }

    pub(super) fn open_allowance(&self, view: &WebsitesWindow, kind: i32, value: &str) {
        view.set_page(super::navigation::ALLOWANCES);
        view.set_remembered_rules_page(super::navigation::ALLOWANCES);
        view.set_allowance_kind(kind.min(4));
        view.set_allowance_subfolders(kind == 5);
        view.set_allowance_target(value.into());
        view.set_allowance_edit_id("".into());
        view.set_allowance_minutes(30);
        view.set_allowance_focused(true);
        view.set_allowance_action_error("".into());
        self.load_allowances(view);
        let rows = self.allowances.all_rows.borrow();
        if let Some(row) = rows.iter().find(|row| {
            row.kind == kind
                && if matches!(kind, 2 | 4 | 5) {
                    focuser_common::block::normalized_windows_path(&row.target)
                        .zip(focuser_common::block::normalized_windows_path(value))
                        .is_some_and(|(a, b)| a == b)
                } else {
                    row.target.eq_ignore_ascii_case(value.trim())
                }
        }) {
            view.set_allowance_edit_id(row.id.clone());
            view.set_allowance_minutes(row.minutes);
            view.set_allowance_focused(row.focused);
            view.set_allowance_protected_edit_limit(if row.protected { row.minutes } else { 0 });
        } else {
            view.set_allowance_protected_edit_limit(0);
        }
    }

    pub(super) fn edit_allowance(&self, view: &WebsitesWindow, id: &str, edit: Edit) {
        let deleting = matches!(&edit, Edit::Delete);
        let result = (|| {
            let id = id.parse()?;
            let command = match edit {
                Edit::Reset => Command::AllowanceResetToday { id },
                Edit::Delete => Command::AllowanceDelete { id },
                edit => {
                    let mut allowance = self
                        .daily_allowances()?
                        .into_iter()
                        .find(|row| row.allowance.id == id)
                        .ok_or_else(|| anyhow::anyhow!("This allowance no longer exists."))?
                        .allowance;
                    match edit {
                        Edit::Minutes(minutes) => {
                            allowance.daily_limit_secs = limit_seconds(minutes)?
                        }
                        Edit::Enabled(enabled) => allowance.enabled = enabled,
                        Edit::Focused(focused) => allowance.strict_mode = focused,
                        Edit::Reset | Edit::Delete => unreachable!(),
                    }
                    Command::AllowanceUpdate {
                        id,
                        daily_limit_secs: allowance.daily_limit_secs,
                        strict_mode: allowance.strict_mode,
                        enabled: allowance.enabled,
                    }
                }
            };
            execute(&self.state, command)?;
            if deleting {
                view.global::<Theme>()
                    .set_removed_row(id.to_string().into());
            }
            Ok(())
        })();
        self.finish_allowance_action(view, result);
    }

    pub(super) fn set_shared_allowance(&self, view: &WebsitesWindow, id: &str, minutes: i32) {
        let result = (|| {
            let list_id = id.parse::<EntityId>()?;
            execute(
                &self.state,
                Command::ConfigureSharedAllowance {
                    list_id,
                    minutes: if minutes == 0 {
                        None
                    } else {
                        Some(limit_seconds(minutes)? / 60)
                    },
                },
            )?;
            Ok(())
        })();
        self.finish_allowance_action(view, result);
    }

    fn finish_allowance_action(&self, view: &WebsitesWindow, result: anyhow::Result<()>) {
        view.set_allowance_action_error(
            result
                .err()
                .map_or_else(Default::default, |error| error.to_string().into()),
        );
        self.refresh_allowances(view);
    }
}

fn allowance_target(kind: i32, value: String) -> anyhow::Result<AllowanceMatch> {
    Ok(match kind {
        0 => AllowanceMatch::Domain(value),
        1 => AllowanceMatch::AppExecutable(value),
        2 => AllowanceMatch::AppPath(value.replace('/', r"\")),
        3 => AllowanceMatch::AppWindowTitle(value),
        4 | 5 => AllowanceMatch::AppFolder {
            path: value,
            include_subfolders: kind == 5,
        },
        _ => anyhow::bail!("Choose an allowance type."),
    })
}

fn limit_seconds(minutes: i32) -> anyhow::Result<u32> {
    anyhow::ensure!(
        (1..=1440).contains(&minutes),
        "Enter an allowance between 1 and 1440 minutes."
    );
    Ok(minutes as u32 * 60)
}

fn daily_row(row: &AllowanceStatus, scope: Option<&AllowanceProtectionStatus>) -> AllowanceRow {
    let allowance = &row.allowance;
    let target = allowance.target.display();
    let limit = allowance.daily_limit_secs;
    AllowanceRow {
        id: allowance.id.to_string().into(),
        target: target.into(),
        name: match &allowance.target {
            AllowanceMatch::AppPath(path) => path.rsplit(['/', '\\']).next().unwrap_or(target),
            _ => target,
        }
        .into(),
        app: !matches!(allowance.target, AllowanceMatch::Domain(_)),
        kind: match allowance.target {
            AllowanceMatch::Domain(_) => 0,
            AllowanceMatch::AppExecutable(_) => 1,
            AllowanceMatch::AppPath(_) => 2,
            AllowanceMatch::AppWindowTitle(_) => 3,
            AllowanceMatch::AppFolder {
                include_subfolders: false,
                ..
            } => 4,
            AllowanceMatch::AppFolder {
                include_subfolders: true,
                ..
            } => 5,
        },
        tint: tile_tint(target),
        minutes: limit.div_ceil(60) as i32,
        focused: allowance.strict_mode,
        enabled: allowance.enabled,
        spent: row.exhausted,
        protected: scope.is_some(),
        can_unlock: scope.is_some_and(|scope| scope.can_unlock),
        protection_status: scope
            .map_or_else(String::new, |scope| match scope.expires_at {
                None => "Locked until unlocked".into(),
                Some(end) => format!(
                    "Locked until {}",
                    end.with_timezone(&chrono::Local).format("%b %-d, %H:%M")
                ),
            })
            .into(),
        shared_pause: row.paused_by_shared,
        usage: if row.exhausted {
            format!(
                "Used all {}, blocked for the rest of today",
                duration(limit)
            )
        } else {
            format!(
                "{} used · {} left",
                duration(row.used_today_secs),
                duration(row.remaining_secs)
            )
        }
        .into(),
        progress: (row.used_today_secs as f32 / limit.max(1) as f32).min(1.0),
    }
}

fn duration(seconds: u32) -> String {
    super::format_usage_duration(u64::from(seconds))
}
