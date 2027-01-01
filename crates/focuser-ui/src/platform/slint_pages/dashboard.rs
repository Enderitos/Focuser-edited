//! Dashboard snapshots and adapters for the existing statistics and focus commands.
use super::{format_usage_duration as duration, model};
use crate::platform::{
    slint_backend::{
        Backend, DashboardLive, DashboardOverview, DashboardStatistics, Request, execute,
    },
    slint_websites::{ChartDay, ChartLine, DashboardRank, DashboardStat, WebsitesWindow},
};
use chrono::{Days, Local, NaiveDate};
use focuser_app::Command;
use focuser_common::{
    pomodoro::{PomodoroConfig, PomodoroPhase, presets},
    types::{EntityId, UsageStat},
};
use slint::{Color, Model, ModelRc, VecModel};
use std::{collections::BTreeMap, fmt::Write};

const RANGE_DAYS: [u64; 4] = [1, 7, 30, 90];
const SERIES_COLORS: [u32; 6] = [
    0xffa78bfa, 0xff38bdf8, 0xff2dd4bf, 0xfffbbf24, 0xfff472b6, 0xff818cf8,
];

#[derive(Default)]
pub(super) struct Dashboard {
    stats: Option<Statistics>,
    ranking_revision: Option<(i64, u64)>,
    activity_revision: Option<(NaiveDate, (i64, u64))>,
    blocked_today: u64,
    chart: Option<(i32, slint::SharedString, bool)>,
}

fn countdown(seconds: u64) -> String {
    if seconds >= 3600 {
        return format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        );
    }
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn stat(label: &str, value: impl ToString, hint: &str) -> DashboardStat {
    DashboardStat {
        label: label.into(),
        value: value.to_string().into(),
        hint: hint.into(),
    }
}

impl Dashboard {
    pub(super) fn refresh(
        &mut self,
        view: &WebsitesWindow,
        state: &Backend,
    ) -> Result<Result<(), String>, String> {
        let today = Local::now().date_naive();
        let (from, stats_known) = self.statistics_range(view, today);
        let DashboardOverview {
            list_count,
            active,
            rules,
            locks,
            next_unlock_secs,
            activity_revision,
            activity,
            statistics,
        } = state.call(Request::DashboardOverview {
            date: today,
            known: self
                .activity_revision
                .filter(|(date, _)| *date == today)
                .map(|(_, revision)| revision),
            statistics_from: from,
            statistics_known: stats_known,
            ranking_known: self.ranking_revision,
        })?;
        if let Some(activity) = activity {
            self.activity_revision = Some((today, activity_revision));
            self.blocked_today = activity[6].0;
            let attempts_this_week: u64 = activity.iter().map(|(count, _)| count).sum();
            let tracked_seconds: u64 = activity.iter().map(|(_, time)| time).sum();
            view.set_activity_summary(
                format!(
                    "{attempts_this_week} blocked attempts · {} tracked activity",
                    duration(tracked_seconds)
                )
                .into(),
            );
        }
        let attempts = self.blocked_today;
        let lock_hint = match next_unlock_secs {
            Some(seconds) => format!("Next unlock in {}", duration(seconds)),
            None if locks > 0 => "Until unlocked".to_string(),
            None => "No lists locked".to_string(),
        };

        publish_rows(
            view.get_overview_stats(),
            |rows| view.set_overview_stats(rows),
            vec![
                stat(
                    "Blocked today",
                    attempts,
                    if attempts == 0 {
                        "No attempts recorded yet"
                    } else {
                        "Attempts across sites and apps"
                    },
                ),
                stat("Active lists", format!("{active} / {list_count}"), ""),
                stat("Active rules", rules, "Website and application rules"),
                stat("Protected lists", locks, &lock_hint),
            ],
        );
        view.set_dashboard_enabled_share(if list_count == 0 {
            0.0
        } else {
            active as f32 / list_count as f32
        });
        view.set_dashboard_has_lists(list_count != 0);
        view.set_dashboard_has_locks(locks != 0);
        Ok(statistics.map(|statistics| self.publish_statistics(view, from, today, statistics)))
    }

