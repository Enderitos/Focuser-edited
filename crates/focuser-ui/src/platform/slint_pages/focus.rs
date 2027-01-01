use super::{
    dashboard::publish_rows,
    focus_preferences::{self, Preferences},
    format_usage_duration as compact, model,
};
use crate::platform::{
    slint_backend::{Backend, Request, execute},
    slint_websites::{FocusDialValue, FocusHistoryRow, FocusSegment, WebsitesWindow},
};
use chrono::{DateTime, Days, Local, NaiveDate, TimeZone, Utc};
use focuser_app::{Command, CommandResult};
use focuser_common::pomodoro::{PomodoroConfig, PomodoroPhase, PomodoroPreset, presets};
use focuser_core::db::{FocusPhaseRecord, PhaseDisposition};

const PHASES: [PomodoroPhase; 3] = [
    PomodoroPhase::Work,
    PomodoroPhase::ShortBreak,
    PomodoroPhase::LongBreak,
];
const INITIAL_SCALES: [u32; 3] = [60 * 60, 15 * 60, 30 * 60];

pub(super) fn phase_name(phase: PomodoroPhase) -> &'static str {
    match phase {
        PomodoroPhase::Work => "Focus",
        PomodoroPhase::ShortBreak => "Short break",
        PomodoroPhase::LongBreak => "Long break",
    }
}

pub(super) fn phase_index(phase: PomodoroPhase) -> i32 {
    match phase {
        PomodoroPhase::Work => 0,
        PomodoroPhase::ShortBreak => 1,
        PomodoroPhase::LongBreak => 2,
    }
}

fn minutes(seconds: u32) -> String {
    if seconds.is_multiple_of(60) {
        return (seconds / 60).to_string();
    }
    format!("{:.3}", f64::from(seconds) / 60.0)
        .trim_end_matches('0')
        .to_owned()
}

fn typed_seconds(text: &str) -> Option<u32> {
    let text = text.trim();
    let value = if let Some(seconds) = text.strip_suffix('s') {
        seconds.trim().parse::<f64>().ok()?
    } else {
        text.parse::<f64>().ok()? * 60.0
    };
    (value.is_finite() && (0.0..=f64::from(u32::MAX)).contains(&value))
        .then(|| value.round() as u32)
}

fn timeline(config: PomodoroConfig) -> Vec<(PomodoroPhase, u32)> {
    (1..=config
        .cycles_until_long_break
        .min(PomodoroConfig::MAX_CYCLES))
        .flat_map(|cycle| [PomodoroPhase::Work, config.break_after(cycle)])
        .map(|phase| (phase, config.duration(phase)))
        .collect()
}

pub(super) struct Focus {
    preferences: Option<Preferences>,
    pub config: PomodoroConfig,
    scales: [u32; 3],
    selected: Option<String>,
    history_revision: Option<i64>,
    displayed_history: Option<(NaiveDate, NaiveDate, i64)>,
}

impl Default for Focus {
    fn default() -> Self {
        Self {
            preferences: None,
            config: PomodoroConfig::CLASSIC,
            scales: INITIAL_SCALES,
            selected: None,
            history_revision: None,
            displayed_history: None,
        }
    }
}

impl Focus {
    pub fn initialize(&mut self, view: &WebsitesWindow, state: &Backend) -> anyhow::Result<()> {
        if self.preferences.is_some() {
            return Ok(());
        }
        let result = execute(
            state,
            Command::GetSetting {
                key: focus_preferences::KEY.into(),
                default: None,
            },
        )?;
        let preferences = match result {
            CommandResult::Setting(Some(value)) => {
                Preferences::decode(&value).map_err(anyhow::Error::msg)?
            }
            _ => Preferences::default(),
        };
        if let Some(preset) = preferences.presets.first() {
            self.selected = Some(preset.key.clone());
            self.config = preset.config;
        }
        self.preferences = Some(preferences);
        self.publish_preferences(view);
        self.publish_config(view);
        Ok(())
    }

    fn publish_preferences(&self, view: &WebsitesWindow) {
        let Some(preferences) = &self.preferences else {
            return;
        };
        view.set_dashboard_focus_presets(model(
            preferences
                .presets
                .iter()
                .map(|preset| preset.label.as_str().into())
                .collect(),
        ));
        view.set_dashboard_focus_shortcuts(model(
            preferences.shortcuts.iter().map(|&n| n as i32).collect(),
        ));
        view.set_dashboard_focus_shortcut_labels(model(
            preferences
                .shortcuts
                .iter()
                .map(|n| n.to_string().into())
                .collect(),
        ));
        view.set_dashboard_focus_preset(self.selected_index().map_or(-1, |index| index as i32));
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.selected.as_ref()?;
        self.preferences
            .as_ref()?
            .presets
            .iter()
            .position(|preset| &preset.key == key)
    }

