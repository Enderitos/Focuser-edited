use chrono::{DateTime, Datelike, Duration, NaiveTime, TimeZone, Timelike, Utc};

use crate::types::{Schedule, TimeSlot};

impl Schedule {
    /// Check if the schedule is active right now (local time).
    pub fn is_active_now(&self) -> bool {
        self.active_period_at(crate::blocking_time::local_now())
            .is_some()
    }

    /// Whether the slots cover the whole week with no gap. That is simply
    /// "always on": there is no occurrence that starts, and none that ends.
    pub fn never_ends(&self) -> bool {
        self.active_period_at(crate::blocking_time::local_now())
            .is_some_and(|(_, end)| end == chrono::DateTime::<chrono::Utc>::MAX_UTC)
    }

    /// Maximal continuous weekly occurrence, merging adjacent/overlapping slots.
    /// Slots that wrap midnight belong to their starting day.
    pub fn active_period_at<T: chrono::TimeZone>(
        &self,
        now: chrono::DateTime<T>,
    ) -> Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)> {
        if !self.enabled || self.time_slots.is_empty() {
            return None;
        }
        let period = self.period_near(&now, 8)?;
        let day = now.date_naive();
        let zone = now.timezone();
        if period.0.with_timezone(&zone).date_naive() > day - Duration::days(8)
            && period.1.with_timezone(&zone).date_naive() < day + Duration::days(8)
        {
            return Some(period);
        }
        // A DST gap can swallow a scheduled break and join two weeks. A
        // long merged occurrence is continuous only if the civil week is.
        if self.covers_civil_week() {
            return Some((DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC));
        }
        self.period_near(&now, 16)
    }

    fn period_near<T: TimeZone>(
        &self,
        now: &DateTime<T>,
        radius: i64,
    ) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let tz = now.timezone();
        let boundary = |mut local: chrono::NaiveDateTime, end: bool| {
            // A nonexistent DST boundary advances to the first real local minute.
            loop {
                let result = tz.from_local_datetime(&local);
                if let Some(value) = if end {
                    result.latest()
                } else {
                    result.earliest()
                } {
                    break value.with_timezone(&Utc);
                }
                local += Duration::minutes(1);
            }
        };
        let mut periods = Vec::new();
        let first = now.date_naive() - Duration::days(radius);
        for slot in &self.time_slots {
            if slot.start == slot.end && slot.start != NaiveTime::MIN {
                continue;
            }
            // Visit only this weekday within the same inclusive search window.
            let offset = slot.day.days_since(first.weekday());
            for offset in (i64::from(offset)..=2 * radius).step_by(7) {
                let day = first + Duration::days(offset);
                let end_day = if slot.end <= slot.start {
                    day + Duration::days(1)
                } else {
                    day
                };
                periods.push((
                    boundary(day.and_time(slot.start), false),
                    boundary(end_day.and_time(slot.end), true),
                ));
            }
        }
        periods.sort_unstable();
        let now = now.with_timezone(&Utc);
        let mut periods = periods.into_iter();
        let (mut start, mut end) = periods.next()?;
        for (next_start, next_end) in periods {
            if next_start <= end {
                end = end.max(next_end);
            } else if end <= now {
                (start, end) = (next_start, next_end);
            } else {
                // All later periods start after this gap.
                break;
            }
        }
        (start <= now && now < end).then_some((start, end))
    }

    fn covers_civil_week(&self) -> bool {
        const DAY: i64 = 86_400 * 1_000_000_000;
        const WEEK: i64 = 7 * DAY;
        let nanos = |time: NaiveTime| {
            i64::from(time.num_seconds_from_midnight()) * 1_000_000_000
                + i64::from(time.nanosecond())
        };
        let mut spans = Vec::new();
        for slot in &self.time_slots {
            if slot.start == slot.end && slot.start != NaiveTime::MIN {
                continue;
            }
            let day = i64::from(slot.day.num_days_from_monday()) * DAY;
            let start = day + nanos(slot.start);
            let end = day + nanos(slot.end) + if slot.end <= slot.start { DAY } else { 0 };
            spans.push((start, end.min(WEEK)));
            if end > WEEK {
                spans.push((0, end - WEEK));
            }
        }
        spans.sort_unstable();
        let mut covered_until = 0;
        for (start, end) in spans {
            if start > covered_until {
                return false;
            }
            covered_until = covered_until.max(end);
        }
        covered_until >= WEEK
    }
}

impl TimeSlot {
    /// Create a new time slot.
    pub fn new(day: chrono::Weekday, start: NaiveTime, end: NaiveTime) -> Self {
        Self { day, start, end }
    }

