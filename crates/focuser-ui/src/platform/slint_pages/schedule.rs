//! The Schedule page edits whole-hour cells while retaining stored minute and second boundaries.
use chrono::{NaiveTime, Timelike, Weekday};
use focuser_common::types::{BlockList, EntityId, TimeSlot};
use std::ops::Range;

const DAYS: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];
pub(super) const HOURS: usize = 24;
pub(super) const WEEK: usize = DAYS.len() * HOURS;
const SECOND: u64 = 1_000_000_000;
const HOUR: u64 = 3600 * SECOND;
const DAY: u64 = HOURS as u64 * HOUR;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Week([Vec<Range<u64>>; 7]);

impl Week {
    fn from_slots(slots: &[TimeSlot]) -> Self {
        let mut week = Self::default();
        for slot in slots {
            let day = slot.day.num_days_from_monday() as usize;
            let start = nanos(slot.start);
            let end = nanos(slot.end);
            if start < end {
                week.0[day].push(start..end);
            } else if start > end || start == 0 {
                week.0[day].push(start..DAY);
                if end > 0 {
                    week.0[(day + 1) % DAYS.len()].push(0..end);
                }
            }
        }
        for ranges in &mut week.0 {
            merge(ranges);
        }
        week
    }

    /// Retain original records wherever the draft still covers them, including
    /// overnight intervals that cross a local time-zone transition.
    fn edited_slots(&self, original: &[TimeSlot]) -> Vec<TimeSlot> {
        let mut kept = Vec::new();
        let mut remainder = self.clone();
        for slot in original {
            let span = Self::from_slots(std::slice::from_ref(slot));
            if span.total() > 0
                && span.0.iter().zip(&self.0).all(|(parts, draft)| {
                    parts.iter().all(|part| {
                        draft
                            .iter()
                            .any(|range| range.start <= part.start && range.end >= part.end)
                    })
                })
            {
                kept.push(slot.clone());
                for (day, parts) in span.0.iter().enumerate() {
                    for part in parts {
                        remove_range(&mut remainder.0[day], part.start, part.end);
                    }
                }
            }
        }
        kept.extend(remainder.slots());
        kept.sort_by_key(|slot| (slot.day.num_days_from_monday(), slot.start));
        kept
    }

    fn slots(&self) -> Vec<TimeSlot> {
        DAYS.into_iter()
            .zip(&self.0)
            .flat_map(|(day, ranges)| {
                ranges
                    .iter()
                    .map(move |range| TimeSlot::new(day, time(range.start), time(range.end)))
            })
            .collect()
    }