    fn publish_config(&mut self, view: &WebsitesWindow) {
        let values = PHASES
            .into_iter()
            .enumerate()
            .map(|(index, phase)| {
                let seconds = self.config.duration(phase);
                let (minimum, maximum) = PomodoroConfig::duration_bounds(phase);
                self.scales[index] = self.scales[index]
                    .max(seconds.div_ceil(300) * 300)
                    .min(maximum);
                FocusDialValue {
                    text: minutes(seconds).into(),
                    scale: minutes(self.scales[index]).into(),
                    seconds: seconds as i32,
                    minimum: minimum as i32,
                    maximum: self.scales[index] as i32,
                }
            })
            .collect();
        publish_rows(
            view.get_dashboard_focus_dials(),
            |rows| view.set_dashboard_focus_dials(rows),
            values,
        );
        let cycles = self.config.cycles_until_long_break;
        view.set_dashboard_focus_cycles(cycles as i32);
        view.set_dashboard_focus_custom_cycle(
            self.preferences
                .as_ref()
                .is_some_and(|prefs| !prefs.shortcuts.contains(&cycles)),
        );
        let phases = timeline(self.config);
        let total: u32 = phases.iter().map(|(_, duration)| duration).sum();
        publish_rows(
            view.get_dashboard_focus_timeline(),
            |rows| view.set_dashboard_focus_timeline(rows),
            phases
                .into_iter()
                .map(|(phase, duration)| FocusSegment {
                    phase: phase_index(phase),
                    share: duration as f32 / total as f32,
                })
                .collect(),
        );
        view.set_dashboard_focus_total(compact(total.into()).into());
    }

    pub fn duration(
        &mut self,
        view: &WebsitesWindow,
        index: i32,
        text: &str,
        dragged: i32,
    ) -> anyhow::Result<()> {
        let Some(phase) = PHASES.get(index as usize).copied() else {
            return Ok(());
        };
        let seconds = if dragged >= 0 {
            Some(dragged as u32)
        } else {
            typed_seconds(text)
        }
        .ok_or_else(|| anyhow::anyhow!("Enter a duration in minutes."))?;
        let mut config = self.config;
        match phase {
            PomodoroPhase::Work => config.work_secs = seconds,
            PomodoroPhase::ShortBreak => config.short_break_secs = seconds,
            PomodoroPhase::LongBreak => config.long_break_secs = seconds,
        }
        config.validate().map_err(anyhow::Error::msg)?;
        self.config = config;
        self.publish_config(view);
        Ok(())
    }

    pub fn choose(&mut self, view: &WebsitesWindow, index: i32) {
        if let Some(preset) = self
            .preferences
            .as_ref()
            .and_then(|prefs| prefs.presets.get(index as usize))
        {
            self.config = preset.config;
            self.selected = Some(preset.key.clone());
            view.set_dashboard_focus_preset(index);
            self.publish_config(view);
        }
    }

    pub fn manage(
        &mut self,
        view: &WebsitesWindow,
        state: &Backend,
        action: &str,
        text: &str,
    ) -> anyhow::Result<()> {
        self.initialize(view, state)?;
        let mut prefs = self.preferences.clone().expect("Focus preferences loaded");
        let mut config = self.config;
        let mut selected = self.selected.clone();
        let index = self.selected_index();
        match action {
            "choose-cycles" | "save-shortcut" | "delete-shortcut" => {
                let count = text
                    .trim()
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Enter a whole number of rounds."))?;
                if action != "delete-shortcut" {
                    config.cycles_until_long_break = count;
                    config.validate().map_err(anyhow::Error::msg)?;
                }
                if action == "choose-cycles" {
                    self.config = config;
                    self.publish_config(view);
                    return Ok(());
                }
                match prefs.shortcuts.binary_search(&count) {
                    Ok(index) if action == "delete-shortcut" => {
                        prefs.shortcuts.remove(index);
                    }
                    Err(index) if action == "save-shortcut" => prefs.shortcuts.insert(index, count),
                    _ => {}
                }
            }
            "restore-shortcuts" => prefs.shortcuts = Preferences::default().shortcuts,
            "save-preset" | "rename-preset" => {
                let name = text.trim();
                anyhow::ensure!(
                    !name.is_empty() && name.chars().count() <= 40,
                    "Enter a preset name of up to 40 characters."
                );
                if action == "rename-preset" {
                    let index =
                        index.ok_or_else(|| anyhow::anyhow!("Select a preset to rename."))?;
                    prefs.presets[index].label = name.into();
                } else {
                    let key = focuser_common::types::new_id().to_string();
                    selected = Some(key.clone());
                    prefs.presets.push(PomodoroPreset {
                        key,
                        label: name.into(),
                        config,
                    });
                }
            }
            "update-preset" => {
                let index = index.ok_or_else(|| anyhow::anyhow!("Select a preset to update."))?;
                prefs.presets[index].config = config;
            }
            "delete-preset" => {
                let index = index.ok_or_else(|| anyhow::anyhow!("Select a preset to delete."))?;
                prefs.presets.remove(index);
                selected = None;
            }
            "restore-presets" => {
                for default in presets() {
                    if let Some(existing) = prefs
                        .presets
                        .iter_mut()
                        .find(|preset| preset.key == default.key)
                    {
                        *existing = default;
                    } else {
                        prefs.presets.push(default);
                    }
                }
            }
            _ => return Ok(()),
        }
        execute(
            state,
            Command::SetSetting {
                key: focus_preferences::KEY.into(),
                value: serde_json::to_string(&prefs)?,
            },
        )?;
        self.config = config;
        self.selected = selected;
        self.preferences = Some(prefs);
        self.publish_preferences(view);
        self.publish_config(view);
        Ok(())
    }