    pub(super) fn live(view: &WebsitesWindow, state: &Backend) {
        let now = focuser_common::blocking_time::local_now();
        let live: Result<DashboardLive, _> = state.call(Request::DashboardLive);
        let DashboardLive { grants, focus } = match live {
            Ok(live) => live,
            Err(error) => DashboardLive {
                grants: Err(error.clone()),
                focus: Err(error),
            },
        };
        let grants = match grants {
            Ok(grants) => grants,
            Err(error) => {
                tracing::warn!(%error, "Could not read active website overrides for Dashboard");
                Vec::new()
            }
        };
        // Overlapping grants can cover the same hostname. Show its next expiry.
        let mut hosts = BTreeMap::<String, i64>::new();
        let now_ms = now.timestamp_millis();
        for (hostname, expires_at_ms) in grants {
            let ms = expires_at_ms.saturating_sub(now_ms);
            if ms > 0 {
                hosts
                    .entry(hostname)
                    .and_modify(|expiry| *expiry = (*expiry).min(ms))
                    .or_insert(ms);
            }
        }
        let (host, remaining) = hosts
            .iter()
            .min_by_key(|(_, ms)| *ms)
            .map(|(host, ms)| {
                let additional = hosts.len() - 1;
                let label = if additional == 0 {
                    host.clone()
                } else {
                    format!("{host} +{additional} more")
                };
                let time = countdown(((ms - 1) / 1000 + 1) as u64);
                let remaining = if additional == 0 {
                    format!("{time} remaining")
                } else {
                    format!("Next expiry in {time}")
                };
                (label, remaining)
            })
            .unwrap_or_default();
        view.set_dashboard_override_host(host.into());
        view.set_dashboard_override_time(remaining.into());

        match focus {
            Ok(status) => {
                view.set_dashboard_focus_available(true);
                view.set_dashboard_focus_running(status.is_some());
                if let Some(status) = status {
                    let phase = match status.current_phase {
                        PomodoroPhase::Work => "Focus",
                        PomodoroPhase::ShortBreak => "Short break",
                        PomodoroPhase::LongBreak => "Long break",
                    };
                    view.set_dashboard_focus_phase(
                        if status.paused { "Paused" } else { phase }.into(),
                    );
                    let time = countdown(status.remaining_secs.into());
                    super::publish_countdown(&time, view.get_dashboard_focus_digits(), |digits| {
                        view.set_dashboard_focus_digits(digits)
                    });
                    view.set_dashboard_focus_time(time.into());
                    view.set_dashboard_focus_detail(
                        format!(
                            "{} · Round {} of {}",
                            status.block_list_name,
                            status.current_cycle,
                            status.config.cycles_until_long_break
                        )
                        .into(),
                    );
                    view.set_dashboard_focus_lock(status.locked_rounds_left > 0);
                    view.set_dashboard_focus_paused(status.paused);
                    let elapsed = status
                        .phase_duration_secs
                        .saturating_sub(status.remaining_secs);
                    view.set_dashboard_focus_progress(
                        elapsed as f32 / status.phase_duration_secs.max(1) as f32,
                    );
                }
            }
            Err(error) => {
                view.set_dashboard_focus_available(false);
                tracing::warn!(%error, "Could not read focus session for Dashboard");
            }
        }
    }

    pub(super) fn show_preset(view: &WebsitesWindow, index: i32) {
        if let Some(preset) = presets().get(index as usize) {
            let config = preset.config;
            view.set_dashboard_work((config.work_secs / 60).to_string().into());
            view.set_dashboard_short_break((config.short_break_secs / 60).to_string().into());
            view.set_dashboard_long_break((config.long_break_secs / 60).to_string().into());
            view.set_dashboard_cycles(config.cycles_until_long_break.to_string().into());
        }
    }

