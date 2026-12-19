//! Dashboard snapshots and adapters for the existing statistics and focus commands.
use super::{labels, model};
use crate::platform::{
    slint_backend::{Backend, Request, execute},
    slint_websites::{ChartDay, ChartLine, DashboardRank, DashboardStat, WebsitesWindow},
};
use chrono::{Days, Local, NaiveDate};
use focuser_app::{Command, CommandResult};
use focuser_common::{
    pomodoro::{PomodoroConfig, PomodoroPhase, presets},
    types::{BlockList, EntityId, UsageStat},
};
use slint::Color;
use std::{collections::BTreeMap, fmt::Write};

const RANGE_DAYS: [u64; 4] = [1, 7, 30, 90];
const SERIES_COLORS: [u32; 6] = [
    0xffa78bfa, 0xff38bdf8, 0xff2dd4bf, 0xfffbbf24, 0xfff472b6, 0xff818cf8,
];
const TOP_LIMIT: usize = 10;

#[derive(Default)]
pub(super) struct Dashboard {
    stats: Option<Statistics>,
    focus_lists: Vec<(EntityId, String)>,
    selected_list: Option<EntityId>,
}

fn duration(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60 + u64::from(seconds % 60 >= 30);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes}m"),
        (hours, 0) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h {minutes}m"),
    }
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
    pub(super) fn overview(
        &mut self,
        view: &WebsitesWindow,
        state: &Backend,
    ) -> anyhow::Result<()> {
        let CommandResult::BlockLists(lists) = execute(state, Command::ListBlockLists)? else {
            anyhow::bail!("Unexpected block list response.");
        };
        let CommandResult::ProtectionStatus(locks) = execute(state, Command::GetProtectionStatus)?
        else {
            anyhow::bail!("Unexpected protection response.");
        };
        let from = Local::now().date_naive();
        let CommandResult::Stats(rows) = execute(state, Command::GetStats { from, to: from })?
        else {
            anyhow::bail!("Unexpected statistics response.");
        };
        let enabled = lists.iter().filter(|list| list.enabled).count();
        let rules = lists
            .iter()
            .filter(|list| list.enabled)
            .map(|list| list.websites.len() + list.applications.len())
            .sum::<usize>();
        let soonest = locks.iter().filter_map(|lock| lock.remaining_seconds).min();
        let lock_hint = match soonest {
            Some(seconds) => format!("Next unlock in {}", duration(seconds)),
            None if !locks.is_empty() => "Until unlocked".to_string(),
            None => "No lists locked".to_string(),
        };

        let attempts = rows.iter().map(|row| row.blocked_attempts).sum::<u64>();
        view.set_overview_stats(model(vec![
            stat(
                "Blocked today",
                attempts,
                if attempts == 0 {
                    "No attempts recorded yet"
                } else {
                    "Attempts across sites and apps"
                },
            ),
            stat("Lists enabled", format!("{enabled} / {}", lists.len()), ""),
            stat("Rules in force", rules, "Website and application rules"),
            stat("Protected", locks.len(), &lock_hint),
        ]));
        view.set_dashboard_enabled_share(if lists.is_empty() {
            0.0
        } else {
            enabled as f32 / lists.len() as f32
        });
        view.set_dashboard_has_lists(!lists.is_empty());
        view.set_dashboard_has_locks(!locks.is_empty());
        self.publish_focus_lists(view, lists);
        Ok(())
    }

    fn publish_focus_lists(&mut self, view: &WebsitesWindow, lists: Vec<BlockList>) {
        let next: Vec<_> = lists.into_iter().map(|list| (list.id, list.name)).collect();
        if self.focus_lists == next {
            return;
        }
        self.focus_lists = next;
        let selected = self
            .focus_lists
            .iter()
            .position(|(id, _)| Some(*id) == self.selected_list)
            .unwrap_or(0);
        self.select_list(selected as i32);
        view.set_dashboard_focus_lists(labels(
            self.focus_lists.iter().map(|(_, name)| name.as_str()),
        ));
        view.set_dashboard_focus_list(if self.selected_list.is_some() {
            selected as i32
        } else {
            -1
        });
    }

    pub(super) fn select_list(&mut self, index: i32) {
        self.selected_list = self.focus_lists.get(index as usize).map(|(id, _)| *id);
    }

    pub(super) fn live(view: &WebsitesWindow, state: &Backend) {
        let now = Local::now();
        let grants: Result<Vec<(String, i64)>, _> = state.call(Request::OverrideGrants);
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

        match execute(state, Command::PomodoroStatus) {
            Ok(CommandResult::PomodoroStatus(status)) => {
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
                    view.set_dashboard_focus_time(countdown(status.remaining_secs.into()).into());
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
            _ => view.set_dashboard_focus_available(false),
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
        &self,
        view: &WebsitesWindow,
        state: &Backend,
        action: i32,
    ) -> anyhow::Result<()> {
        let command = match action {
            0 => {
                let block_list_id = self
                    .selected_list
                    .ok_or_else(|| anyhow::anyhow!("Choose a block list."))?;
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

    pub(super) fn statistics(
        &mut self,
        view: &WebsitesWindow,
        state: &Backend,
    ) -> anyhow::Result<()> {
        let to = Local::now().date_naive();
        let span = RANGE_DAYS[view.get_dashboard_range().clamp(0, 3) as usize];
        let from = to - Days::new(span - 1);
        let CommandResult::Stats(rows) = execute(state, Command::GetStats { from, to })? else {
            anyhow::bail!("Unexpected statistics response.");
        };
        if self
            .stats
            .as_ref()
            .is_some_and(|current| current.matches(from, to, &rows))
        {
            return Ok(());
        }
        let stats = Statistics::new(from, to, rows);
        stats.publish(view);
        self.stats = Some(stats);
        self.publish_chart(view);
        Ok(())
    }

    pub(super) fn choose_target(&self, view: &WebsitesWindow, index: i32) {
        if let Some(target) = self
            .stats
            .as_ref()
            .and_then(|stats| stats.targets.get(index as usize))
        {
            view.set_dashboard_target(target.name.as_str().into());
        }
        self.publish_chart(view);
    }

    pub(super) fn publish_chart(&self, view: &WebsitesWindow) {
        if let Some(stats) = &self.stats {
            stats.publish_chart(view);
        }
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
    rows: Vec<UsageStat>,
    daily: Vec<Counts>,
    targets: Vec<Target>,
    total: Counts,
}

impl Statistics {
    fn new(from: NaiveDate, to: NaiveDate, rows: Vec<UsageStat>) -> Self {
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
        view.set_statistics_totals(model(vec![
            stat("Blocked attempts", self.total.attempts, ""),
            stat("Time recorded", duration(self.total.seconds), ""),
            stat("Sites and apps", self.targets.len(), ""),
            stat("Busiest day", day, &hint),
        ]));
        let top = self
            .targets
            .first()
            .map_or(1, |target| target.total.attempts.max(1));
        view.set_dashboard_ranked(model(
            self.targets
                .iter()
                .take(TOP_LIMIT)
                .enumerate()
                .map(|(index, target)| DashboardRank {
                    rank: (index + 1).to_string().into(),
                    name: target.name.as_str().into(),
                    attempts: target.total.attempts.to_string().into(),
                    time: duration(target.total.seconds).into(),
                    share: target.total.attempts as f32 / top as f32,
                })
                .collect(),
        ));
        view.set_dashboard_target_count(self.targets.len() as i32);
        view.set_dashboard_targets(labels(
            self.targets.iter().map(|target| target.name.as_str()),
        ));
    }

    fn publish_chart(&self, view: &WebsitesWindow) {
        let mode = view.get_dashboard_chart();
        let picked = view.get_dashboard_target();
        let selected = self.targets.iter().position(|target| picked == target.name);
        let index = selected.or_else(|| (!self.targets.is_empty()).then_some(0));
        view.set_dashboard_target_index(index.map_or(-1, |index| index as i32));
        let days = self.daily.len();
        let mut series = Vec::new();
        let mut summary = String::new();
        if mode == 1 {
            if let Some(target) = index.map(|index| &self.targets[index]) {
                let points = target_points(target, days);
                let share = if self.total.attempts > 0 {
                    (100.0 * target.total.attempts as f64 / self.total.attempts as f64).round()
                        as u64
                } else {
                    0
                };
                summary = format!(
                    "{} blocked  ·  {} recorded  ·  {share}% share  ·  {} daily peak",
                    target.total.attempts,
                    duration(target.total.seconds),
                    points.iter().max().unwrap()
                );
                series.push((
                    target.name.as_str(),
                    target.total.attempts,
                    SERIES_COLORS[0],
                    points,
                ));
            }
        } else if mode == 2 {
            for (index, target) in self.targets.iter().take(SERIES_COLORS.len()).enumerate() {
                series.push((
                    target.name.as_str(),
                    target.total.attempts,
                    SERIES_COLORS[index],
                    target_points(target, days),
                ));
            }
            let rest = self.targets.get(SERIES_COLORS.len()..).unwrap_or_default();
            if !rest.is_empty() {
                let mut values = vec![0u64; days];
                for target in rest {
                    for (&day, counts) in &target.daily {
                        values[day] = values[day].saturating_add(counts.attempts);
                    }
                }
                let sum = values.iter().copied().fold(0u64, u64::saturating_add);
                series.push(("Other", sum, 0xffa9a9bd, values));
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
        let step = peak.div_ceil(4).max(1);
        let scale = step.saturating_mul(4);
        view.set_dashboard_axis(labels(
            (0..=4)
                .rev()
                .map(|i| step.saturating_mul(i).to_string())
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str),
        ));
        view.set_dashboard_chart_summary(summary.into());
        view.set_dashboard_days(model(
            (0..days)
                .map(|i| ChartDay {
                    label: self.date_label(i).into(),
                    height: self.daily[i].attempts as f32 / scale as f32,
                    detail: if mode == 0 {
                        format!("{} blocked", self.daily[i].attempts).into()
                    } else {
                        series
                            .iter()
                            .map(|(name, _, _, values)| format!("{name}: {}", values[i]))
                            .collect::<Vec<_>>()
                            .join("  ·  ")
                            .into()
                    },
                })
                .collect(),
        ));
        view.set_dashboard_lines(model(
            series
                .into_iter()
                .map(|(name, total, color, values)| ChartLine {
                    label: format!("{name}  {total}").into(),
                    tint: Color::from_argb_encoded(color),
                    commands: path(&values, scale, false).into(),
                    area: if mode == 1 {
                        path(&values, scale, true).into()
                    } else {
                        Default::default()
                    },
                })
                .collect(),
        ));
    }
}

fn target_points(target: &Target, days: usize) -> Vec<u64> {
    (0..days)
        .map(|day| target.daily.get(&day).map_or(0, |counts| counts.attempts))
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