    pub fn live_history(&mut self, view: &WebsitesWindow, state: &Backend, revision: Option<i64>) {
        self.history_revision = revision;
        self.history(view, state);
    }

    pub fn history(&mut self, view: &WebsitesWindow, state: &Backend) {
        let period = view.get_dashboard_history_period();
        let (from, to) = history_dates(Local::now().date_naive(), period);
        let revision = self.history_revision.unwrap_or(-1);
        let key = (from, to, revision);
        if revision >= 0 && self.displayed_history == Some(key) {
            return;
        }
        let result: Result<Vec<FocusPhaseRecord>, String> = state.call(Request::FocusHistory {
            from: local_day_start(from),
            to: local_day_start(to),
        });
        match result {
            Ok(records) => {
                let (focus, breaks) = totals(&records);
                view.set_dashboard_history_focus(compact(focus).into());
                view.set_dashboard_history_breaks(compact(breaks).into());
                publish_rows(
                    view.get_dashboard_history_rows(),
                    |rows| view.set_dashboard_history_rows(rows),
                    records
                        .into_iter()
                        .map(|record| history_row(record, period == 2))
                        .collect(),
                );
                view.set_dashboard_history_error("".into());
                self.displayed_history = Some(key);
            }
            Err(error) => {
                view.set_dashboard_history_error(error.into());
                view.set_dashboard_history_rows(model(Vec::new()));
                view.set_dashboard_history_focus("—".into());
                view.set_dashboard_history_breaks("—".into());
                self.displayed_history = None;
            }
        }
    }
}

fn history_dates(today: NaiveDate, period: i32) -> (NaiveDate, NaiveDate) {
    match period {
        1 => (today - Days::new(1), today),
        2 => (today - Days::new(6), today + Days::new(1)),
        _ => (today, today + Days::new(1)),
    }
}

fn local_day_start(date: NaiveDate) -> DateTime<Utc> {
    let midnight = date.and_hms_opt(0, 0, 0).expect("midnight");
    // Midnight can be skipped or repeated when the time zone changes offset.
    (0..=24 * 60)
        .find_map(|minute| {
            Local
                .from_local_datetime(&(midnight + chrono::Duration::minutes(minute)))
                .earliest()
                .map(|time| time.with_timezone(&Utc))
        })
        .unwrap_or_else(|| midnight.and_utc())
}

fn totals(records: &[FocusPhaseRecord]) -> (u64, u64) {
    records.iter().fold((0, 0), |(focus, breaks), record| {
        let elapsed = u64::from(record.elapsed_secs);
        if record.phase.is_work() {
            (focus + elapsed, breaks)
        } else {
            (focus, breaks + elapsed)
        }
    })
}