    pub(super) fn focus_command(
        view: &WebsitesWindow,
        state: &Backend,
        selected: Option<EntityId>,
        action: i32,
    ) -> anyhow::Result<()> {
        let command = match action {
            0 => {
                let block_list_id =
                    selected.ok_or_else(|| anyhow::anyhow!("Choose a block list."))?;
                let config = if view.get_dashboard_focus_custom() {
                    let number = |input: slint::SharedString, field: &str| {
                        input
                            .trim()
                            .parse::<u32>()
                            .map_err(|_| anyhow::anyhow!("Enter a whole number for {field}."))
                    };
                    PomodoroConfig {
                        work_secs: number(view.get_dashboard_work(), "focus minutes")?
                            .saturating_mul(60),
                        short_break_secs: number(
                            view.get_dashboard_short_break(),
                            "short break minutes",
                        )?
                        .saturating_mul(60),
                        long_break_secs: number(
                            view.get_dashboard_long_break(),
                            "long break minutes",
                        )?
                        .saturating_mul(60),
                        cycles_until_long_break: number(view.get_dashboard_cycles(), "rounds")?,
                    }
                } else {
                    let idx = view.get_dashboard_focus_preset() as usize;
                    presets()
                        .get(idx)
                        .map(|preset| preset.config)
                        .ok_or_else(|| anyhow::anyhow!("Choose a focus preset."))?
                };
                let lock_rounds = if view.get_dashboard_lock_session() {
                    Some(
                        view.get_dashboard_lock_rounds()
                            .trim()
                            .parse::<u32>()
                            .map_err(|_| {
                                anyhow::anyhow!("Enter a whole number for locked rounds.")
                            })?,
                    )
                } else {
                    None
                };
                Command::PomodoroStart {
                    block_list_id,
                    config,
                    lock_rounds,
                }
            }
            1 => Command::PomodoroPause,
            2 => Command::PomodoroResume,
            3 => Command::PomodoroSkip,
            4 => Command::PomodoroStop,
            _ => return Ok(()),
        };
        execute(state, command)?;
        Self::live(view, state);
        Ok(())
    }

    fn statistics_range(
        &self,
        view: &WebsitesWindow,
        to: NaiveDate,
    ) -> (NaiveDate, Option<(i64, u64)>) {
        let span = RANGE_DAYS[view.get_dashboard_range().clamp(0, 3) as usize];
        let from = to - Days::new(span - 1);
        let known = self
            .stats
            .as_ref()
            .filter(|stats| stats.from == from && stats.to == to)
            .map(|stats| stats.revision);
        (from, known)
    }

    pub(super) fn statistics(
        &mut self,
        view: &WebsitesWindow,
        state: &Backend,
    ) -> Result<(), String> {
        let to = Local::now().date_naive();
        let (from, known) = self.statistics_range(view, to);
        let statistics = state.call(Request::DashboardStatistics {
            from,
            to,
            known,
            ranking_known: self.ranking_revision,
        })?;
        self.publish_statistics(view, from, to, statistics);
        Ok(())
    }

    fn publish_statistics(
        &mut self,
        view: &WebsitesWindow,
        from: NaiveDate,
        to: NaiveDate,
        DashboardStatistics {
            revision,
            rows,
            ranking_revision,
            ranking,
        }: DashboardStatistics,
    ) {
        self.ranking_revision = Some(ranking_revision);
        if let Some(ranking) = ranking {
            let max_attempts = ranking.first().map_or(1, |row| row.blocked_attempts.max(1));
            publish_rows(
                view.get_dashboard_ranked(),
                |rows| view.set_dashboard_ranked(rows),
                ranking
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| DashboardRank {
                        rank: (index + 1).to_string().into(),
                        application: row.domain_or_app.to_ascii_lowercase().ends_with(".exe"),
                        name: row.domain_or_app.into(),
                        attempts: row.blocked_attempts.to_string().into(),
                        recorded: duration(row.duration_seconds).into(),
                        share: row.blocked_attempts as f32 / max_attempts as f32,
                    })
                    .collect(),
            );
        }
        if let Some(rows) = rows {
            if let Some(stats) = self
                .stats
                .as_mut()
                .filter(|stats| stats.matches(from, to, &rows))
            {
                // An unrelated write can invalidate the database-wide revision.
                stats.revision = revision;
            } else {
                let stats = Statistics::new(from, to, revision, rows);
                stats.publish(view);
                self.stats = Some(stats);
                self.chart = None;
            }
        }
        self.publish_chart(view);
    }

    pub(super) fn choose_target(&mut self, view: &WebsitesWindow, index: i32) {
        if let Some(target) = self
            .stats
            .as_ref()
            .and_then(|stats| stats.targets.get(index as usize))
        {
            view.set_dashboard_target(target.name.as_str().into());
        }
        self.publish_chart(view);
    }

    pub(super) fn publish_chart(&mut self, view: &WebsitesWindow) {
        let Some(stats) = &self.stats else { return };
        let mode = view.get_dashboard_chart();
        let key = (
            mode,
            view.get_dashboard_target(),
            mode == 1 && view.get_dashboard_metric() == 1,
        );
        if self.chart.as_ref() == Some(&key) {
            return;
        }
        let index = stats
            .targets
            .iter()
            .position(|target| key.1 == target.name)
            .or_else(|| (!stats.targets.is_empty()).then_some(0));
        stats.publish_chart(view, key.0, index, key.2);
        self.chart = Some(key);
    }
}