    pub(super) fn cell(&self, index: usize) -> impl Iterator<Item = Range<u64>> + '_ {
        let start = (index % HOURS) as u64 * HOUR;
        self.0[index / HOURS].iter().filter_map(move |range| {
            let from = range.start.max(start);
            let to = range.end.min(start + HOUR);
            (from < to).then(|| from - start..to - start)
        })
    }

    pub(super) fn has_cell(&self, index: usize) -> bool {
        self.cell(index).next().is_some()
    }

    pub(super) fn set_cell(&mut self, index: usize, on: bool) {
        let start = (index % HOURS) as u64 * HOUR;
        let end = start + HOUR;
        let ranges = &mut self.0[index / HOURS];
        if on {
            ranges.push(start..end);
            merge(ranges);
        } else {
            remove_range(ranges, start, end);
        }
    }

    pub(super) fn toggle(&mut self, indices: impl Iterator<Item = usize> + Clone) {
        let fill = !indices.clone().all(|index| {
            self.cell(index)
                .next()
                .is_some_and(|part| part == (0..HOUR))
        });
        for index in indices {
            self.set_cell(index, fill);
        }
    }

    pub(super) fn preset(preset: i32) -> Self {
        let mut week = Self::default();
        for (day, ranges) in week.0.iter_mut().enumerate() {
            let hours = match preset {
                0 if day < 5 => 9..17,
                1 => 18..24,
                2 if day >= 5 => 0..24,
                3 => 0..24,
                _ => continue,
            };
            ranges.push(hours.start * HOUR..hours.end * HOUR);
        }
        week
    }

    pub(super) fn total(&self) -> u64 {
        (0..DAYS.len()).map(|day| self.day_total(day)).sum()
    }

    pub(super) fn day_total(&self, day: usize) -> u64 {
        self.0[day]
            .iter()
            .map(|range| range.end - range.start)
            .sum()
    }

    pub(super) fn describe_day(&self, day: usize) -> String {
        match self.0[day].as_slice() {
            [] => "Off".into(),
            [all] if all == &(0..DAY) => "All day".into(),
            ranges => ranges
                .iter()
                .map(|range| format!("{}–{}", clock(range.start), clock(range.end)))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

#[derive(Default)]
pub(super) struct Draft {
    source: Option<(EntityId, Option<EntityId>)>,
    saved: Week,
    pub(super) week: Week,
    pub(super) always: bool,
    pub(super) paint: Option<(bool, usize)>,
}

impl Draft {
    pub(super) fn sync(&mut self, list: Option<&BlockList>, open_grid: bool) {
        let source = list.map(|list| (list.id, list.schedule.as_ref().map(|schedule| schedule.id)));
        if self.source != source || open_grid {
            self.source = source;
            let schedule = list.and_then(|list| list.schedule.as_ref());
            self.saved = schedule.map_or_else(Week::default, |s| Week::from_slots(&s.time_slots));
            self.week = self.saved.clone();
            self.always = schedule.is_none() && !open_grid;
            self.paint = None;
        }
    }

    pub(super) fn dirty(&self) -> bool {
        self.source.is_some_and(|(_, schedule)| {
            self.always != schedule.is_none() || (!self.always && self.week != self.saved)
        })
    }

    pub(super) fn start_paint(&mut self, index: usize) {
        let fill = !self.week.has_cell(index);
        self.week.set_cell(index, fill);
        self.paint = Some((fill, index));
    }

    pub(super) fn paint_to(&mut self, index: usize) -> bool {
        let Some((fill, previous)) = self.paint else {
            return false;
        };
        if index == previous {
            return false;
        }
        // Apply each crossed cell when the OS coalesces pointer moves.
        let (x, y) = ((previous % HOURS) as i32, (previous / HOURS) as i32);
        let dx = (index % HOURS) as i32 - x;
        let dy = (index / HOURS) as i32 - y;
        let steps = dx.abs().max(dy.abs());
        for step in 1..=steps {
            let col = x + (dx * step + dx.signum() * (steps / 2)) / steps;
            let row = y + (dy * step + dy.signum() * (steps / 2)) / steps;
            self.week
                .set_cell(row as usize * HOURS + col as usize, fill);
        }
        self.paint = Some((fill, index));
        true
    }
}

pub(super) fn day_name(day: usize) -> &'static str {
    ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][day]
}

pub(super) fn hour_label(hour: usize) -> String {
    clock(hour as u64 * HOUR)
}

pub(super) fn fraction(nanos: u64) -> f32 {
    nanos as f32 / HOUR as f32
}

