//! Allowance tracker: consumes ticks (from the extension for domains or
//! from a platform watcher for apps) and maintains per-day usage. When a
//! quota is exhausted the target is added to a transient block set that
//! the extension picks up on its next rules poll.

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use focuser_common::allowance::{Allowance, AllowanceMatch, AllowanceStatus, AllowanceTick};
use focuser_common::blocking_time::local_now;
use focuser_common::error::Result;
use focuser_common::host::{canonical_host, hosts_entries};
use focuser_common::types::EntityId;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use tracing::info;

use crate::Database;
use crate::engine::BlockEngine;

/// Seconds added per tick. Must match the extension's reporting cadence.
pub const TICK_INCREMENT_SECS: u32 = 5;

/// Warning thresholds (used by the UI / notifier to trigger toasts).
pub const WARN_THRESHOLD_PCT: u8 = 80;

/// Shared tracker that lives inside the app state. Stores the set of
/// domains/apps currently blocked due to exhausted allowances, plus a
/// one-shot warning set so we only toast once per threshold per day.
pub struct AllowanceTracker {
    inner: Mutex<TrackerInner>,
}

#[derive(Default)]
struct TrackerInner {
    /// Domains blocked today due to exhausted allowance.
    blocked_domains: HashSet<String>,
    /// App executables blocked today.
    blocked_apps: HashSet<String>,
    /// (allowance_id, threshold_pct) tuples we already notified for today.
    warned_today: HashSet<(String, u8)>,
    /// The date (local) the current tracker state corresponds to.
    tracked_date: Option<NaiveDate>,
    /// Events buffered for the UI (notifications).
    pending_notifications: Vec<AllowanceNotification>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AllowanceNotification {
    pub allowance_id: String,
    pub target: String,
    pub kind: AllowanceNotificationKind,
    pub used_secs: u32,
    pub limit_secs: u32,
}

#[derive(Debug, Clone, serde::Serialize)]
pub enum AllowanceNotificationKind {
    Warning80,
    Exhausted,
}

impl Default for AllowanceTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl AllowanceTracker {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(TrackerInner::default()),
        }
    }

    fn sync_day(
        &self,
        inner: &mut TrackerInner,
        db: &Database,
        day: NaiveDate,
        rebuild: bool,
    ) -> Result<()> {
        if !rebuild && inner.tracked_date == Some(day) {
            return Ok(());
        }
        let mut domains = HashSet::new();
        let mut apps = HashSet::new();
        let (statuses, issue) = db.enabled_allowance_statuses_on(day)?;
        for status in statuses {
            if status.exhausted {
                match &status.allowance.target {
                    AllowanceMatch::Domain(d) => {
                        domains.insert(canonical_host(d));
                    }
                    AllowanceMatch::AppExecutable(e) => {
                        apps.insert(e.to_lowercase());
                    }
                    _ => {}
                }
            }
        }
        if inner.tracked_date != Some(day) {
            info!(%day, "Loaded daily allowances");
            inner.warned_today.clear();
            inner.tracked_date = Some(day);
        }
        inner.blocked_domains = domains;
        inner.blocked_apps = apps;
        // Explicit refreshes report degraded data. Ordinary ticks can still
        // account for healthy policies using the completed, restrictive scan.
        if rebuild && let Some(error) = issue {
            return Err(error);
        }
        Ok(())
    }

    /// Recompute the blocked set from DB state (on startup / manual refresh).
    pub fn rebuild_from_db(&self, db: &Database) -> Result<()> {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        self.sync_day(&mut inner, db, local_now().date_naive(), true)
    }

    /// Handle one tick. Attributes the tick to any matching allowance,
    /// increments usage, and updates the blocked set when exhausted.
    pub fn ingest_tick(&self, db: &Database, tick: &AllowanceTick) -> Result<()> {
        self.ingest_tick_at(db, tick, local_now())
    }

    fn ingest_tick_at<T: TimeZone>(
        &self,
        db: &Database,
        tick: &AllowanceTick,
        now: DateTime<T>,
    ) -> Result<()> {
        self.ingest_at(db, tick, None, None, now, false)
    }

    /// Only the resident foreground watcher can supply process metadata.
    pub fn ingest_foreground_app(
        &self,
        db: &Database,
        tick: &AllowanceTick,
        path: Option<&str>,
        title: Option<&str>,
    ) -> Result<()> {
        self.ingest_at(db, tick, path, title, local_now(), cfg!(windows))
    }

    fn ingest_at<T: TimeZone>(
        &self,
        db: &Database,
        tick: &AllowanceTick,
        path: Option<&str>,
        title: Option<&str>,
        now: DateTime<T>,
        foreground_only: bool,
    ) -> Result<()> {
        let inc = tick
            .increment_secs
            .unwrap_or(TICK_INCREMENT_SECS)
            .clamp(1, 120);
        if tick.active && tick.shared_active {
            let hostname = tick.hostname.as_deref().map(canonical_host);
            let target = if let Some(host) = hostname.as_deref() {
                Some(host.strip_prefix("www.").unwrap_or(host))
            } else {
                // The browser extension identifies the actual site. Do not
                // attribute those same foreground seconds to the browser exe.
                tick.app_exe
                    .as_deref()
                    .filter(|exe| focuser_common::browser::identify_browser(exe).is_none())
            };
            if let Some(target) = target.filter(|target| !target.is_empty())
                && let Err(error) = db.record_active_usage(target, &now, inc)
            {
                tracing::warn!(%error, "Could not record activity history");
            }
        }
        if db.ingest_shared_with_process(tick, path, title, now.clone())? || tick.shared_only {
            return Ok(());
        }
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let day = now.date_naive();
        self.sync_day(&mut inner, db, day, false)?;
        drop(inner);

        let inc = seconds_in_current_day(&now, inc);
        if inc == 0 {
            return Ok(());
        }
        if let Some(exe) = tick.app_exe.as_deref() {
            let statuses = db.app_allowance_statuses_on(day)?;
            if let Some(status) = Self::winning_app_budget(&statuses, exe, path, title.into_iter())
                && !status.exhausted
                && (!status.allowance.strict_mode || tick.active)
                && (!foreground_only || status.allowance.strict_mode)
            {
                self.credit_app_budget(db, &status.allowance, day, inc)?;
            }
            return Ok(());
        }
        let Some(host) = tick.hostname.as_deref() else {
            return Ok(());
        };
        for a in db.enabled_domain_allowances()? {
            if !a.target.matches_hostname(host) {
                continue;
            }
            // If strict_mode, only count when active=true.
            if a.strict_mode && !tick.active {
                continue;
            }
            let used = db.increment_allowance_usage_on(a.id, inc, day)?;
            self.check_thresholds(&a, used);
        }
        Ok(())
    }

    /// A process can spend only one budget. The least remaining time wins,
    /// including zero. Break ties by match specificity and ID.
    pub fn winning_app_budget<'a, 'title>(
        statuses: &'a [AllowanceStatus],
        exe: &str,
        path: Option<&str>,
        titles: impl Iterator<Item = &'title str> + Clone,
    ) -> Option<&'a AllowanceStatus> {
        statuses
            .iter()
            .filter(|status| {
                status.allowance.target.app_match().is_some_and(|rule| {
                    rule.matches_process(exe, path, None)
                        || titles
                            .clone()
                            .any(|title| rule.matches_process(exe, path, Some(title)))
                })
            })
            .min_by_key(|status| {
                let priority = match status.allowance.target {
                    AllowanceMatch::AppPath(_) => 0,
                    AllowanceMatch::AppWindowTitle(_) => 1,
                    AllowanceMatch::AppFolder {
                        include_subfolders: false,
                        ..
                    } => 2,
                    AllowanceMatch::AppFolder { .. } => 3,
                    _ => 4,
                };
                (status.remaining_secs, priority, status.allowance.id)
            })
    }

    pub fn credit_app_budget(
        &self,
        db: &Database,
        allowance: &Allowance,
        day: NaiveDate,
        seconds: u32,
    ) -> Result<()> {
        if seconds == 0 {
            return Ok(());
        }
        {
            let mut inner = self.inner.lock().expect("tracker mutex poisoned");
            self.sync_day(&mut inner, db, day, false)?;
        }
        if let Some(used) = db.record_app_allowance_usage(day, seconds, allowance)? {
            self.check_thresholds(allowance, used);
        }
        Ok(())
    }

    /// Emit warning / exhausted notifications at thresholds. Updates the
    /// blocked set when a limit is hit.
    fn check_thresholds(&self, a: &Allowance, used: u32) {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");

        let limit = a.daily_limit_secs.max(1);
        let pct = ((used as u64) * 100 / (limit as u64)).min(255) as u8;
        let id_str = a.id.to_string();

        if pct >= 100 {
            match &a.target {
                AllowanceMatch::Domain(d) => {
                    if inner.blocked_domains.insert(canonical_host(d))
                        && !inner.warned_today.contains(&(id_str.clone(), 100))
                    {
                        inner.warned_today.insert((id_str.clone(), 100));
                        inner.pending_notifications.push(AllowanceNotification {
                            allowance_id: id_str,
                            target: d.clone(),
                            kind: AllowanceNotificationKind::Exhausted,
                            used_secs: used,
                            limit_secs: limit,
                        });
                    }
                }
                target => {
                    if let AllowanceMatch::AppExecutable(exe) = target {
                        inner.blocked_apps.insert(exe.to_lowercase());
                    }
                    if inner.warned_today.insert((id_str.clone(), 100)) {
                        inner.pending_notifications.push(AllowanceNotification {
                            allowance_id: id_str,
                            target: target.display().to_owned(),
                            kind: AllowanceNotificationKind::Exhausted,
                            used_secs: used,
                            limit_secs: limit,
                        });
                    }
                }
            }
        } else if pct >= WARN_THRESHOLD_PCT
            && !inner
                .warned_today
                .contains(&(id_str.clone(), WARN_THRESHOLD_PCT))
        {
            inner
                .warned_today
                .insert((id_str.clone(), WARN_THRESHOLD_PCT));
            inner.pending_notifications.push(AllowanceNotification {
                allowance_id: id_str,
                target: a.target.display().to_string(),
                kind: AllowanceNotificationKind::Warning80,
                used_secs: used,
                limit_secs: limit,
            });
        }
    }

    /// Is a hostname blocked right now due to an exhausted allowance?
    pub fn is_domain_blocked(&self, hostname: &str, db: &Database) -> bool {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let _ = self.sync_day(&mut inner, db, local_now().date_naive(), false);
        let h = hostname.trim().to_ascii_lowercase();
        let host = h.strip_prefix("www.").unwrap_or(&h);
        inner.blocked_domains.contains(host)
            || host
                .match_indices('.')
                .any(|(i, _)| inner.blocked_domains.contains(&host[i + 1..]))
    }

    pub fn is_app_blocked(&self, exe_name: &str, db: &Database) -> bool {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let _ = self.sync_day(&mut inner, db, local_now().date_naive(), false);
        inner
            .blocked_apps
            .contains(&exe_name.trim().to_ascii_lowercase())
    }

    /// Snapshot the blocked domain set (for extension rule compilation).
    pub fn blocked_domains(&self, db: &Database) -> Vec<String> {
        if let Ok(budgets) = db.domain_budgets(local_now().date_naive()) {
            return budgets
                .into_iter()
                .filter(|(_, spent)| *spent)
                .flat_map(|(domain, _)| hosts_entries(&domain))
                .collect();
        }
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let _ = self.sync_day(&mut inner, db, local_now().date_naive(), false);
        inner
            .blocked_domains
            .iter()
            .flat_map(|d| hosts_entries(d))
            .collect()
    }

    /// Domains with an *active, non-exhausted* allowance — these should be
    /// treated as exceptions to block list rules so the user can access
    /// them until their daily quota runs out.
    ///
    /// Allowance exceptions are **suspended during a Pomodoro work phase**:
    /// the user explicitly committed to focus, so the back door is closed.
    /// During break phases, or with no Pomodoro running, exceptions apply.
    /// They also stop at a scheduled list's hours, which are a hard block.
    pub fn active_allowance_domains(&self, engine: &BlockEngine) -> Vec<String> {
        let db = engine.db();
        if !db.focus_allows_exemptions() {
            return Vec::new();
        }
        let Ok(budgets) = db.domain_budgets(local_now().date_naive()) else {
            return Vec::new();
        };
        let spent: std::collections::HashSet<_> = budgets
            .iter()
            .filter(|(_, spent)| *spent)
            .map(|(domain, _)| canonical_host(domain))
            .collect();
        budgets
            .into_iter()
            .filter(|(_, exhausted)| !exhausted)
            .map(|(domain, _)| canonical_host(&domain))
            .filter(|host| {
                !spent.contains(host)
                    && !engine.scheduled_block_on_domain(host)
                    && !engine.shared_covers_domain(host)
            })
            .collect()
    }

    /// App executables with an active, non-exhausted allowance.
    /// Suspended the same way as domains (see note above).
    pub fn active_allowance_apps(&self, engine: &BlockEngine) -> Vec<String> {
        let db = engine.db();
        if !db.focus_allows_exemptions() {
            return Vec::new();
        }
        let day = local_now().date_naive();
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        if self.sync_day(&mut inner, db, day, false).is_err() {
            return Vec::new();
        }
        let blocked = inner.blocked_apps.clone();
        drop(inner);

        let mut out = Vec::new();
        let Ok(statuses) = db.app_allowance_statuses_on(day) else {
            return out;
        };
        for status in statuses.iter() {
            if status.exhausted {
                continue;
            }
            if let AllowanceMatch::AppExecutable(e) = &status.allowance.target {
                let lc = e.to_ascii_lowercase();
                if blocked.contains(&lc) || engine.scheduled_block_on_app(&lc) {
                    continue;
                }
                out.push(lc);
            }
        }
        out
    }

    pub fn blocked_apps(&self, db: &Database) -> Vec<String> {
        let day = local_now().date_naive();
        if let Ok(statuses) = db.app_allowance_statuses_on(day) {
            return statuses
                .iter()
                .filter(|status| status.exhausted)
                .filter_map(|status| match &status.allowance.target {
                    AllowanceMatch::AppExecutable(name) => Some(name.to_lowercase()),
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
        }
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let _ = self.sync_day(&mut inner, db, day, false);
        inner.blocked_apps.iter().cloned().collect()
    }

    /// Drain buffered notifications (consumed by the UI event loop).
    pub fn take_notifications(&self) -> Vec<AllowanceNotification> {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        std::mem::take(&mut inner.pending_notifications)
    }
}

pub(crate) fn local_day_start<T: TimeZone>(zone: &T, day: NaiveDate) -> Option<DateTime<Utc>> {
    let mut minute = day.and_hms_opt(0, 0, 0)?;
    loop {
        if let Some(time) = zone.from_local_datetime(&minute).earliest() {
            return Some(time.with_timezone(&Utc));
        }
        minute = minute.checked_add_signed(TimeDelta::minutes(1))?;
    }
}

/// Activity reports span at most two local calendar days. Attribute both
/// portions without inventing a sample at the midnight boundary.
pub(crate) fn activity_slices<T: TimeZone>(
    now: &DateTime<T>,
    from: i64,
    to: i64,
) -> impl Iterator<Item = (NaiveDate, i64, i64)> {
    let zone = now.timezone();
    let day_at = |instant| {
        zone.timestamp_opt(instant, 0)
            .single()
            .map(|t| t.date_naive())
    };
    let first = day_at(from);
    let last = day_at(to.saturating_sub(1));
    let split = if first != last {
        last.and_then(|day| local_day_start(&zone, day))
            .map_or(to, |t| t.timestamp())
    } else {
        to
    };
    [(first, from, split), (last, split, to)]
        .into_iter()
        .filter_map(|(day, from, to)| day.filter(|_| from < to).map(|day| (day, from, to)))
}

pub(crate) fn interval_seconds(intervals: &[(i64, i64)]) -> u64 {
    intervals.iter().map(|(from, to)| (to - from) as u64).sum()
}

/// Merge into sorted, disjoint intervals. Only replaced spans contribute to
/// the change in total seconds, including any gap intentionally bridged.
pub(crate) fn merge_usage_interval(
    intervals: &mut Vec<(i64, i64)>,
    from: i64,
    to: i64,
    gap: i64,
) -> u64 {
    let first = intervals.partition_point(|(_, end)| end.saturating_add(gap) < from);
    let last = intervals.partition_point(|(start, _)| *start <= to.saturating_add(gap));
    let merged = if first < last {
        (from.min(intervals[first].0), to.max(intervals[last - 1].1))
    } else {
        (from, to)
    };
    if first + 1 == last && intervals[first] == merged {
        return 0;
    }
    let added = (merged.1 - merged.0) as u64 - interval_seconds(&intervals[first..last]);
    intervals.splice(first..last, [merged]);
    added
}

// A daily tick describes current activity. Do not charge the new day's
// allowance for the unobserved portion before its local calendar boundary.
pub fn seconds_in_current_day<T: TimeZone>(now: &DateTime<T>, seconds: u32) -> u32 {
    let day = now.date_naive();
    let in_day =
        |seconds| (now.clone() - TimeDelta::seconds(i64::from(seconds))).date_naive() == day;
    if in_day(seconds) {
        return seconds;
    }
    let (mut low, mut high) = (0, seconds);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if in_day(middle) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

/// Build a map of {allowance_id → used_today_secs} for debug/UI.
pub fn usage_map(db: &Database) -> Result<HashMap<EntityId, u32>> {
    Ok(db
        .list_allowance_statuses()?
        .into_iter()
        .map(|s| (s.allowance.id, s.used_today_secs))
        .collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn interval_delta_handles_duplicates_out_of_order_samples_and_bridges() {
        let mut spans = vec![(10, 15), (20, 25), (30, 40)];
        for (from, to, gap, expected) in [
            (31, 39, 0, 0),
            (0, 8, 0, 8),
            (9, 11, 1, 2),
            (14, 32, 0, 10),
            (40, 41, 0, 1),
        ] {
            let before = super::interval_seconds(&spans);
            let added = super::merge_usage_interval(&mut spans, from, to, gap);
            assert_eq!(added, expected);
            assert_eq!(super::interval_seconds(&spans), before + added);
        }
        assert_eq!(spans, [(0, 41)]);
    }

    #[test]
    fn statistics_count_measured_site_and_app_time_once_across_local_days() {
        use chrono::TimeZone;
        let db = Database::open_in_memory().unwrap();
        let tracker = AllowanceTracker::new();
        let zone = chrono::FixedOffset::east_opt(7200).unwrap();
        let midnight = zone.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap();
        let mut tick = AllowanceTick {
            hostname: Some("www.example.com".into()),
            url: Some("https://www.example.com/".into()),
            app_exe: None,
            active: true,
            shared_active: true,
            shared_only: true,
            source: "shared-activity".into(),
            increment_secs: Some(10),
        };
        let report_end = midnight + chrono::TimeDelta::seconds(3);
        tracker.ingest_tick_at(&db, &tick, report_end).unwrap();
        tracker.ingest_tick_at(&db, &tick, report_end).unwrap();
        tick.hostname = None;
        tick.app_exe = Some("editor.exe".into());
        tick.shared_only = false;
        tracker
            .ingest_tick_at(&db, &tick, midnight + chrono::TimeDelta::seconds(8))
            .unwrap();

        let today = midnight.date_naive();
        let yesterday = today.pred_opt().unwrap();
        let prior = db.get_stats(yesterday, yesterday).unwrap();
        assert_eq!(
            (prior[0].domain_or_app.as_str(), prior[0].duration_seconds),
            ("example.com", 7)
        );
        let rows = db.get_stats(today, today).unwrap();
        let seconds = |name| {
            rows.iter()
                .find(|row| row.domain_or_app == name)
                .unwrap()
                .duration_seconds
        };
        assert_eq!(seconds("example.com"), 3);
        assert_eq!(seconds("editor.exe"), 5);
        assert!(
            db.dashboard_history_if_changed(None, None)
                .unwrap()
                .1
                .unwrap()
                .is_empty()
        );
    }

    use super::*;
    use focuser_common::allowance::{Allowance, AllowanceMatch};

    fn mk_db() -> Database {
        Database::open_in_memory().unwrap()
    }

    #[test]
    fn daily_usage_on_restart_credits_only_the_current_date() {
        use chrono::{TimeZone, Utc};
        let db = mk_db();
        let allowance = Allowance::new(AllowanceMatch::Domain("example.com".into()), 90, false);
        db.create_allowance(&allowance).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 9, 26, 0, 0, 5).unwrap();
        let today = now.date_naive();
        let yesterday = today.pred_opt().unwrap();
        db.increment_allowance_usage_on(allowance.id, 90, yesterday)
            .unwrap();
        let tracker = AllowanceTracker::new();
        tracker
            .ingest_tick_at(
                &db,
                &AllowanceTick {
                    hostname: Some("example.com".into()),
                    url: None,
                    app_exe: None,
                    shared_active: false,
                    shared_only: false,
                    active: true,
                    source: "browser".into(),
                    increment_secs: Some(30),
                },
                now,
            )
            .unwrap();
        assert_eq!(
            db.get_allowance_used_on(allowance.id, yesterday).unwrap(),
            90
        );
        assert_eq!(db.get_allowance_used_on(allowance.id, today).unwrap(), 5);
    }

    #[test]
    fn blocked_app_reporting_recovers_after_external_usage_repair() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("allowances.db");
        let db = Database::open(&path).unwrap();
        let other = Database::open(&path).unwrap();
        let app = Allowance::new(
            AllowanceMatch::AppExecutable("Editor.exe".into()),
            60,
            false,
        );
        db.create_allowance(&app).unwrap();
        db.increment_allowance_usage(app.id, 60).unwrap();
        let tracker = AllowanceTracker::new();
        tracker.rebuild_from_db(&db).unwrap();
        assert_eq!(tracker.blocked_apps(&db), ["editor.exe"]);

        let conn = other.conn_lock().unwrap();
        conn.execute_batch("ALTER TABLE allowance_usage RENAME TO unavailable")
            .unwrap();
        assert_eq!(tracker.blocked_apps(&db), ["editor.exe"]);
        conn.execute_batch("ALTER TABLE unavailable RENAME TO allowance_usage; UPDATE allowance_usage SET used_secs = 5").unwrap();
        assert!(tracker.blocked_apps(&db).is_empty());
        conn.execute_batch("UPDATE allowance_usage SET used_secs = 'invalid'")
            .unwrap();
        assert_eq!(tracker.blocked_apps(&db), ["editor.exe"]);
        conn.execute_batch("UPDATE allowance_usage SET used_secs = 5")
            .unwrap();
        assert!(tracker.blocked_apps(&db).is_empty());
    }

    #[test]
    fn damaged_allowance_does_not_stop_website_ticks_after_restart() {
        use chrono::TimeZone;
        let now = Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap();
        let day = now.date_naive();
        for enabled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("usage.db");
            let db = Database::open(&path).unwrap();
            let mut bad = Allowance::new(
                AllowanceMatch::AppExecutable("broken.exe".into()),
                60,
                false,
            );
            bad.enabled = enabled;
            db.create_allowance(&bad).unwrap();
            db.conn_lock()
                .unwrap()
                .execute(
                    "INSERT INTO allowance_usage VALUES (?1, ?2, 'invalid')",
                    [bad.id.to_string(), day.to_string()],
                )
                .unwrap();
            let site = Allowance::new(AllowanceMatch::Domain("example.com".into()), 60, false);
            db.create_allowance(&site).unwrap();
            db.increment_allowance_usage_on(site.id, 55, day).unwrap();
            drop(db);

            let db = Database::open(&path).unwrap();
            let tracker = AllowanceTracker::new();
            tracker
                .ingest_tick_at(
                    &db,
                    &AllowanceTick {
                        hostname: Some("example.com".into()),
                        url: None,
                        app_exe: None,
                        active: true,
                        shared_active: false,
                        shared_only: false,
                        source: "browser".into(),
                        increment_secs: Some(5),
                    },
                    now,
                )
                .unwrap();
            assert_eq!(db.get_allowance_used_on(site.id, day).unwrap(), 60);
            assert_eq!(
                db.domain_budgets(day).unwrap(),
                [("example.com".into(), true)]
            );
            let inner = tracker.inner.lock().unwrap();
            assert!(inner.blocked_domains.contains("example.com"));
            assert_eq!(inner.blocked_apps.contains("broken.exe"), enabled);
            assert!(db.list_allowances().unwrap().iter().any(|a| a.id == bad.id));
        }
    }

    #[test]
    fn returning_to_a_local_date_restores_its_exhausted_budget() {
        let db = mk_db();
        let allowance = Allowance::new(AllowanceMatch::Domain("example.com".into()), 10, false);
        db.create_allowance(&allowance).unwrap();
        let today = local_now().date_naive();
        db.increment_allowance_usage_on(allowance.id, 10, today)
            .unwrap();
        let tracker = AllowanceTracker::new();
        let mut inner = tracker.inner.lock().unwrap();
        tracker.sync_day(&mut inner, &db, today, false).unwrap();
        assert!(inner.blocked_domains.contains("example.com"));
        tracker
            .sync_day(&mut inner, &db, today.succ_opt().unwrap(), false)
            .unwrap();
        assert!(inner.blocked_domains.is_empty());
        tracker.sync_day(&mut inner, &db, today, false).unwrap();
        assert!(inner.blocked_domains.contains("example.com"));
    }

    #[test]
    fn locked_daily_allowance_rolls_over_and_timed_protection_expires() {
        let db = mk_db();
        let allowance =
            Allowance::new(AllowanceMatch::AppExecutable("steam.exe".into()), 10, false);
        db.create_allowance(&allowance).unwrap();
        let now = chrono::Utc::now();
        db.protect_allowance(
            allowance.id,
            &crate::db::AllowanceProtection {
                challenge_id: focuser_common::types::new_id(),
                started_at: now,
                expires_at: Some(now + chrono::Duration::minutes(20)),
                lock: None,
            },
        )
        .unwrap();
        let tracker = AllowanceTracker::new();
        tracker
            .ingest_tick(
                &db,
                &AllowanceTick {
                    url: None,
                    hostname: None,
                    app_exe: Some("steam.exe".into()),
                    shared_active: false,
                    shared_only: false,
                    active: true,
                    source: "test".into(),
                    increment_secs: Some(10),
                },
            )
            .unwrap();
        assert!(tracker.is_app_blocked("steam.exe", &db));
        // Simulate the previous day's cache and usage without changing the system clock.
        let yesterday = local_now().date_naive().pred_opt().unwrap();
        db.conn_lock()
            .unwrap()
            .execute(
                "UPDATE allowance_usage SET usage_date = ?1",
                [yesterday.to_string()],
            )
            .unwrap();
        tracker.inner.lock().unwrap().tracked_date = Some(yesterday);
        assert!(!tracker.is_app_blocked("steam.exe", &db));
        assert_eq!(db.get_allowance_used_today(allowance.id).unwrap(), 0);
        assert!(db.allowance_protection(allowance.id).unwrap().is_some());
        assert!(db.delete_allowance(allowance.id).is_err());

        // Advance the stored clock boundary to test a wait-only lock without sleeping.
        let mut expired = db.allowance_protection(allowance.id).unwrap().unwrap();
        expired.started_at = now - chrono::Duration::minutes(30);
        expired.expires_at = Some(now - chrono::Duration::minutes(10));
        db.conn_lock()
            .unwrap()
            .execute(
                "UPDATE allowances SET protection = ?1",
                [serde_json::to_string(&expired).unwrap()],
            )
            .unwrap();
        db.delete_allowance(allowance.id).unwrap();
    }

    #[test]
    fn tick_increments_usage() {
        let db = mk_db();
        let a = Allowance::new(AllowanceMatch::Domain("youtube.com".into()), 60, false);
        db.create_allowance(&a).unwrap();

        let tracker = AllowanceTracker::new();
        let tick = AllowanceTick {
            url: None,
            shared_active: false,
            shared_only: false,
            hostname: Some("youtube.com".into()),
            app_exe: None,
            active: true,
            source: "test".into(),
            increment_secs: None,
        };
        tracker.ingest_tick(&db, &tick).unwrap();
        assert_eq!(
            db.get_allowance_used_today(a.id).unwrap(),
            TICK_INCREMENT_SECS
        );
    }

    #[test]
    fn strict_mode_ignores_inactive() {
        let db = mk_db();
        let a = Allowance::new(AllowanceMatch::Domain("twitter.com".into()), 60, true);
        db.create_allowance(&a).unwrap();

        let tracker = AllowanceTracker::new();
        let tick = AllowanceTick {
            url: None,
            shared_active: false,
            shared_only: false,
            hostname: Some("twitter.com".into()),
            app_exe: None,
            active: false,
            source: "test".into(),
            increment_secs: None,
        };
        tracker.ingest_tick(&db, &tick).unwrap();
        assert_eq!(db.get_allowance_used_today(a.id).unwrap(), 0);
    }

    #[test]
    fn exhaustion_blocks_domain() {
        let db = mk_db();
        let a = Allowance::new(AllowanceMatch::Domain("reddit.com".into()), 10, false);
        db.create_allowance(&a).unwrap();

        let tracker = AllowanceTracker::new();
        let tick = AllowanceTick {
            url: None,
            shared_active: false,
            shared_only: false,
            hostname: Some("reddit.com".into()),
            app_exe: None,
            active: true,
            source: "test".into(),
            increment_secs: None,
        };
        // 3 ticks of 5s = 15s > 10s limit
        for _ in 0..3 {
            tracker.ingest_tick(&db, &tick).unwrap();
        }
        assert!(tracker.is_domain_blocked("reddit.com", &db));
        assert!(tracker.is_domain_blocked("old.reddit.com", &db));
    }

    /// A list blocking reddit and steam, with an allowance for each.
    fn engine_with_hours(schedule: Option<focuser_common::types::Schedule>) -> BlockEngine {
        engine_with_budgets(mk_db(), schedule)
    }

    fn engine_with_budgets(
        db: Database,
        schedule: Option<focuser_common::types::Schedule>,
    ) -> BlockEngine {
        use focuser_common::types::{AppRule, BlockList, WebsiteRule};

        for target in [
            AllowanceMatch::Domain("reddit.com".into()),
            AllowanceMatch::AppExecutable("steam.exe".into()),
        ] {
            db.create_allowance(&Allowance::new(target, 600, false))
                .unwrap();
        }
        let mut list = BlockList::new("Work hours");
        list.websites.push(WebsiteRule::domain("reddit.com"));
        list.applications.push(AppRule::executable("steam.exe"));
        list.schedule = schedule;
        db.create_block_list(&list).unwrap();
        BlockEngine::new(db).unwrap()
    }

    fn all_day(day: chrono::Weekday) -> focuser_common::types::Schedule {
        focuser_common::types::Schedule {
            id: uuid::Uuid::new_v4(),
            name: "Work".into(),
            time_slots: vec![focuser_common::types::TimeSlot::new(
                day,
                chrono::NaiveTime::MIN,
                chrono::NaiveTime::from_hms_opt(23, 59, 59).unwrap(),
            )],
            enabled: true,
        }
    }

    #[test]
    fn focus_read_failure_suspends_daily_and_shared_allowances_until_recovery() {
        use focuser_common::allowance::SharedAllowanceConfig;
        use focuser_common::pomodoro::{PomodoroConfig, PomodoroPhase, PomodoroSession};
        use focuser_common::types::{AppRule, BlockList, WebsiteRule};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("focus.db");
        let mut engine = engine_with_budgets(Database::open(&path).unwrap(), None);
        let other = rusqlite::Connection::open(&path).unwrap();
        let mut shared = BlockList::new("Shared");
        shared.websites.push(WebsiteRule::domain("shared.test"));
        shared.applications.push(AppRule::executable("shared.exe"));
        shared.shared_allowance = Some(SharedAllowanceConfig { minutes: 5 });
        engine.db().create_block_list(&shared).unwrap();
        engine.refresh().unwrap();
        let db = engine.db();
        let tracker = AllowanceTracker::new();
        let check = |eligible: bool| {
            let now = local_now();
            let rules = engine
                .browser_rule_inputs_at(now, true)
                .unwrap()
                .browser_rules()
                .unwrap();
            assert_eq!(
                rules.allowance_domains.contains(&"reddit.com".to_string()),
                eligible
            );
            assert!(
                rules
                    .scopes
                    .iter()
                    .any(|scope| scope.shared_permits == Some(eligible))
            );
            // The hosts/HTTP fallback and native application projection use
            // separate entry points from the normal browser poll.
            assert_eq!(
                !tracker.active_allowance_domains(&engine).is_empty(),
                eligible
            );
            assert_eq!(!tracker.active_allowance_apps(&engine).is_empty(), eligible);
            assert_eq!(engine.check_domain("shared.test").is_none(), eligible);
            assert_eq!(
                engine.check_app("shared.exe", None, None).is_none(),
                eligible && focuser_common::session::app_usage_measurable()
            );
        };
        check(true);
        let mut session =
            PomodoroSession::new(engine.block_lists()[0].id, PomodoroConfig::CLASSIC, true);
        db.create_pomodoro_session(&session).unwrap();
        check(false);
        session.paused_remaining_secs = Some(10);
        db.update_pomodoro_session(&session).unwrap();
        check(true);
        session.paused_remaining_secs = None;
        db.update_pomodoro_session(&session).unwrap();
        check(false);

        // External corruption invalidates the warm cache but leaves budgets readable.
        other
            .execute("UPDATE pomodoro_sessions SET current_phase = 'invalid'", [])
            .unwrap();
        assert!(db.get_active_pomodoro_session().is_err());
        check(false);
        other
            .execute("UPDATE pomodoro_sessions SET current_phase = 'work'", [])
            .unwrap();
        assert!(db.get_active_pomodoro_session().unwrap().is_some());
        check(false);
        for phase in [PomodoroPhase::ShortBreak, PomodoroPhase::LongBreak] {
            session.current_phase = phase;
            db.update_pomodoro_session(&session).unwrap();
            check(true);
        }
    }

    #[test]
    fn a_scheduled_list_in_its_hours_beats_the_allowance() {
        use chrono::Datelike;
        // #17: set hours are a hard block, whatever budget is left.
        let engine = engine_with_hours(Some(all_day(local_now().weekday())));
        let tracker = AllowanceTracker::new();

        assert!(tracker.active_allowance_domains(&engine).is_empty());
        assert!(tracker.active_allowance_apps(&engine).is_empty());
    }

    #[test]
    fn outside_its_hours_or_with_no_hours_the_allowance_applies() {
        use chrono::Datelike;
        let tomorrow = all_day(local_now().weekday().succ());

        for schedule in [None, Some(tomorrow)] {
            let engine = engine_with_hours(schedule);
            let tracker = AllowanceTracker::new();

            assert_eq!(tracker.active_allowance_domains(&engine), ["reddit.com"]);
            assert_eq!(tracker.active_allowance_apps(&engine), ["steam.exe"]);
        }
    }

    #[test]
    fn foreground_application_uses_one_budget_and_persists_through_recovery() {
        use chrono::TimeZone;
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("allowances.sqlite");
        let db = Database::open(&file).unwrap();
        let name = Allowance::new(
            AllowanceMatch::AppExecutable("editor.exe".into()),
            120,
            false,
        );
        let path = Allowance::new(
            AllowanceMatch::AppPath(r"C:\Work\editor.exe".into()),
            60,
            true,
        );
        let title = Allowance::new(AllowanceMatch::AppWindowTitle("Notebook".into()), 60, true);
        for row in [&name, &path, &title] {
            db.create_allowance(row).unwrap();
        }
        let tracker = AllowanceTracker::new();
        let mut tick = AllowanceTick {
            app_exe: Some("Editor.exe".into()),
            hostname: None,
            url: None,
            source: "fixture".into(),
            active: false,
            shared_active: false,
            shared_only: false,
            increment_secs: Some(60),
        };
        let now = chrono::Utc
            .with_ymd_and_hms(2026, 12, 30, 14, 0, 0)
            .unwrap();
        let day = now.date_naive();
        let sample = |tracker: &AllowanceTracker, db: &Database, tick: &AllowanceTick, now| {
            tracker
                .ingest_at(
                    db,
                    tick,
                    Some(r"c:\work\editor.exe"),
                    Some("My notebook"),
                    now,
                    true,
                )
                .unwrap();
        };
        sample(&tracker, &db, &tick, now);
        assert_eq!(db.get_allowance_used_on(path.id, day).unwrap(), 0);
        tick.active = true;
        sample(&tracker, &db, &tick, now);
        let recovered = AllowanceTracker::new();
        drop(db);
        let db = Database::open(&file).unwrap();
        sample(&recovered, &db, &tick, now);
        assert_eq!(db.get_allowance_used_on(path.id, day).unwrap(), 60);
        assert_eq!(db.get_allowance_used_on(title.id, day).unwrap(), 0);
        assert_eq!(db.get_allowance_used_on(name.id, day).unwrap(), 0);
        let after_midnight = chrono::Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 2).unwrap();
        sample(&recovered, &db, &tick, after_midnight);
        assert_eq!(
            db.get_allowance_used_on(path.id, after_midnight.date_naive())
                .unwrap(),
            2
        );
        assert_eq!(db.get_allowance_used_on(path.id, day).unwrap(), 60);
    }

    #[test]
    fn folder_executables_share_remaining_budget_and_background_is_opt_in() {
        let db = Database::open_in_memory().unwrap();
        let folder = Allowance::new(
            AllowanceMatch::AppFolder {
                path: r"C:\Games".into(),
                include_subfolders: true,
            },
            60,
            false,
        );
        db.create_allowance(&folder).unwrap();
        let tracker = AllowanceTracker::new();
        let now = local_now();
        let day = now.date_naive();
        let candidates = db.app_allowance_statuses_on(day).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &candidates,
            &db.app_allowance_statuses_on(day).unwrap()
        ));
        for (name, path) in [
            ("first.exe", r"C:\Games\First\first.exe"),
            ("second.exe", r"C:\Games\Second\second.exe"),
        ] {
            let candidate = AllowanceTracker::winning_app_budget(
                &candidates,
                name,
                Some(path),
                std::iter::empty(),
            )
            .unwrap();
            assert_eq!(candidate.allowance.id, folder.id);
            tracker
                .credit_app_budget(&db, &candidate.allowance, day, 35)
                .unwrap();
        }
        let exhausted = db.app_allowance_statuses_on(day).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&candidates, &exhausted));
        assert!(exhausted[0].exhausted);
        assert_eq!(exhausted[0].used_today_secs, 60);
        assert!(
            AllowanceTracker::winning_app_budget(
                &exhausted,
                "other.exe",
                Some(r"C:\Games2\other.exe"),
                std::iter::empty(),
            )
            .is_none()
        );
    }

    #[test]
    fn subdomain_matches_root() {
        let m = AllowanceMatch::Domain("youtube.com".into());
        assert!(m.matches_hostname("youtube.com"));
        assert!(m.matches_hostname("music.youtube.com"));
        assert!(m.matches_hostname("www.youtube.com"));
        assert!(!m.matches_hostname("notyoutube.com"));
    }
}