// Attach the model lazily, then keep its existing rows when the rendered
// values are unchanged. Stable-size updates notify only the affected rows.
pub(super) fn publish_rows<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    set: impl FnOnce(ModelRc<T>),
    rows: Vec<T>,
) {
    if let Some(current) = current.as_any().downcast_ref::<VecModel<T>>() {
        if current.row_count() != rows.len() {
            current.set_vec(rows);
        } else {
            for (index, row) in rows.into_iter().enumerate() {
                if current.row_data(index).as_ref() != Some(&row) {
                    current.set_row_data(index, row);
                }
            }
        }
    } else if !rows.is_empty() {
        set(model(rows));
    }
}

#[derive(Clone, Copy, Default)]
struct Counts {
    attempts: u64,
    seconds: u64,
}

impl Counts {
    fn add(&mut self, other: Self) {
        self.attempts = self.attempts.saturating_add(other.attempts);
        self.seconds = self.seconds.saturating_add(other.seconds);
    }
}

struct Target {
    name: String,
    total: Counts,
    // Keep sparse daily counts. Some histories have thousands of distinct sites.
    daily: BTreeMap<usize, Counts>,
}

struct Statistics {
    from: NaiveDate,
    to: NaiveDate,
    revision: (i64, u64),
    rows: Vec<UsageStat>,
    daily: Vec<Counts>,
    targets: Vec<Target>,
    total: Counts,
}

impl Statistics {
    fn new(from: NaiveDate, to: NaiveDate, revision: (i64, u64), rows: Vec<UsageStat>) -> Self {
        let days = (to - from).num_days() as usize + 1;
        let mut daily = vec![Counts::default(); days];
        let mut targets = BTreeMap::new();
        let mut total = Counts::default();
        for row in &rows {
            let index = (row.date - from).num_days() as usize;
            let Some(day) = daily.get_mut(index) else {
                continue;
            };
            let counts = Counts {
                attempts: row.blocked_attempts,
                seconds: row.duration_seconds,
            };
            day.add(counts);
            total.add(counts);
            let target = targets
                .entry(row.domain_or_app.as_str())
                .or_insert_with(|| Target {
                    name: row.domain_or_app.clone(),
                    total: Counts::default(),
                    daily: BTreeMap::new(),
                });
            target.total.add(counts);
            target.daily.entry(index).or_default().add(counts);
        }
        let mut targets: Vec<_> = targets.into_values().collect();
        targets.sort_unstable_by(|a, b| {
            b.total
                .attempts
                .cmp(&a.total.attempts)
                .then_with(|| b.total.seconds.cmp(&a.total.seconds))
                .then_with(|| a.name.cmp(&b.name))
        });
        Self {
            from,
            to,
            revision,
            rows,
            daily,
            targets,
            total,
        }
    }

    fn matches(&self, from: NaiveDate, to: NaiveDate, rows: &[UsageStat]) -> bool {
        self.from == from
            && self.to == to
            && self.rows.len() == rows.len()
            && self.rows.iter().zip(rows).all(|(a, b)| {
                a.date == b.date
                    && a.domain_or_app == b.domain_or_app
                    && a.blocked_attempts == b.blocked_attempts
                    && a.duration_seconds == b.duration_seconds
            })
    }

    fn date_label(&self, index: usize) -> String {
        (self.from + Days::new(index as u64))
            .format("%b %-d")
            .to_string()
    }