    /// Check if a time falls within this slot.
    pub fn contains_time(&self, time: NaiveTime) -> bool {
        // The schedule grid encodes a full day as midnight to midnight.
        if self.start == NaiveTime::MIN && self.end == NaiveTime::MIN {
            return true;
        }
        if self.start <= self.end {
            // Normal range: e.g., 09:00 - 17:00
            time >= self.start && time < self.end
        } else {
            // Wraps midnight: e.g., 22:00 - 06:00
            time >= self.start || time < self.end
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveTime;

    #[test]
    fn test_time_slot_normal_range() {
        let slot = TimeSlot::new(
            chrono::Weekday::Mon,
            NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
        );
        assert!(slot.contains_time(NaiveTime::from_hms_opt(12, 0, 0).unwrap()));
        assert!(!slot.contains_time(NaiveTime::from_hms_opt(18, 0, 0).unwrap()));
        assert!(!slot.contains_time(NaiveTime::from_hms_opt(8, 0, 0).unwrap()));
    }

    #[test]
    fn test_time_slot_midnight_wrap() {
        let slot = TimeSlot::new(
            chrono::Weekday::Fri,
            NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
            NaiveTime::from_hms_opt(6, 0, 0).unwrap(),
        );
        assert!(slot.contains_time(NaiveTime::from_hms_opt(23, 0, 0).unwrap()));
        assert!(slot.contains_time(NaiveTime::from_hms_opt(3, 0, 0).unwrap()));
        assert!(!slot.contains_time(NaiveTime::from_hms_opt(12, 0, 0).unwrap()));
    }
}

#[cfg(test)]
mod protection_tests {
    use super::*;
    use crate::types::{BlockList, ScheduledProtection, new_id};
    use chrono::{TimeZone, Utc, Weekday};

    fn at(day: u32, hour: u32) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, day, hour, 0, 0).unwrap()
    }

