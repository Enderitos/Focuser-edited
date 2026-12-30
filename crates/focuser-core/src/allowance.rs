//! Allowance tracker: consumes ticks (from the extension for domains or
//! from a platform watcher for apps) and maintains per-day usage. When a
//! quota is exhausted the target is added to a transient block set that
//! the extension picks up on its next rules poll.

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone};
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
        for a in db.list_allowances()? {
            if a.enabled && db.get_allowance_used_on(a.id, day)? >= a.daily_limit_secs {
                match &a.target {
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
        if db.ingest_shared_at(tick, now.clone())? || tick.shared_only {
            return Ok(());
        }
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let day = now.date_naive();
        self.sync_day(&mut inner, db, day, false)?;
        drop(inner);

        // Use the client-provided increment (capped to [1, 120]) so that
        // alarm-driven ticks (30s) credit correctly while interval ticks (5s)
        // stay fine-grained. Default to TICK_INCREMENT_SECS for old clients.
        let inc = tick
            .increment_secs
            .unwrap_or(TICK_INCREMENT_SECS)
            .clamp(1, 120);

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
        let matches = find_matching_allowances(db, tick)?;
        for a in matches {
            if !a.enabled {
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
        let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
        inner
            .blocked_domains
            .iter()
            .any(|d| d == &h || h.ends_with(&format!(".{d}")))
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
        if is_pomodoro_work_phase(db) {
            return Vec::new();
        }
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        if self
            .sync_day(&mut inner, db, local_now().date_naive(), false)
            .is_err()
        {
            return Vec::new();
        }
        let blocked = inner.blocked_domains.clone();
        drop(inner);

        let mut out = Vec::new();
        let Ok(list) = db.list_allowances() else {
            return out;
        };
        for a in list {
            if !a.enabled {
                continue;
            }
            if let AllowanceMatch::Domain(d) = &a.target {
                let host = canonical_host(d);
                // Already exhausted → not an exception, it's blocked.
                if blocked.contains(&host) || engine.scheduled_block_on_domain(&host) {
                    continue;
                }
                let Ok(used) = db.get_allowance_used_today(a.id) else {
                    continue;
                };
                if used < a.daily_limit_secs {
                    out.push(host);
                }
            }
        }
        out
    }

    /// App executables with an active, non-exhausted allowance.
    /// Suspended the same way as domains (see note above).
    pub fn active_allowance_apps(&self, engine: &BlockEngine) -> Vec<String> {
        let db = engine.db();
        if is_pomodoro_work_phase(db) {
            return Vec::new();
        }
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        if self
            .sync_day(&mut inner, db, local_now().date_naive(), false)
            .is_err()
        {
            return Vec::new();
        }
        let blocked = inner.blocked_apps.clone();
        drop(inner);

        let mut out = Vec::new();
        let Ok(list) = db.list_allowances() else {
            return out;
        };
        for a in list {
            if !a.enabled {
                continue;
            }
            if let AllowanceMatch::AppExecutable(e) = &a.target {
                let lc = e.to_ascii_lowercase();
                if blocked.contains(&lc) || engine.scheduled_block_on_app(&lc) {
                    continue;
                }
                let Ok(used) = db.get_allowance_used_today(a.id) else {
                    continue;
                };
                if used < a.daily_limit_secs {
                    out.push(lc);
                }
            }
        }
        out
    }

    pub fn blocked_apps(&self, db: &Database) -> Vec<String> {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        let _ = self.sync_day(&mut inner, db, local_now().date_naive(), false);
        inner.blocked_apps.iter().cloned().collect()
    }

    /// Drain buffered notifications (consumed by the UI event loop).
    pub fn take_notifications(&self) -> Vec<AllowanceNotification> {
        let mut inner = self.inner.lock().expect("tracker mutex poisoned");
        std::mem::take(&mut inner.pending_notifications)
    }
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

fn find_matching_allowances(db: &Database, tick: &AllowanceTick) -> Result<Vec<Allowance>> {
    let all = db.list_allowances()?;
    let mut out = Vec::new();
    if let Some(host) = tick.hostname.as_deref() {
        for a in &all {
            if matches!(&a.target, AllowanceMatch::Domain(_)) && a.target.matches_hostname(host) {
                out.push(a.clone());
            }
        }
    }
    Ok(out)
}

/// True iff an active Pomodoro session is currently in an *unpaused*
/// Work phase. Pausing suspends the focus contract → allowance
/// exceptions re-apply. Resuming reinstates the suspension.
pub(crate) fn is_pomodoro_work_phase(db: &Database) -> bool {
    matches!(
        db.get_active_pomodoro_session(),
        Ok(Some(s)) if s.current_phase.is_work() && !s.is_paused()
    )
}

/// Build a map of {allowance_id → used_today_secs} for debug/UI.
#[allow(dead_code)]
pub fn usage_map(db: &Database) -> Result<HashMap<EntityId, u32>> {
    let mut map = HashMap::new();
    for a in db.list_allowances()? {
        map.insert(a.id, db.get_allowance_used_today(a.id)?);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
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
        use focuser_common::types::{AppRule, BlockList, WebsiteRule};

        let db = mk_db();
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