    fn publish(&self, view: &WebsitesWindow) {
        let busiest = self
            .daily
            .iter()
            .enumerate()
            .rev()
            .max_by_key(|(_, day)| day.attempts)
            .filter(|(_, day)| day.attempts > 0);
        let (day, hint) = busiest
            .map(|(i, day)| {
                (
                    self.date_label(i),
                    format!("{} blocked attempts", day.attempts),
                )
            })
            .unwrap_or_else(|| ("—".to_string(), String::new()));
        publish_rows(
            view.get_statistics_totals(),
            |rows| view.set_statistics_totals(rows),
            vec![
                stat("Blocked attempts", self.total.attempts, ""),
                stat("Time recorded", duration(self.total.seconds), ""),
                stat("Sites and apps", self.targets.len(), ""),
                stat("Busiest day", day, &hint),
            ],
        );

        view.set_dashboard_target_count(self.targets.len() as i32);
        publish_rows(
            view.get_dashboard_targets(),
            |rows| view.set_dashboard_targets(rows),
            self.targets
                .iter()
                .map(|target| target.name.as_str().into())
                .collect(),
        );
    }

    fn publish_chart(&self, view: &WebsitesWindow, mode: i32, index: Option<usize>, time: bool) {
        view.set_dashboard_target_index(index.map_or(-1, |index| index as i32));
        let days = self.daily.len();
        let mut series = Vec::new();
        let mut detailed_time = Vec::new();
        let mut summary = String::new();
        if mode == 1 {
            if let Some(target) = index.map(|index| &self.targets[index]) {
                let points = target_points(target, days, time);
                let total = if time {
                    target.total.seconds
                } else {
                    target.total.attempts
                };
                let all = if time {
                    self.total.seconds
                } else {
                    self.total.attempts
                };
                let peak = points.iter().copied().max().unwrap_or_default();
                let share = if all > 0 {
                    (100.0 * total as f64 / all as f64).round() as u64
                } else {
                    0
                };
                summary = if time {
                    format!(
                        "{} recorded  ·  {share}% share  ·  {} daily peak",
                        duration(total),
                        duration(peak)
                    )
                } else {
                    format!(
                        "{total} blocked  ·  {} recorded  ·  {share}% share  ·  {peak} daily peak",
                        duration(target.total.seconds)
                    )
                };
                series.push((target.name.as_str(), total, SERIES_COLORS[0], points));
            }
        } else if mode == 2 {
            for (index, target) in self.targets.iter().take(SERIES_COLORS.len()).enumerate() {
                series.push((
                    target.name.as_str(),
                    target.total.attempts,
                    SERIES_COLORS[index],
                    target_points(target, days, false),
                ));
                detailed_time.push(target_points(target, days, true));
            }
            let rest = self.targets.get(SERIES_COLORS.len()..).unwrap_or_default();
            if !rest.is_empty() {
                let mut values = vec![0u64; days];
                let mut seconds = vec![0u64; days];
                for target in rest {
                    for (&day, counts) in &target.daily {
                        values[day] = values[day].saturating_add(counts.attempts);
                        seconds[day] = seconds[day].saturating_add(counts.seconds);
                    }
                }
                let sum = values.iter().copied().fold(0u64, u64::saturating_add);
                series.push(("Other", sum, 0xffa9a9bd, values));
                detailed_time.push(seconds);
            }
        }
        let peak = if mode == 0 {
            self.daily.iter().map(|day| day.attempts).max()
        } else {
            series
                .iter()
                .flat_map(|(_, _, _, values)| values.iter().copied())
                .max()
        }
        .unwrap_or(0);
        let quantum = if time && peak >= 3600 {
            900
        } else if time && peak >= 60 {
            15
        } else {
            1
        };
        let step = peak.div_ceil(4 * quantum).max(1).saturating_mul(quantum);
        let scale = step.saturating_mul(4);
        publish_rows(
            view.get_dashboard_axis(),
            |rows| view.set_dashboard_axis(rows),
            (0..=4)
                .rev()
                .map(|i| {
                    let value = step.saturating_mul(i);
                    if time {
                        duration(value).into()
                    } else {
                        value.to_string().into()
                    }
                })
                .collect(),
        );
        view.set_dashboard_chart_summary(summary.into());
        publish_rows(
            view.get_dashboard_days(),
            |rows| view.set_dashboard_days(rows),
            (0..days)
                .map(|i| ChartDay {
                    label: self.date_label(i).into(),
                    height: self.daily[i].attempts as f32 / scale as f32,
                    detail: if mode == 0 {
                        format!("{} blocked", self.daily[i].attempts).into()
                    } else {
                        series
                            .iter()
                            .enumerate()
                            .map(|(index, (name, _, _, values))| {
                                if time {
                                    format!("{name}: {}", duration(values[i]))
                                } else if mode == 2 {
                                    format!(
                                        "{name}: {}, {}",
                                        values[i],
                                        duration(detailed_time[index][i])
                                    )
                                } else {
                                    format!("{name}: {}", values[i])
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("  ·  ")
                            .into()
                    },
                })
                .collect(),
        );
        publish_rows(
            view.get_dashboard_lines(),
            |rows| view.set_dashboard_lines(rows),
            series
                .into_iter()
                .enumerate()
                .map(|(index, (name, total, color, values))| ChartLine {
                    label: format!(
                        "{name}  {}",
                        if time {
                            duration(total)
                        } else if mode == 2 {
                            let seconds = detailed_time[index]
                                .iter()
                                .copied()
                                .fold(0u64, u64::saturating_add);
                            format!("{total} · {}", duration(seconds))
                        } else {
                            total.to_string()
                        }
                    )
                    .into(),
                    tint: Color::from_argb_encoded(color),
                    commands: path(&values, scale, false).into(),
                    area: if mode == 1 {
                        path(&values, scale, true).into()
                    } else {
                        Default::default()
                    },
                })
                .collect(),
        );
    }
}

fn target_points(target: &Target, days: usize, time: bool) -> Vec<u64> {
    (0..days)
        .map(|day| {
            target.daily.get(&day).map_or(0, |counts| {
                if time {
                    counts.seconds
                } else {
                    counts.attempts
                }
            })
        })
        .collect()
}

fn path(values: &[u64], scale: u64, area: bool) -> String {
    let mut path = String::new();
    let mut first = 0.0;
    let mut last = 0.0;
    for (index, value) in values.iter().enumerate() {
        let x = 1000.0 * (index as f64 + 0.5) / values.len() as f64;
        let y = 200.0 * (1.0 - *value as f64 / scale as f64);
        if index == 0 {
            first = x;
            write!(
                path,
                "M {:.2} {y:.2} ",
                if values.len() == 1 { x - 2.0 } else { x }
            )
            .unwrap();
        }
        if index > 0 || values.len() == 1 {
            write!(
                path,
                "L {:.2} {y:.2} ",
                if values.len() == 1 { x + 2.0 } else { x }
            )
            .unwrap();
        }
        last = x;
    }
    if area {
        write!(path, "L {last:.2} 200 L {first:.2} 200 Z").unwrap();
    }
    path
}

// Slint strokes dashes in logical pixels after scaling the viewbox.
pub(super) fn chart_path_length(commands: &str, width: f32, height: f32) -> f32 {
    let mut values = commands
        .split_ascii_whitespace()
        .filter_map(|part| part.parse::<f32>().ok());
    let mut position: Option<(f32, f32)> = None;
    let mut length = 0.0;
    while let (Some(x), Some(y)) = (values.next(), values.next()) {
        let point = (x * width / 1000.0, y * height / 200.0);
        if let Some((x, y)) = position {
            length += (point.0 - x).hypot(point.1 - y);
        }
        position = Some(point);
    }
    length
}

#[cfg(test)]
mod tests {
    use super::duration;

    #[test]
    fn duration_formats_exact_seconds_across_unit_boundaries() {
        for (seconds, expected) in [
            (0, "0s"),
            (35, "35s"),
            (95, "1m 35s"),
            (1800, "30m"),
            (45, "45s"),
            (60, "1m"),
            (90, "1m 30s"),
            (300, "5m"),
            (3600, "1h"),
            (5400, "1h 30m"),
            (9000, "2h 30m"),
            (90000, "25h"),
        ] {
            assert_eq!(duration(seconds), expected);
        }
    }
}