    fn list() -> BlockList {
        let mut list = BlockList::new("Weekly");
        list.schedule = Some(Schedule {
            id: new_id(),
            name: "Weekly".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                Weekday::Mon,
                NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
            )],
        });
        list
    }

    // Fixed 2026 Eastern transition fixture for the spring gap and fall fold.
    #[derive(Clone, Copy)]
    struct Eastern2026;

    impl TimeZone for Eastern2026 {
        type Offset = chrono::FixedOffset;

        fn from_offset(_: &Self::Offset) -> Self {
            Self
        }

        fn offset_from_local_date(
            &self,
            date: &chrono::NaiveDate,
        ) -> chrono::MappedLocalTime<Self::Offset> {
            self.offset_from_local_datetime(&date.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_date(&self, date: &chrono::NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&date.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::MappedLocalTime<Self::Offset> {
            use chrono::LocalResult::{Ambiguous, None, Single};
            let daylight = chrono::FixedOffset::west_opt(4 * 3600).unwrap();
            let standard = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
            if local.date() == civil(3, 8, 0, 0).date() && local.hour() == 2 {
                None
            } else if local.date() == civil(11, 1, 0, 0).date() && local.hour() == 1 {
                Ambiguous(daylight, standard)
            } else if (civil(3, 8, 3, 0)..civil(11, 1, 2, 0)).contains(local) {
                Single(daylight)
            } else {
                Single(standard)
            }
        }

        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> Self::Offset {
            let hours = if (civil(3, 8, 7, 0)..civil(11, 1, 6, 0)).contains(utc) {
                4
            } else {
                5
            };
            chrono::FixedOffset::west_opt(hours * 3600).unwrap()
        }
    }

    fn civil(month: u32, day: u32, hour: u32, minute: u32) -> chrono::NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, month, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    #[test]
    fn dst_gap_can_join_two_weeks_without_making_a_schedule_continuous() {
        let mut schedule = list().schedule.unwrap();
        schedule.time_slots = every_hour();
        schedule.time_slots.pop();
        schedule.time_slots.extend([
            TimeSlot::new(Weekday::Sun, NaiveTime::MIN, civil(3, 8, 2, 15).time()),
            TimeSlot::new(Weekday::Sun, civil(3, 8, 2, 45).time(), NaiveTime::MIN),
        ]);
        let expected = Some((civil(3, 1, 7, 45).and_utc(), civil(3, 15, 6, 15).and_utc()));
        for (day, hour) in [(2, 12), (8, 7), (14, 12)] {
            assert_eq!(
                schedule.active_period_at(Eastern2026.from_utc_datetime(&civil(3, day, hour, 0))),
                expected
            );
        }
        assert!(
            schedule
                .active_period_at(Eastern2026.from_utc_datetime(&civil(3, 15, 6, 15)))
                .is_none()
        );
    }

    #[test]
    fn repeated_hour_stays_active_from_first_start_to_last_end() {
        let mut schedule = list().schedule.unwrap();
        schedule.time_slots = vec![TimeSlot::new(
            Weekday::Sun,
            civil(11, 1, 1, 15).time(),
            civil(11, 1, 1, 45).time(),
        )];
        let local = |hour, minute| Eastern2026.from_utc_datetime(&civil(11, 1, hour, minute));
        assert!(schedule.active_period_at(local(5, 14)).is_none());
        let expected = Some((civil(11, 1, 5, 15).and_utc(), civil(11, 1, 6, 45).and_utc()));
        assert_eq!(schedule.active_period_at(local(5, 15)), expected);
        assert_eq!(schedule.active_period_at(local(6, 15)), expected);
        assert!(schedule.active_period_at(local(6, 45)).is_none());
    }

    #[test]
    fn changing_timezone_recalculates_the_weekend_and_protection_end() {
        let mut list = list();
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        list.schedule_unlocked_until = list.scheduled_protection_at(at(21, 13)).unwrap().expires_at;
        let west = chrono::FixedOffset::west_opt(3 * 3600).unwrap();
        assert!(list.scheduled_protection_at(at(21, 13)).is_none());
        let shifted = list
            .scheduled_protection_at(at(21, 13).with_timezone(&west))
            .unwrap();
        assert_eq!(shifted.expires_at, Some(at(21, 20)));

        list.schedule.as_mut().unwrap().time_slots =
            vec![TimeSlot::new(Weekday::Sat, NaiveTime::MIN, NaiveTime::MIN)];
        assert!(list.occurrence_at(at(26, 1)).is_some());
        assert!(list.occurrence_at(at(26, 1).with_timezone(&west)).is_none());
    }

    #[test]
    fn scheduled_state_tracks_off_inactive_locked_and_occurrence_bypass() {
        use crate::types::ScheduledLockState::*;
        let mut list = list();
        assert_eq!(list.scheduled_lock_state_at(at(21, 10)), Off);
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        assert_eq!(list.scheduled_lock_state_at(at(21, 8)), Inactive);
        assert_eq!(list.scheduled_lock_state_at(at(21, 10)), Locked);
        list.schedule_unlocked_until = Some(at(21, 17));
        assert_eq!(list.scheduled_lock_state_at(at(21, 11)), UnlockedForEditing);
        assert_eq!(list.scheduled_lock_state_at(at(21, 17)), Inactive);
        assert_eq!(list.scheduled_lock_state_at(at(28, 10)), Locked);
    }

    #[test]
    fn opt_in_and_transitions() {
        let mut list = list();
        assert!(list.scheduled_protection_at(at(21, 10)).is_none());
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        assert!(list.scheduled_protection_at(at(21, 8)).is_none());
        assert!(list.scheduled_protection_at(at(21, 9)).is_some());
        assert!(list.scheduled_protection_at(at(21, 16)).is_some());
        assert!(list.scheduled_protection_at(at(21, 17)).is_none());
        assert!(list.scheduled_protection_at(at(28, 9)).is_some());
        list.enabled = false;
        assert!(list.scheduled_protection_at(at(28, 9)).is_none());
        list.enabled = true;
        assert!(list.scheduled_protection_at(at(28, 9)).is_some());
    }

    #[test]
    fn persisted_bypass_is_for_one_occurrence_only() {
        let mut list = list();
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        let window = list.scheduled_protection_at(at(21, 10)).unwrap();
        list.schedule_unlocked_until = window.expires_at;
        for hour in 10..17 {
            list.name = format!("Edit {hour}");
            let json = serde_json::to_string(&list).unwrap();
            list = serde_json::from_str(&json).unwrap();
            assert!(list.scheduled_protection_at(at(21, hour)).is_none());
        }
        assert!(list.scheduled_protection_at(at(21, 17)).is_none());
        assert!(list.scheduled_protection_at(at(28, 9)).is_some());
    }

    #[test]
    fn restart_and_legacy_json_defaults() {
        let mut list = list();
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        let mut json = serde_json::to_value(&list).unwrap();
        let restored: BlockList = serde_json::from_value(json.clone()).unwrap();
        assert!(restored.scheduled_protection_at(at(21, 10)).is_some());
        json.as_object_mut().unwrap().remove("scheduled_protection");
        json.as_object_mut()
            .unwrap()
            .remove("schedule_unlocked_until");
        let legacy: BlockList = serde_json::from_value(json).unwrap();
        assert!(legacy.scheduled_protection.is_none());
        assert!(legacy.schedule_unlocked_until.is_none());
        assert!(legacy.scheduled_protection_at(at(21, 10)).is_none());
    }

    #[test]
    fn overnight_adjacent_and_overlapping_slots_are_one_occurrence() {
        let mut schedule = list().schedule.unwrap();
        schedule.time_slots = vec![
            TimeSlot::new(
                Weekday::Mon,
                NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(6, 0, 0).unwrap(),
            ),
            TimeSlot::new(
                Weekday::Tue,
                NaiveTime::from_hms_opt(5, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(7, 0, 0).unwrap(),
            ),
            TimeSlot::new(
                Weekday::Tue,
                NaiveTime::from_hms_opt(7, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            ),
        ];
        assert!(schedule.active_period_at(at(21, 3)).is_none());
        assert_eq!(
            schedule.active_period_at(at(21, 23)),
            Some((at(21, 22), at(22, 9)))
        );
        assert_eq!(
            schedule.active_period_at(at(22, 3)),
            Some((at(21, 22), at(22, 9)))
        );
        assert!(schedule.active_period_at(at(22, 9)).is_none());
    }

    #[test]
    fn edits_continue_the_bypass_until_the_edited_occurrence_ends() {
        let mut list = list();
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        list.schedule_unlocked_until = Some(at(21, 17));
        list.schedule.as_mut().unwrap().time_slots[0].end =
            NaiveTime::from_hms_opt(20, 0, 0).unwrap();
        list.reconcile_schedule_bypass_at(at(21, 12));
        assert_eq!(list.schedule_unlocked_until, Some(at(21, 20)));
        assert!(list.scheduled_protection_at(at(21, 18)).is_none());
        list.schedule.as_mut().unwrap().time_slots[0].end =
            NaiveTime::from_hms_opt(19, 0, 0).unwrap();
        list.reconcile_schedule_bypass_at(at(21, 18));
        assert_eq!(list.schedule_unlocked_until, Some(at(21, 19)));
        assert!(list.scheduled_protection_at(at(21, 19)).is_none());
        assert!(list.scheduled_protection_at(at(28, 10)).is_some());
        // A later edit must not revive a bypass from last week.
        list.reconcile_schedule_bypass_at(at(28, 10));
        assert!(list.schedule_unlocked_until.is_none());
    }

    #[test]
    fn overnight_bypass_does_not_leak_into_the_next_occurrence() {
        let mut list = list();
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        let slot = &mut list.schedule.as_mut().unwrap().time_slots[0];
        slot.start = NaiveTime::from_hms_opt(22, 0, 0).unwrap();
        slot.end = NaiveTime::from_hms_opt(6, 0, 0).unwrap();
        list.schedule_unlocked_until = list.scheduled_protection_at(at(21, 23)).unwrap().expires_at;
        assert!(list.scheduled_protection_at(at(22, 3)).is_none());
        assert!(list.scheduled_protection_at(at(22, 6)).is_none());
        assert!(list.scheduled_protection_at(at(28, 23)).is_some());
    }

    #[test]
    fn whole_day_and_continuous_week() {
        let mut schedule = list().schedule.unwrap();
        schedule.time_slots = vec![TimeSlot::new(Weekday::Mon, NaiveTime::MIN, NaiveTime::MIN)];
        assert_eq!(
            schedule.active_period_at(at(21, 12)),
            Some((at(21, 0), at(22, 0)))
        );
        schedule.time_slots = every_hour();
        assert_eq!(
            schedule.active_period_at(at(21, 12)).unwrap().1,
            chrono::DateTime::<Utc>::MAX_UTC
        );
    }

    fn every_hour() -> Vec<TimeSlot> {
        [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
        ]
        .into_iter()
        .map(|day| TimeSlot::new(day, NaiveTime::MIN, NaiveTime::MIN))
        .collect()
    }

    #[test]
    fn a_week_with_no_gap_is_always_on_and_never_a_lock() {
        use crate::types::ScheduledLockState::Inactive;
        // A lock "during the schedule" here would run until the year 262142,
        // with quitting, uninstalling and editing all refused.
        let mut list = list();
        assert!(!list.schedule.as_ref().unwrap().never_ends());

        list.schedule.as_mut().unwrap().time_slots = every_hour();
        list.scheduled_protection = Some(ScheduledProtection { lock: None });

        assert!(list.schedule.as_ref().unwrap().never_ends());
        assert!(list.occurrence_at(at(21, 12)).is_none());
        assert!(list.scheduled_protection_at(at(21, 12)).is_none());
        assert_eq!(list.scheduled_lock_state_at(at(21, 12)), Inactive);
    }
}