fn history_row(record: FocusPhaseRecord, show_dates: bool) -> FocusHistoryRow {
    let start = record.started_at.with_timezone(&Local);
    let end = record.ended_at.with_timezone(&Local);
    let crosses_days = start.date_naive() != end.date_naive();
    let start_format = if show_dates || crosses_days {
        "%b %d %H:%M"
    } else {
        "%H:%M"
    };
    let end_format = if crosses_days { "%b %d %H:%M" } else { "%H:%M" };
    let disposition = match record.disposition {
        PhaseDisposition::Completed => "Completed",
        PhaseDisposition::Cancelled => "Cancelled",
        PhaseDisposition::Interrupted => "Interrupted",
        PhaseDisposition::Unrecorded => "Status unavailable",
    };
    FocusHistoryRow {
        phase: phase_index(record.phase),
        duration: compact(record.elapsed_secs.into()).into(),
        time: format!(
            "{} – {}",
            start.format(start_format),
            end.format(end_format)
        )
        .into(),
        list_name: record
            .list_name
            .unwrap_or_else(|| "Unknown block list".into())
            .into(),
        disposition: disposition.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precise_minutes_and_bounded_engine_timeline() {
        for seconds in [5, 30, 91, 4_500, 28_800] {
            assert_eq!(typed_seconds(&minutes(seconds)), Some(seconds));
        }
        let classic = timeline(PomodoroConfig::CLASSIC);
        assert_eq!(classic.last(), Some(&(PomodoroPhase::LongBreak, 900)));
        assert_eq!(
            compact(classic.iter().map(|(_, secs)| u64::from(*secs)).sum()),
            "2h 10m"
        );
        assert_eq!(
            timeline(PomodoroConfig {
                cycles_until_long_break: u32::MAX,
                ..PomodoroConfig::CLASSIC
            })
            .len(),
            40
        );
    }

    #[test]
    fn focus_custom_cycles_and_preset_management_persist_in_the_app_database() {
        use crate::{AppState, platform::slint_websites::slint_visual_tests::setup};
        use focuser_core::{BlockEngine, Database};
        use std::sync::Arc;

        let (_surface, _tick) = setup();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("focus.db");
        let open = || {
            Backend::local(Arc::new(AppState::new_headless(
                BlockEngine::new(Database::open(&path).unwrap()).unwrap(),
            )))
        };
        let view = WebsitesWindow::new().unwrap();
        let backend = open();
        let mut focus = Focus::default();
        focus.initialize(&view, &backend).unwrap();
        focus
            .manage(&view, &backend, "choose-cycles", "14")
            .unwrap();
        assert!(!focus.preferences.as_ref().unwrap().shortcuts.contains(&14));
        focus
            .manage(&view, &backend, "save-shortcut", "14")
            .unwrap();
        focus
            .manage(&view, &backend, "save-preset", "Reading")
            .unwrap();
        focus
            .manage(&view, &backend, "rename-preset", "Deep reading")
            .unwrap();
        focus
            .manage(&view, &backend, "delete-shortcut", "14")
            .unwrap();
        focus
            .manage(&view, &backend, "delete-shortcut", "2")
            .unwrap();
        assert_eq!(focus.config.cycles_until_long_break, 14);
        focus.choose(&view, 0);
        focus.manage(&view, &backend, "delete-preset", "").unwrap();
        assert_eq!(focus.config, PomodoroConfig::CLASSIC);
        drop(backend);

        let backend = open();
        let mut reloaded = Focus::default();
        reloaded.initialize(&view, &backend).unwrap();
        let preferences = reloaded.preferences.as_ref().unwrap();
        assert!(!preferences.shortcuts.contains(&2));
        assert!(!preferences.shortcuts.contains(&14));
        assert_eq!(
            preferences
                .presets
                .iter()
                .map(|p| p.label.as_str())
                .collect::<Vec<_>>(),
            ["Long", "Sprint", "Deep reading"]
        );
        reloaded.choose(&view, 2);
        assert_eq!(reloaded.config.cycles_until_long_break, 14);
        reloaded
            .manage(&view, &backend, "choose-cycles", "17")
            .unwrap();
        reloaded
            .manage(&view, &backend, "update-preset", "")
            .unwrap();
        reloaded
            .manage(&view, &backend, "restore-presets", "")
            .unwrap();
        reloaded
            .manage(&view, &backend, "restore-shortcuts", "")
            .unwrap();
        let prefs = reloaded.preferences.unwrap();
        assert_eq!(prefs.shortcuts, (1..=4).collect::<Vec<_>>());
        assert!(prefs.presets.iter().any(|p| p.key == "classic"));
        assert!(
            prefs
                .presets
                .iter()
                .any(|p| p.label == "Deep reading" && p.config.cycles_until_long_break == 17)
        );
    }

    #[test]
    fn periods_include_today_and_elapsed_time_counts_for_cancelled_phases() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        assert_eq!(history_dates(today, 0), (today, today + Days::new(1)));
        assert_eq!(history_dates(today, 1), (today - Days::new(1), today));
        assert_eq!(
            history_dates(today, 2),
            (today - Days::new(6), today + Days::new(1))
        );
        let record = |phase, elapsed_secs| FocusPhaseRecord {
            phase,
            elapsed_secs,
            started_at: local_day_start(today),
            ended_at: local_day_start(today),
            list_name: None,
            disposition: PhaseDisposition::Cancelled,
        };
        assert_eq!(
            totals(&[
                record(PomodoroPhase::Work, 20),
                record(PomodoroPhase::ShortBreak, 45),
                record(PomodoroPhase::LongBreak, 90)
            ]),
            (20, 135)
        );
    }
}