pub(super) fn duration(nanos: u64) -> String {
    let secs = nanos.div_ceil(SECOND);
    let (hours, mins, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (hours, mins, seconds) {
        (h, 0, 0) => format!("{h}h"),
        (0, m, 0) => format!("{m}m"),
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

fn remove_range(ranges: &mut Vec<Range<u64>>, start: u64, end: u64) {
    let mut right = None;
    ranges.retain_mut(|range| {
        if range.start >= end || range.end <= start {
            return true;
        }
        if range.start < start {
            if range.end > end {
                right = Some(end..range.end);
            }
            range.end = start;
            true
        } else {
            range.start = end;
            range.start < range.end
        }
    });
    if let Some(right) = right {
        ranges.push(right);
        merge(ranges);
    }
}

fn merge(ranges: &mut Vec<Range<u64>>) {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut write = 0;
    for read in 0..ranges.len() {
        if write > 0 && ranges[read].start <= ranges[write - 1].end {
            ranges[write - 1].end = ranges[write - 1].end.max(ranges[read].end);
        } else {
            ranges[write] = ranges[read].clone();
            write += 1;
        }
    }
    ranges.truncate(write);
}

fn nanos(time: NaiveTime) -> u64 {
    u64::from(time.num_seconds_from_midnight()) * SECOND + u64::from(time.nanosecond())
}

fn time(nanos: u64) -> NaiveTime {
    NaiveTime::from_num_seconds_from_midnight_opt(
        (nanos % DAY / SECOND) as u32,
        (nanos % SECOND) as u32,
    )
    .unwrap_or(NaiveTime::MIN)
}

fn clock(nanos: u64) -> String {
    let time = time(nanos);
    let hour = (time.hour() + 11) % 12 + 1;
    let suffix = if time.hour() < 12 { "am" } else { "pm" };
    if time.second() != 0 || time.nanosecond() != 0 {
        format!("{hour}:{}{suffix}", time.format("%M:%S%.f"))
    } else if time.minute() != 0 {
        format!("{hour}:{:02}{suffix}", time.minute())
    } else {
        format!("{hour}{suffix}")
    }
}

use super::super::{ScheduleCell, ScheduleDay, ScheduleSpan, WebsitesWindow};
use super::{Page, feedback, model};
use focuser_app::{Command, CommandResult, command::LockSetup, execute};
use focuser_common::types::{Lock, ScheduledLockState};
use slint::{Model, VecModel};

pub(super) fn cell_index(index: i32) -> Option<usize> {
    (0..WEEK as i32).contains(&index).then_some(index as usize)
}

pub(super) fn ending_hours(list: &BlockList) -> bool {
    list.schedule.as_ref().is_some_and(|schedule| {
        let total = Week::from_slots(&schedule.time_slots).total();
        schedule.enabled && total > 0 && total < DAY * 7
    })
}

impl Page {
    pub(super) fn selected_list(&self) -> Option<&BlockList> {
        self.lists
            .iter()
            .find(|list| Some(list.id) == self.selected)
    }

    pub(super) fn refresh_schedule(&mut self, view: &WebsitesWindow) {
        if view.get_page() != 2 {
            return;
        }
        let list = self
            .lists
            .iter()
            .find(|list| Some(list.id) == self.selected);
        self.schedule.sync(list, false);
        self.publish_schedule_grid(view);
        let Some(list) = list else { return };
        view.set_schedule_locked(
            list.is_modification_protected() || self.focus_lock == Some(list.id),
        );
        view.set_schedule_ending_hours(ending_hours(list));
        view.set_schedule_lock_state(match list.scheduled_lock_state() {
            ScheduledLockState::Off => 0,
            ScheduledLockState::Inactive => 1,
            ScheduledLockState::Locked => 2,
            ScheduledLockState::UnlockedForEditing => 3,
        });
        let method = list
            .scheduled_protection
            .as_ref()
            .and_then(|p| p.lock.as_ref());
        view.set_schedule_lock_method(match method {
            Some(Lock::Password { .. }) => "Password".into(),
            Some(Lock::RandomText { length }) => {
                format!("Random text · {length} characters").into()
            }
            None => "No early unlock".into(),
        });
        view.set_schedule_can_unlock(list.effective_lock().is_some());
        view.set_schedule_allowance(
            list.shared_allowance
                .as_ref()
                .map_or(0, |config| config.minutes as i32),
        );
        view.set_schedule_allowance_status("".into());
        view.set_schedule_allowance_warning("".into());
        if list.shared_allowance.is_some() {
            if let Ok(CommandResult::SharedAllowanceStatus(statuses)) =
                execute(&self.state, Command::GetSharedAllowanceStatus)
                && let Some(status) = statuses
                    .iter()
                    .find(|status| status.block_list_id == list.id && status.active)
            {
                view.set_schedule_allowance_status(if status.remaining_secs == 0 {
                    "Used up".into()
                } else {
                    format!("{} min left", status.remaining_secs.div_ceil(60)).into()
                });
            }
            let mut warnings = Vec::new();
            if list.websites.iter().any(|rule| rule.enabled)
                && let Ok(CommandResult::BrowserStatus(browsers)) =
                    execute(&self.state, Command::GetBrowserStatus)
                && !browsers.iter().any(|browser| browser.extension_connected)
            {
                warnings.push("Connect a browser extension to use website allowances.");
            }
            if list.applications.iter().any(|rule| rule.enabled)
                && let Ok(CommandResult::BlockingHealth(health)) =
                    execute(&self.state, Command::GetBlockingHealth)
                && !health.app_usage_measurable
            {
                warnings.push("App usage cannot be measured on this desktop.");
            }
            view.set_schedule_allowance_warning(warnings.join("\n").into());
        }
    }

    pub(super) fn publish_schedule_grid(&self, view: &WebsitesWindow) {
        let draft = &self.schedule;
        let total = if draft.always {
            DAY * 7
        } else {
            draft.week.total()
        };
        view.set_schedule_always(draft.always);
        view.set_schedule_dirty(draft.dirty());
        view.set_schedule_empty(total == 0);
        view.set_schedule_total(duration(total).into());
        view.set_schedule_coverage((fraction(total) / WEEK as f32 * 100.0).round() as i32);
        view.set_schedule_days(model(
            (0..7)
                .map(|day| {
                    let total = if draft.always {
                        DAY
                    } else {
                        draft.week.day_total(day)
                    };
                    ScheduleDay {
                        name: day_name(day).into(),
                        count: if draft.always {
                            24
                        } else {
                            (day * HOURS..(day + 1) * HOURS)
                                .filter(|&index| draft.week.has_cell(index))
                                .count() as i32
                        },
                        duration: duration(total).into(),
                        hours: if draft.always {
                            "All day".into()
                        } else {
                            draft.week.describe_day(day).into()
                        },
                    }
                })
                .collect(),
        ));
        if draft.always {
            return;
        }
        let spans = |index| {
            draft.week.cell(index).map(|part| ScheduleSpan {
                offset: fraction(part.start),
                coverage: fraction(part.end - part.start),
            })
        };
        let new_cell = |index, parts: Vec<ScheduleSpan>| {
            let state = match parts.first() {
                None => "Off",
                Some(part) if part.coverage == 1.0 => "Blocking",
                _ => "Partially blocking",
            };
            ScheduleCell {
                on: !parts.is_empty(),
                parts: model(parts),
                label: format!(
                    "{} {}: {state}",
                    day_name(index / HOURS),
                    hour_label(index % HOURS)
                )
                .into(),
            }
        };
        let current = view.get_schedule_cells();
        if let Some(rows) = current.as_any().downcast_ref::<VecModel<ScheduleCell>>()
            && rows.row_count() == WEEK
        {
            for index in 0..WEEK {
                if rows
                    .row_data(index)
                    .is_none_or(|cell| cell.parts.iter().ne(spans(index)))
                {
                    rows.set_row_data(index, new_cell(index, spans(index).collect()));
                }
            }
        } else {
            view.set_schedule_cells(model(
                (0..WEEK)
                    .map(|index| new_cell(index, spans(index).collect()))
                    .collect(),
            ));
        }
    }

    pub(super) fn save_schedule(&mut self, view: &WebsitesWindow) {
        let Some((list_id, source)) = self.schedule.source else {
            return;
        };
        if !self.schedule.dirty() {
            return;
        }
        // Detect an edit made in the classic window since this draft was loaded.
        let Ok(CommandResult::BlockLists(lists)) = execute(&self.state, Command::ListBlockLists)
        else {
            feedback(
                view,
                "Could not verify the current schedule. Use Refresh and try again.",
                true,
            );
            return;
        };
        let Some(list) = lists.iter().find(|list| list.id == list_id) else {
            self.refresh(view);
            feedback(view, "This list no longer exists.", true);
            return;
        };
        if list.schedule.as_ref().map(|schedule| schedule.id) != source {
            self.refresh(view);
            feedback(
                view,
                "The saved schedule changed. Review the current hours before editing again.",
                true,
            );
            return;
        }
        let always = self.schedule.always;
        let total = self.schedule.week.total();
        if (list.scheduled_protection.is_some() || list.shared_allowance.is_some())
            && (always || total == 0 || total == DAY * 7)
        {
            view.set_schedule_notice(format!(
                "{} locks during its schedule or has a shared allowance. Both need a gap in the week. Leave a gap, or turn those off first.",
                list.name
            ).into());
            view.set_schedule_dialog(1);
            return;
        }
        self.apply(
            view,
            Command::UpdateSchedule {
                list_id,
                slots: if always {
                    Vec::new()
                } else {
                    let original = list
                        .schedule
                        .as_ref()
                        .map_or(&[][..], |schedule| &schedule.time_slots);
                    self.schedule.week.edited_slots(original)
                },
                always_active: always,
            },
            "",
        );
    }

    pub(super) fn close_schedule_dialog(&self, view: &WebsitesWindow) {
        view.set_schedule_dialog(0);
        view.set_schedule_notice("".into());
        view.set_schedule_challenge("".into());
        view.set_schedule_response("".into());
    }

    pub(super) fn setup_schedule_lock(&self, view: &WebsitesWindow) {
        let Some(list) = self.selected_list() else {
            return;
        };
        let (method, length) = match list.scheduled_protection.as_ref().map(|p| p.lock.as_ref()) {
            None => (0, 16),
            Some(Some(Lock::RandomText { length })) => (0, *length),
            Some(Some(Lock::Password { .. })) => (1, 16),
            Some(None) => (2, 16),
        };
        view.set_schedule_setup_method(method);
        view.set_schedule_setup_length(length.to_string().into());
        view.set_schedule_notice("".into());
        view.set_schedule_dialog(2);
    }

    pub(super) fn save_schedule_lock(
        &mut self,
        view: &WebsitesWindow,
        method: i32,
        length: &str,
        password: &str,
    ) {
        let Some(list_id) = self.selected else { return };
        let lock = match method {
            0 => {
                let Ok(length) = length.parse::<u32>() else {
                    view.set_schedule_notice("Enter a challenge length in characters.".into());
                    return;
                };
                Some(LockSetup::RandomText { length })
            }
            1 if !password.trim().is_empty() => Some(LockSetup::Password {
                password: password.into(),
            }),
            2 => None,
            _ => {
                view.set_schedule_notice("Choose a valid unlock method.".into());
                return;
            }
        };
        self.apply_schedule_dialog(
            view,
            Command::ConfigureScheduledProtection {
                list_id,
                enabled: true,
                lock,
            },
        );
    }

    pub(super) fn prepare_schedule_unlock(&self, view: &WebsitesWindow) {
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
        view.set_schedule_challenge(challenge.into());
        view.set_schedule_response("".into());
        view.set_schedule_notice("".into());
        view.set_schedule_dialog(3);
    }

    pub(super) fn type_schedule_challenge(&self, view: &WebsitesWindow, key: &str) {
        let (response, notice) = type_challenge(
            &view.get_schedule_challenge(),
            &view.get_schedule_response(),
            key,
        );
        view.set_schedule_notice(notice.into());
        view.set_schedule_response(response.into());
    }

    pub(super) fn apply_schedule_dialog(&mut self, view: &WebsitesWindow, command: Command) {
        match execute(&self.state, command) {
            Ok(_) => {
                self.close_schedule_dialog(view);
                self.refresh(view);
            }
            Err(error) => view.set_schedule_notice(error.to_string().into()),
        }
    }
}

pub(super) fn type_challenge(challenge: &str, response: &str, key: &str) -> (String, String) {
    let mut response = response.to_owned();
    if key.is_empty() {
        response.pop();
    } else if response.len() < challenge.len()
        && key.len() == 1
        && key.as_bytes()[0].is_ascii_alphanumeric()
    {
        response.push_str(key);
    }
    let mismatch = response
        .bytes()
        .zip(challenge.bytes())
        .position(|(typed, expected)| typed != expected);
    let notice = mismatch.map_or_else(String::new, |index| {
        format!("Mismatch at character {}.", index + 1)
    });
    (response, notice)
}
