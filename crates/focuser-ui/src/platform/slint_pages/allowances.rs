use super::{Page, WebsitesWindow, monogram, schedule, tile_tint};
use focuser_app::{Command, CommandResult, execute};
use focuser_common::{
    allowance::{AllowanceMatch, AllowanceStatus},
    types::EntityId,
};
use slint::{Model, ModelRc, VecModel};
use std::rc::Rc;

use super::super::{AllowanceRow, SharedAllowanceRow};

const BLOCK_LISTS_PAGE: i32 = 1;
const ALLOWANCES_TAB: i32 = 1;

#[derive(Default)]
pub(super) struct PageState {
    list: Option<EntityId>,
    rows: Rc<VecModel<AllowanceRow>>,
}

impl PageState {
    pub(super) fn bind_model(&self, view: &WebsitesWindow) {
        view.set_allowance_rows(ModelRc::from(self.rows.clone()));
    }

    fn publish_rows(&self, rows: &[AllowanceStatus]) {
        let rows: Vec<_> = rows.iter().map(daily_row).collect();
        // Keep existing controls and keyboard focus in place during usage refreshes.
        if self.rows.row_count() == rows.len()
            && self.rows.iter().zip(&rows).all(|(a, b)| a.id == b.id)
        {
            for (index, row) in rows.into_iter().enumerate() {
                if self.rows.row_data(index).as_ref() != Some(&row) {
                    self.rows.set_row_data(index, row);
                }
            }
        } else {
            self.rows.set_vec(rows);
        }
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
    pub(super) fn open_allowances(&mut self, view: &WebsitesWindow, id: &str) {
        self.allowances.list = id.parse().ok();
        self.cancel(view);
        view.invoke_close_about();
        view.set_allowance_action_error("".into());
        self.load_allowances(view);
        view.set_page(BLOCK_LISTS_PAGE);
        view.set_block_lists_tab(ALLOWANCES_TAB);
    }

    pub(super) fn block_lists_tab_changed(&mut self, view: &WebsitesWindow) {
        if view.get_block_lists_tab() != ALLOWANCES_TAB {
            self.allowances.list = None;
            view.set_allowance_action_error("".into());
        } else {
            self.refresh_allowances(view);
        }
    }

    pub(super) fn refresh_allowances(&self, view: &WebsitesWindow) {
        if view.get_showing_allowances() {
            self.load_allowances(view);
        }
    }

    fn load_allowances(&self, view: &WebsitesWindow) {
        match self.publish_allowances(view) {
            Ok(()) => view.set_allowance_load_error("".into()),
            Err(error) => {
                view.set_allowances_locked(true);
                view.set_shared_allowance(SharedAllowanceRow::default());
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

    fn publish_allowances(&self, view: &WebsitesWindow) -> anyhow::Result<()> {
        let rows = self.daily_allowances()?;
        let (locked, mut shared, shared_sites, shared_apps) = {
            // Match the command layer's guard for manual, scheduled, and Focus locks.
            let engine = self
                .state
                .engine
                .lock()
                .map_err(|_| anyhow::anyhow!("Could not read block list protection."))?;
            let locked = engine
                .block_lists()
                .iter()
                .any(|list| engine.is_block_list_protected(list.id));
            let list = self
                .allowances
                .list
                .and_then(|id| engine.block_lists().iter().find(|list| list.id == id));
            let shared = list.map_or_else(SharedAllowanceRow::default, |list| SharedAllowanceRow {
                name: list.name.as_str().into(),
                locked: engine.is_block_list_protected(list.id),
                has_hours: schedule::ending_hours(list),
                minutes: list
                    .shared_allowance
                    .as_ref()
                    .map_or(0, |cfg| cfg.minutes as i32),
                status: "".into(),
            });
            let websites = list.is_some_and(|list| {
                shared.minutes > 0 && list.websites.iter().any(|rule| rule.enabled)
            });
            let applications = list.is_some_and(|list| {
                shared.minutes > 0 && list.applications.iter().any(|rule| rule.enabled)
            });
            (locked, shared, websites, applications)
        };
        if shared.minutes > 0
            && let CommandResult::SharedAllowanceStatus(statuses) =
                execute(&self.state, Command::GetSharedAllowanceStatus)?
        {
            shared.status = match statuses
                .iter()
                .find(|status| Some(status.block_list_id) == self.allowances.list && status.active)
            {
                Some(status) if status.remaining_secs == 0 => "Used up".into(),
                Some(status) => format!("{} min left", status.remaining_secs.div_ceil(60)).into(),
                None => "Outside scheduled hours".into(),
            };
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
                .any(|row| matches!(row.allowance.target, AllowanceMatch::AppExecutable(_))))
            && matches!(
                execute(&self.state, Command::GetBlockingHealth)?,
                CommandResult::BlockingHealth(health) if !health.app_usage_measurable
            );

        self.allowances.publish_rows(&rows);
        view.set_allowances_locked(locked);
        view.set_shared_allowance(shared);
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
            let target = match kind {
                0 => AllowanceMatch::Domain(target),
                1 => AllowanceMatch::AppExecutable(target),
                _ => anyhow::bail!("Choose an allowance type."),
            };
            execute(
                &self.state,
                Command::AllowanceCreate {
                    target,
                    daily_limit_secs: limit_seconds(minutes)?,
                    strict_mode: focused,
                },
            )?;
            view.set_allowance_target("".into());
            Ok(())
        })();
        self.finish_allowance_action(view, result);
    }

    pub(super) fn edit_allowance(&self, view: &WebsitesWindow, id: &str, edit: Edit) {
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
            Ok(())
        })();
        self.finish_allowance_action(view, result);
    }

    pub(super) fn set_shared_allowance(&self, view: &WebsitesWindow, minutes: i32) {
        let result = (|| {
            let list_id = self.allowances.list.ok_or_else(|| {
                anyhow::anyhow!("Choose a block list to edit its shared allowance.")
            })?;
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

fn limit_seconds(minutes: i32) -> anyhow::Result<u32> {
    anyhow::ensure!(
        (1..=1440).contains(&minutes),
        "Enter an allowance between 1 and 1440 minutes."
    );
    Ok(minutes as u32 * 60)
}

fn daily_row(row: &AllowanceStatus) -> AllowanceRow {
    let allowance = &row.allowance;
    let target = allowance.target.display();
    let limit = allowance.daily_limit_secs;
    AllowanceRow {
        id: allowance.id.to_string().into(),
        target: target.into(),
        mark: monogram(target).into(),
        tint: tile_tint(target),
        minutes: (limit.saturating_add(30) / 60) as i32,
        focused: allowance.strict_mode,
        enabled: allowance.enabled,
        spent: row.exhausted,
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
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = (u64::from(seconds) + 30) / 60;
    schedule::duration(minutes * 60_000_000_000)
}
