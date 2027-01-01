mod activity;
mod allowance;
mod allowance_conflicts;
pub use allowance::AllowanceProtection;
mod configuration;
pub use configuration::Configuration;
mod intentional_override;
mod migrations;
mod pomodoro;
pub use pomodoro::{FocusPhaseRecord, PhaseDisposition};

use focuser_common::error::{FocuserError, Result};
use focuser_common::pomodoro::PomodoroSession;
use focuser_common::types::{BlockList, BlockedEvent, EntityId, UsageStat, new_id};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::info;

/// Main database handle. Thread-safe via internal Mutex.
pub struct Database {
    conn: Mutex<Connection>,
    block_lists: Mutex<Option<BlockListSnapshot>>,
    active_session: Mutex<Option<(i64, Option<PomodoroSession>)>>,
    app_allowances: Mutex<Option<allowance::AppAllowanceSnapshot>>,
    last_allowance_warning: Mutex<Option<std::time::Instant>>,
}

struct BlockListSnapshot {
    data_version: i64,
    lists: Arc<[BlockList]>,
}

type StatsRevision = (i64, u64);
pub type DailyActivity = (chrono::NaiveDate, u64, u64);

fn data_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.prepare_cached("PRAGMA main.data_version")?
        .query_row([], |row| row.get(0))
}

impl Database {
    /// Open (or create) the database at the given path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path).map_err(|e| FocuserError::Database(e.to_string()))?;
        let db = Self {
            conn: Mutex::new(conn),
            block_lists: Mutex::new(None),
            active_session: Mutex::new(None),
            app_allowances: Mutex::new(None),
            last_allowance_warning: Mutex::new(None),
        };
        db.run_migrations()?;
        info!("Database initialized");
        Ok(db)
    }

    /// Open an in-memory database (for testing).
    pub fn open_in_memory() -> Result<Self> {
        let conn =
            Connection::open_in_memory().map_err(|e| FocuserError::Database(e.to_string()))?;
        let db = Self {
            conn: Mutex::new(conn),
            block_lists: Mutex::new(None),
            active_session: Mutex::new(None),
            app_allowances: Mutex::new(None),
            last_allowance_warning: Mutex::new(None),
        };
        db.run_migrations()?;
        Ok(db)
    }

    fn run_migrations(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        migrations::run_all(&conn)
    }

    // Local commits do not affect SQLite's data_version. Invalidate while
    // holding the connection lock, so the next reader sees the committed data.
    fn block_lists_changed(&self) {
        *self.block_lists.lock().unwrap() = None;
    }

    // ─── Block List CRUD ────────────────────────────────────

    pub fn create_block_list(&self, list: &BlockList) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        allowance::ensure_no_shared_conflict(&tx, None, list)?;
        insert_block_list(&tx, list)?;
        tx.commit()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        self.block_lists_changed();
        Ok(())
    }

    /// Copy configuration using a consistent source snapshot and a new list identity.
    pub fn duplicate_block_list(&self, source_id: EntityId, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(FocuserError::InvalidConfig(
                "Enter a name for the duplicate.".into(),
            ));
        }

        let database_error = |error: rusqlite::Error| FocuserError::Database(error.to_string());
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let source = read_block_list(&tx, source_id)?;
        {
            let normalized = name.to_lowercase();
            let mut query = tx
                .prepare_cached("SELECT name FROM block_lists")
                .map_err(database_error)?;
            let mut rows = query.query([]).map_err(database_error)?;
            while let Some(row) = rows.next().map_err(database_error)? {
                let existing: String = row.get(0).map_err(database_error)?;
                if existing.trim().to_lowercase() == normalized {
                    return Err(FocuserError::InvalidConfig(
                        "A block list with this name already exists.".into(),
                    ));
                }
            }
        }

        let mut copy = BlockList {
            enabled: source.enabled,
            websites: source.websites,
            applications: source.applications,
            exceptions: source.exceptions,
            schedule: source.schedule,
            breaks: source.breaks,
            shared_allowance: source.shared_allowance,
            intentional_override: source.intentional_override,
            ..BlockList::new(name)
        };
        for rule in &mut copy.websites {
            rule.id = new_id();
        }
        for rule in &mut copy.applications {
            rule.id = new_id();
        }
        for rule in &mut copy.exceptions {
            rule.id = new_id();
        }
        if let Some(schedule) = &mut copy.schedule {
            schedule.id = new_id();
        }

        // Preserve created_at ordering even after a backward clock adjustment.
        let last: Option<String> = tx
            .query_row(
                "SELECT created_at FROM block_lists ORDER BY created_at DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(database_error)?;
        if let Some(last) = last {
            let last = last
                .parse::<chrono::DateTime<chrono::Utc>>()
                .map_err(|_| FocuserError::Database("Invalid block list creation time".into()))?;
            if copy.created_at <= last {
                copy.created_at = last
                    .checked_add_signed(chrono::Duration::nanoseconds(1))
                    .ok_or_else(|| {
                        FocuserError::Database("Block list creation time out of range".into())
                    })?;
                copy.updated_at = copy.created_at;
            }
        }

        allowance::ensure_no_shared_conflict(&tx, None, &copy)?;
        insert_block_list(&tx, &copy)?;
        tx.commit().map_err(database_error)?;
        self.block_lists_changed();
        Ok(())
    }

    pub fn update_block_list(&self, list: &BlockList) -> Result<()> {
        self.update_block_list_at(list, focuser_common::blocking_time::local_now())
    }

    pub(crate) fn update_block_list_at<T: chrono::TimeZone>(
        &self,
        list: &BlockList,
        now: chrono::DateTime<T>,
    ) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let old_json: String = tx
            .query_row(
                "SELECT data FROM block_lists WHERE id = ?1",
                [list.id.to_string()],
                |row| row.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    FocuserError::BlockListNotFound(list.id.to_string())
                }
                _ => FocuserError::Database(e.to_string()),
            })?;
        let old: BlockList = serde_json::from_str(&old_json)?;
        if (old.shared_allowance != list.shared_allowance
            || (old.shared_allowance.is_some() && old.schedule != list.schedule))
            && (old.is_modification_protected()
                || pomodoro::active_session(&tx)?.is_some_and(|session| {
                    session.block_list_id == old.id && session.locked_rounds_left() > 0
                }))
        {
            let mut expected = old.clone();
            expected.updated_at = list.updated_at;
            expected.shared_allowance.clone_from(&list.shared_allowance);
            let reduces_limit = old
                .shared_allowance
                .as_ref()
                .zip(list.shared_allowance.as_ref())
                .is_some_and(|(old, new)| new.minutes < old.minutes && new.validate().is_ok());
            if !reduces_limit || serde_json::to_value(&expected)? != serde_json::to_value(list)? {
                return Err(FocuserError::ProtectionActive(
                    "shared allowance is protected".into(),
                ));
            }
        }
        allowance::ensure_no_shared_conflict(&tx, Some(&old), list)?;
        if old.intentional_override != list.intentional_override {
            tx.execute(
                "DELETE FROM intentional_overrides WHERE list_id = ?1",
                [list.id.to_string()],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        }
        crate::shared_allowance::schedule_edited(&tx, &old, list, now)?;
        let json = serde_json::to_string(list)?;
        let rows = tx
            .execute(
                "UPDATE block_lists SET name = ?1, data = ?2, enabled = ?3, updated_at = ?4
                 WHERE id = ?5",
                rusqlite::params![
                    list.name,
                    json,
                    list.enabled,
                    list.updated_at.to_rfc3339(),
                    list.id.to_string(),
                ],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        if rows == 0 {
            return Err(FocuserError::BlockListNotFound(list.id.to_string()));
        }
        tx.commit()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        self.block_lists_changed();
        Ok(())
    }

    pub fn delete_block_list(&self, id: EntityId) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = conn
            .execute(
                "DELETE FROM block_lists WHERE id = ?1",
                rusqlite::params![id.to_string()],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        if rows == 0 {
            return Err(FocuserError::BlockListNotFound(id.to_string()));
        }
        self.block_lists_changed();
        Ok(())
    }

    pub fn get_block_list(&self, id: EntityId) -> Result<BlockList> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        read_block_list(&conn, id)
    }

    pub fn list_block_lists(&self) -> Result<Vec<BlockList>> {
        Ok(self.block_lists_snapshot()?.to_vec())
    }

    pub(crate) fn block_lists_snapshot(&self) -> Result<Arc<[BlockList]>> {
        let conn = self.conn_lock()?;
        // Read before selecting the rows. A commit racing the SELECT cannot
        // cause an older snapshot to be marked with a newer version.
        let version = data_version(&conn).ok();
        let mut cached = self.block_lists.lock().unwrap();
        if let Some(snapshot) = &*cached
            && version == Some(snapshot.data_version)
        {
            return Ok(Arc::clone(&snapshot.lists));
        }
        let mut stmt = conn
            .prepare_cached("SELECT data FROM block_lists ORDER BY created_at")
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let error = |e: rusqlite::Error| FocuserError::Database(e.to_string());
        let mut rows = stmt.query([]).map_err(error)?;
        let mut lists = Vec::new();
        while let Some(row) = rows.next().map_err(error)? {
            if let Ok(rusqlite::types::ValueRef::Text(json)) = row.get_ref(0)
                && let Ok(list) = serde_json::from_slice(json)
            {
                lists.push(list);
            }
        }
        let lists: Arc<[BlockList]> = lists.into();
        *cached = version.map(|data_version| BlockListSnapshot {
            data_version,
            lists: Arc::clone(&lists),
        });
        Ok(lists)
    }

    // ─── Unlock challenges ──────────────────────────────────

    /// The outstanding random-text challenge for a block list, stored as
    /// `fresh` if there is none yet. Asking twice returns the same text, so a
    /// second request cannot swap it out from under the one on screen.
    ///
    /// A list can carry two locks, a manual one and a scheduled one, each with
    /// its own length. A text left over from the other lock is replaced, so the
    /// short one cannot stand in for the long one.
    pub fn issue_unlock_challenge(&self, list_id: EntityId, fresh: &str) -> Result<String> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        conn.query_one(
            "INSERT INTO unlock_challenges (block_list_id, challenge) VALUES (?1, ?2)
             ON CONFLICT(block_list_id) DO UPDATE SET challenge = CASE
                 WHEN length(challenge) = length(excluded.challenge) THEN challenge
                 ELSE excluded.challenge END
             RETURNING challenge",
            rusqlite::params![list_id.to_string(), fresh],
            |row| row.get(0),
        )
        .map_err(|e| FocuserError::Database(e.to_string()))
    }

    /// Remove and return the outstanding challenge for a block list, if any.
    ///
    /// Single-use by construction: whether the caller's answer turns out
    /// right or wrong, the challenge is gone afterwards, so a wrong attempt
    /// cannot be retried against the same string and a right one cannot be
    /// replayed.
    pub fn take_unlock_challenge(&self, list_id: EntityId) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        match conn.query_one(
            "DELETE FROM unlock_challenges WHERE block_list_id = ?1 RETURNING challenge",
            rusqlite::params![list_id.to_string()],
            |row| row.get(0),
        ) {
            Ok(challenge) => Ok(Some(challenge)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(FocuserError::Database(e.to_string())),
        }
    }

    // ─── Settings ───────────────────────────────────────────

    /// Get a setting value by key.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.conn_lock()?
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")
            .and_then(|mut stmt| stmt.query_row([key], |row| row.get(0)))
            .optional()
            .map_err(|e| FocuserError::Database(e.to_string()))
    }

    /// Set a setting value (upsert).
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2 WHERE settings.value IS NOT ?2",
            rusqlite::params![key, value],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(())
    }

    /// Get a setting value, returning a default if not set.
    pub fn get_setting_or_default(&self, key: &str, default: &str) -> Result<String> {
        Ok(self
            .get_setting(key)?
            .unwrap_or_else(|| default.to_string()))
    }

    // ─── Statistics ─────────────────────────────────────────

    pub fn record_blocked_attempt(&self, domain_or_app: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let today = chrono::Utc::now().date_naive().to_string();
        conn.execute(
            "INSERT INTO statistics (domain_or_app, blocked_attempts, date)
             VALUES (?1, 1, ?2)
             ON CONFLICT(domain_or_app, date)
             DO UPDATE SET blocked_attempts = blocked_attempts + 1",
            rusqlite::params![domain_or_app, today],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(())
    }

    /// Write a statistics row for a given day. Exists for the dev server's
    /// `--seed`, which needs history that `record_blocked_attempt` cannot make.
    pub fn record_usage_on(
        &self,
        domain_or_app: &str,
        date: &str,
        attempts: i64,
        seconds: i64,
    ) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        conn.execute(
            "INSERT INTO statistics (domain_or_app, blocked_attempts, duration_seconds, date)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(domain_or_app, date)
             DO UPDATE SET blocked_attempts = ?2, duration_seconds = ?3",
            rusqlite::params![domain_or_app, attempts, seconds, date],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(())
    }

    // ─── Blocked Events (fine-grained timeline) ────────────

    /// Record an individual block event with a precise timestamp.
    pub fn record_blocked_event(&self, domain_or_app: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO blocked_events (domain_or_app, timestamp) VALUES (?1, ?2)",
            rusqlite::params![domain_or_app, now],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(())
    }

    /// Get blocked events in a time range (ISO 8601 timestamps).
    pub fn get_blocked_events(&self, from: &str, to: &str) -> Result<Vec<BlockedEvent>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let mut stmt = conn
            .prepare(
                "SELECT domain_or_app, timestamp FROM blocked_events
                 WHERE timestamp >= ?1 AND timestamp <= ?2
                 ORDER BY timestamp ASC",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let events = stmt
            .query_map(rusqlite::params![from, to], |row| {
                Ok(BlockedEvent {
                    domain_or_app: row.get(0)?,
                    timestamp: row.get(1)?,
                })
            })
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(events)
    }

    /// Delete blocked events older than the given number of days.
    pub fn cleanup_old_events(&self, keep_days: u32) -> Result<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(keep_days as i64)).to_rfc3339();
        let deleted = conn
            .execute(
                "DELETE FROM blocked_events WHERE timestamp < ?1",
                rusqlite::params![cutoff],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(deleted as u64)
    }

    pub fn get_stats(
        &self,
        from: chrono::NaiveDate,
        to: chrono::NaiveDate,
    ) -> Result<Vec<UsageStat>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Self::read_stats(&conn, from, to)
    }

    /// Read a range only when the caller's snapshot might have changed.
    /// The revision combines writes on this connection with external commits.
    /// Callers must keep the revision with the range and the connection.
    pub fn get_stats_if_changed(
        &self,
        from: chrono::NaiveDate,
        to: chrono::NaiveDate,
        known: Option<StatsRevision>,
    ) -> Result<(StatsRevision, Option<Vec<UsageStat>>)> {
        let conn = self.conn_lock()?;
        // Read this before SELECT so a concurrent external commit cannot
        // label an older snapshot with the newer revision.
        let revision = Self::stats_revision(&conn)?;
        let rows = if known == Some(revision) {
            None
        } else {
            Some(Self::read_stats(&conn, from, to)?)
        };
        Ok((revision, rows))
    }

    /// Dashboard-only projection. Extension reports can increment the exact
    /// host and a second tracking key, but only the exact host gets an event.
    /// Where events have expired, paired daily counters are ambiguous: keep
    /// the larger count instead of counting the potentially mirrored portion.
    pub fn dashboard_history_if_changed(
        &self,
        range: Option<(chrono::NaiveDate, chrono::NaiveDate)>,
        known: Option<StatsRevision>,
    ) -> Result<(StatsRevision, Option<Vec<UsageStat>>)> {
        let conn = self.conn_lock()?;
        let revision = Self::stats_revision(&conn)?;
        if known == Some(revision) {
            return Ok((revision, None));
        }

        let bounds = range.map(|(from, to)| (from.to_string(), to.to_string()));
        // Keep the range predicates indexable. Only the all-time ranking
        // needs to consider events outside the selected dates.
        let (dates, timestamps) = if range.is_some() {
            (
                "WHERE date BETWEEN ?1 AND ?2",
                "WHERE timestamp >= ?1 AND timestamp < date(?2, '+1 day')",
            )
        } else {
            ("", "")
        };
        let mut sql = format!(
            "WITH hosts AS (
                SELECT date, domain_or_app AS original,
                       CASE WHEN domain_or_app GLOB 'www.*.*'
                              AND domain_or_app NOT GLOB '*[^a-zA-Z0-9.-]*'
                            THEN substr(domain_or_app, 5) ELSE domain_or_app END AS name,
                       blocked_attempts, duration_seconds
                FROM statistics
                {dates}
            ), events AS (
                SELECT substr(timestamp, 1, 10) AS date, domain_or_app, count(*) AS attempts
                FROM blocked_events
                {timestamps}
                GROUP BY 1, 2
            ), daily AS (
                SELECT h.name, h.date, sum(h.duration_seconds) AS seconds,
                       sum(h.blocked_attempts) -
                       min(sum(CASE WHEN h.original != h.name THEN h.blocked_attempts ELSE 0 END),
                           sum(CASE WHEN h.original = h.name
                                    THEN max(0, h.blocked_attempts - coalesce(e.attempts, 0))
                                    ELSE 0 END)) AS attempts
                FROM hosts h LEFT JOIN events e ON e.date = h.date AND e.domain_or_app = h.original
                GROUP BY h.name, h.date
            )",
        );
        sql.push_str(if range.is_some() {
            " SELECT name, seconds, attempts, date FROM daily ORDER BY attempts DESC, name, date"
        } else {
            " SELECT name, sum(seconds), sum(attempts), '' FROM daily GROUP BY name HAVING sum(attempts)>0
              ORDER BY sum(attempts) DESC, sum(seconds) DESC, name LIMIT 10"
        });
        let mut stmt = conn
            .prepare_cached(&sql)
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(bounds.iter().flat_map(|(from, to)| [from, to])),
                |row| {
                    Ok(UsageStat {
                        domain_or_app: row.get(0)?,
                        duration_seconds: row.get(1)?,
                        blocked_attempts: row.get(2)?,
                        date: row.get::<_, String>(3)?.parse().unwrap_or_default(),
                    })
                },
            )
            .and_then(Iterator::collect)
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok((revision, Some(rows)))
    }

    fn stats_revision(conn: &Connection) -> Result<StatsRevision> {
        Ok((
            data_version(conn).map_err(|e| FocuserError::Database(e.to_string()))?,
            conn.total_changes(),
        ))
    }

    fn read_stats(
        conn: &Connection,
        from: chrono::NaiveDate,
        to: chrono::NaiveDate,
    ) -> Result<Vec<UsageStat>> {
        let mut stmt = conn
            .prepare(
                "SELECT domain_or_app, duration_seconds, blocked_attempts, date
                 FROM statistics
                 WHERE date >= ?1 AND date <= ?2
                 ORDER BY blocked_attempts DESC",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let stats = stmt
            .query_map(rusqlite::params![from.to_string(), to.to_string()], |row| {
                Ok(UsageStat {
                    domain_or_app: row.get(0)?,
                    duration_seconds: row.get(1)?,
                    blocked_attempts: row.get(2)?,
                    date: row
                        .get::<_, String>(3)?
                        .parse()
                        .unwrap_or(chrono::NaiveDate::default()),
                })
            })
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(stats)
    }

    pub fn get_total_blocked_today(&self) -> Result<u64> {
        self.get_total_blocked_on(chrono::Utc::now().date_naive())
    }

    pub fn get_total_blocked_on(&self, date: chrono::NaiveDate) -> Result<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let count: u64 = conn
            .query_row(
                "SELECT COALESCE(SUM(blocked_attempts), 0) FROM statistics WHERE date = ?1",
                rusqlite::params![date.to_string()],
                |row| row.get(0),
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(count)
    }

    /// Return one aggregate per recorded day without reading individual targets into memory.
    pub fn get_daily_activity_if_changed(
        &self,
        from: chrono::NaiveDate,
        to: chrono::NaiveDate,
        known: Option<StatsRevision>,
    ) -> Result<(StatsRevision, Option<Vec<DailyActivity>>)> {
        let conn = self.conn_lock()?;
        let revision = Self::stats_revision(&conn)?;
        if known == Some(revision) {
            return Ok((revision, None));
        }
        let mut stmt = conn
            .prepare_cached(
                "SELECT date, SUM(blocked_attempts), SUM(duration_seconds)
                 FROM statistics WHERE date BETWEEN ?1 AND ?2
                 GROUP BY date ORDER BY date",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(rusqlite::params![from.to_string(), to.to_string()], |row| {
                let date: String = row.get(0)?;
                let day = date.parse().map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;
                Ok((day, row.get(1)?, row.get(2)?))
            })
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = rows
            .collect::<rusqlite::Result<_>>()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok((revision, Some(rows)))
    }

    /// Delete statistics older than `keep_days` days. Returns the number
    /// of rows deleted.
    pub fn cleanup_old_statistics(&self, keep_days: u32) -> Result<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let cutoff = (chrono::Utc::now().date_naive() - chrono::Duration::days(keep_days as i64))
            .to_string();
        let stats_deleted = conn
            .execute(
                "DELETE FROM statistics WHERE date < ?1",
                rusqlite::params![cutoff],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        conn.execute("DELETE FROM statistics_activity WHERE date < ?1", [&cutoff])
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        // Also cleanup blocked events (timestamped, not date-based)
        let cutoff_ts =
            (chrono::Utc::now() - chrono::Duration::days(keep_days as i64)).to_rfc3339();
        let _ = conn.execute(
            "DELETE FROM blocked_events WHERE timestamp < ?1",
            rusqlite::params![cutoff_ts],
        );
        Ok(stats_deleted as u64)
    }

    /// Clear all settings (resets preferences to defaults).
    pub fn clear_settings(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        conn.execute("DELETE FROM settings", [])
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(())
    }

    /// Clear all statistics and blocked events.
    pub fn clear_all_statistics(&self) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.execute_batch(
            "DELETE FROM statistics; DELETE FROM statistics_activity; DELETE FROM blocked_events;",
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.commit()
            .map_err(|e| FocuserError::Database(e.to_string()))
    }

    /// Delete EVERYTHING: block lists, rules, schedules, exceptions,
    /// statistics, blocked events, settings. Full reset.
    pub fn delete_all_data(&self) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| FocuserError::Database(error.to_string()))?;
        configuration::ensure_replaceable(&tx, &configuration::read_lists(&tx)?)?;
        allowance::ensure_no_active_protection(&tx)?;
        tx.execute_batch(
            "DELETE FROM statistics;
             DELETE FROM statistics_activity;
             DELETE FROM blocked_events;
             DELETE FROM active_blocks;
             DELETE FROM block_lists;
             DELETE FROM settings;
             DELETE FROM unlock_challenges;
             DELETE FROM shared_allowance_usage;
             DELETE FROM shared_allowance_occurrences;
             DELETE FROM allowance_usage;
             DELETE FROM allowances;
             DELETE FROM intentional_overrides;
             DELETE FROM pomodoro_phases;
             DELETE FROM pomodoro_sessions;",
        )
        .map_err(|error| FocuserError::Database(error.to_string()))?;
        tx.commit()
            .map_err(|error| FocuserError::Database(error.to_string()))?;
        self.block_lists_changed();
        self.invalidate_active_session();
        Ok(())
    }

    /// Get blocked attempt count for a specific domain/app today.
    pub fn get_blocked_count_today(&self, domain_or_app: &str) -> Result<u64> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let today = chrono::Utc::now().date_naive().to_string();
        let count: u64 = conn
            .query_row(
                "SELECT COALESCE(blocked_attempts, 0) FROM statistics
                 WHERE domain_or_app = ?1 AND date = ?2",
                rusqlite::params![domain_or_app, today],
                |row| row.get(0),
            )
            .unwrap_or(0);
        Ok(count)
    }
}

fn read_block_list(conn: &Connection, id: EntityId) -> Result<BlockList> {
    let json: String = conn
        .query_row(
            "SELECT data FROM block_lists WHERE id = ?1",
            rusqlite::params![id.to_string()],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => FocuserError::BlockListNotFound(id.to_string()),
            _ => FocuserError::Database(e.to_string()),
        })?;
    let list: BlockList = serde_json::from_str(&json)?;
    Ok(list)
}

fn insert_block_list(conn: &Connection, list: &BlockList) -> Result<()> {
    let json = serde_json::to_string(list)?;
    conn.execute(
        "INSERT INTO block_lists (id, name, data, enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            list.id.to_string(),
            list.name,
            json,
            list.enabled,
            list.created_at.to_rfc3339(),
            list.updated_at.to_rfc3339(),
        ],
    )
    .map_err(|e| FocuserError::Database(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::BlockList;

    #[test]
    fn duplicate_block_list_copies_configuration_without_runtime_state() {
        use chrono::{NaiveTime, Weekday};
        use focuser_common::{
            allowance::{Allowance, AllowanceMatch, SharedAllowanceConfig},
            types::{
                AllowancePeriod, AppMatchType, AppRule, BreakConfig, ExceptionRule,
                IntentionalOverride, IntentionalOverrideProtection, Lock, Protection, Schedule,
                ScheduledProtection, TimeSlot, WebsiteRule,
            },
        };

        let db = Database::open_in_memory().unwrap();
        let mut source = BlockList::new("Work");
        source.websites.push(WebsiteRule::wildcard("*.example"));
        source.applications = vec![
            AppRule {
                id: new_id(),
                enabled: false,
                match_type: AppMatchType::ExecutableFolder {
                    path: r"C:\Games".into(),
                    include_subfolders: true,
                },
            },
            AppRule::window_title("Game"),
        ];
        source
            .exceptions
            .push(ExceptionRule::domain("docs.example"));
        source.schedule = Some(Schedule {
            id: new_id(),
            name: "Work hours".into(),
            enabled: true,
            time_slots: vec![TimeSlot {
                day: Weekday::Mon,
                start: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                end: NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
            }],
        });
        source.breaks = Some(BreakConfig::Allowance {
            allowed_minutes: 3,
            period: AllowancePeriod::PerHour,
            track_active_only: false,
        });
        source.shared_allowance = Some(SharedAllowanceConfig { minutes: 4 });
        let config = IntentionalOverride {
            enabled: false,
            question: "What is the goal?".into(),
            answer_hash: IntentionalOverride::hash_answer("Finish the report").unwrap(),
        };
        source.intentional_override = Some(config.clone());

        source.lock = Some(Lock::RandomText { length: 30 });
        source.protection = Some(Protection::for_duration(60));
        source.scheduled_protection = Some(ScheduledProtection {
            lock: source.lock.clone(),
        });
        source.intentional_override_protection = Some(Box::new(IntentionalOverrideProtection {
            id: new_id(),
            protection: Protection::for_duration(60),
            lock: source.lock.clone(),
        }));
        let expiry = source.protection.as_ref().unwrap().expires_at;
        source.schedule_unlocked_until = expiry;
        source.manual_edit_until = expiry;
        source.scheduled_edit_until = expiry;
        db.create_block_list(&source).unwrap();

        let allowance = Allowance::new(AllowanceMatch::Domain("global.test".into()), 300, true);
        db.create_allowance(&allowance).unwrap();
        db.increment_allowance_usage(allowance.id, 123).unwrap();
        db.set_setting("test preference", "keep").unwrap();
        db.issue_unlock_challenge(source.id, "test challenge")
            .unwrap();
        db.save_site_grant(source.id, &config, "granted.example", i64::MAX, 0)
            .unwrap();
        db.conn_lock()
            .unwrap()
            .execute(
                "INSERT INTO shared_allowance_usage VALUES (?1, 100, '[[100,160]]')",
                [source.id.to_string()],
            )
            .unwrap();

        db.duplicate_block_list(source.id, "  Work (Copy)  ")
            .unwrap();
        let lists = db.list_block_lists().unwrap();
        let mut copy = lists[1].clone();
        assert_ne!(source.id, copy.id);
        assert_eq!(copy.name, "Work (Copy)");
        assert_eq!(copy.enabled, source.enabled);
        assert!(!copy.has_active_protection());
        assert!(
            copy.lock.is_none() && copy.protection.is_none() && copy.scheduled_protection.is_none()
        );
        assert!(copy.intentional_override_protection.is_none());
        assert!(
            copy.schedule_unlocked_until.is_none()
                && copy.manual_edit_until.is_none()
                && copy.scheduled_edit_until.is_none()
        );
        assert_eq!(copy.shared_allowance, source.shared_allowance);
        assert_eq!(
            serde_json::to_value(&copy.breaks).unwrap(),
            serde_json::to_value(&source.breaks).unwrap()
        );
        assert_eq!(copy.intentional_override, source.intentional_override);
        assert!(
            copy.intentional_override
                .as_ref()
                .unwrap()
                .accepts("finish the report")
        );
        assert_ne!(
            copy.schedule.as_ref().unwrap().id,
            source.schedule.as_ref().unwrap().id
        );
        let mut schedule = copy.schedule.clone().unwrap();
        schedule.id = source.schedule.as_ref().unwrap().id;
        assert_eq!(Some(schedule), source.schedule);

        let mut websites = copy.websites.clone();
        let mut applications = copy.applications.clone();
        let mut exceptions = copy.exceptions.clone();
        for (old, new) in source.websites.iter().zip(&mut websites) {
            assert_ne!(old.id, new.id);
            new.id = old.id;
        }
        for (old, new) in source.applications.iter().zip(&mut applications) {
            assert_ne!(old.id, new.id);
            new.id = old.id;
        }
        for (old, new) in source.exceptions.iter().zip(&mut exceptions) {
            assert_ne!(old.id, new.id);
            new.id = old.id;
        }
        assert_eq!(websites, source.websites);
        assert_eq!(
            serde_json::to_value(applications).unwrap(),
            serde_json::to_value(&source.applications).unwrap(),
        );
        assert_eq!(exceptions, source.exceptions);

        assert_eq!(db.shared_used(source.id, 100).unwrap(), 60);
        assert_eq!(db.shared_used(copy.id, 100).unwrap(), 0);
        let grants = db.unexpired_site_grants(0).unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].0, source.id.to_string());
        assert!(db.take_unlock_challenge(copy.id).unwrap().is_none());
        assert_eq!(
            db.take_unlock_challenge(source.id).unwrap().as_deref(),
            Some("test challenge")
        );
        assert_eq!(db.list_allowances().unwrap().len(), 1);
        assert_eq!(db.get_allowance_used_today(allowance.id).unwrap(), 123);
        assert_eq!(
            db.get_setting("test preference").unwrap().as_deref(),
            Some("keep")
        );

        copy.websites.clear();
        copy.applications.clear();
        copy.exceptions.clear();
        copy.schedule = None;
        db.update_block_list(&copy).unwrap();
        assert_eq!(
            serde_json::to_value(db.get_block_list(source.id).unwrap()).unwrap(),
            serde_json::to_value(source).unwrap(),
        );
    }

    #[test]
    fn duplicate_block_list_preserves_order_and_rolls_back_failed_insert() {
        let db = Database::open_in_memory().unwrap();
        let source = BlockList::new("Fócus");
        db.create_block_list(&source).unwrap();
        let mut future = BlockList::new("Later");
        future.created_at += chrono::Duration::days(1);
        db.create_block_list(&future).unwrap();

        let ids = || {
            db.list_block_lists()
                .unwrap()
                .iter()
                .map(|list| list.id)
                .collect::<Vec<_>>()
        };
        let initial_order = ids();
        assert!(matches!(
            db.duplicate_block_list(source.id, "  FÓCUS  "),
            Err(FocuserError::InvalidConfig(_))
        ));
        assert!(matches!(
            db.duplicate_block_list(source.id, "  "),
            Err(FocuserError::InvalidConfig(_))
        ));
        assert!(matches!(
            db.duplicate_block_list(EntityId::nil(), "Missing"),
            Err(FocuserError::BlockListNotFound(_))
        ));
        assert_eq!(ids(), initial_order);

        // FAIL in an AFTER trigger leaves the inserted row in the transaction.
        // Verify that dropping the failed transaction removes it on disk.
        db.conn_lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_copy AFTER INSERT ON block_lists
             WHEN NEW.name = 'Rejected' BEGIN SELECT RAISE(FAIL, 'rejected'); END;",
            )
            .unwrap();
        assert!(db.duplicate_block_list(source.id, "Rejected").is_err());
        let count: u32 = db
            .conn_lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM block_lists", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);

        db.duplicate_block_list(source.id, "Allowed").unwrap();
        let lists = db.list_block_lists().unwrap();
        assert_eq!(&ids()[..initial_order.len()], initial_order);
        assert_eq!(lists[2].name, "Allowed");
    }

    #[test]
    fn dashboard_history_groups_hosts_without_counting_tracking_aliases_twice() {
        let db = Database::open_in_memory().unwrap();
        let today = chrono::Utc::now().date_naive();
        let old = today.pred_opt().unwrap();
        db.record_usage_on("example.com", &today.to_string(), 2, 4)
            .unwrap();
        db.record_usage_on("www.example.com", &today.to_string(), 1, 5)
            .unwrap();
        db.record_blocked_event("example.com").unwrap();
        db.record_blocked_event("www.example.com").unwrap();
        db.record_usage_on("www.example.com", &old.to_string(), 3, 0)
            .unwrap();
        db.record_usage_on("example.com", &old.to_string(), 3, 0)
            .unwrap();
        db.record_usage_on("other.example.com", &old.to_string(), 1, 0)
            .unwrap();

        let (_, daily) = db
            .dashboard_history_if_changed(Some((today, today)), None)
            .unwrap();
        let daily = daily.unwrap();
        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].domain_or_app, "example.com");
        assert_eq!(daily[0].blocked_attempts, 2);
        assert_eq!(daily[0].duration_seconds, 9);

        let (revision, ranking) = db.dashboard_history_if_changed(None, None).unwrap();
        let ranking = ranking.unwrap();
        assert_eq!(ranking[0].blocked_attempts, 5);
        assert_eq!(ranking[1].domain_or_app, "other.example.com");
        assert!(
            db.dashboard_history_if_changed(None, Some(revision))
                .unwrap()
                .1
                .is_none()
        );
        assert_eq!(db.get_stats(today, today).unwrap().len(), 2);
    }

    #[test]
    fn statistics_revision_covers_local_and_external_writes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stats.db");
        let reader = Database::open(&path).unwrap();
        let writer = Database::open(&path).unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();

        let (initial, rows) = reader.get_stats_if_changed(date, date, None).unwrap();
        assert!(rows.unwrap().is_empty());
        assert!(
            reader
                .get_stats_if_changed(date, date, Some(initial))
                .unwrap()
                .1
                .is_none()
        );

        reader
            .record_usage_on("example.test", &date.to_string(), 2, 10)
            .unwrap();
        let (local, rows) = reader
            .get_stats_if_changed(date, date, Some(initial))
            .unwrap();
        assert_eq!(rows.unwrap()[0].blocked_attempts, 2);
        writer
            .record_usage_on("example.test", &date.to_string(), 3, 10)
            .unwrap();
        let (external, rows) = reader
            .get_stats_if_changed(date, date, Some(local))
            .unwrap();
        assert_eq!(rows.unwrap()[0].blocked_attempts, 3);
        assert_eq!(reader.get_total_blocked_on(date).unwrap(), 3);
        writer.clear_all_statistics().unwrap();
        let (_, rows) = reader
            .get_stats_if_changed(date, date, Some(external))
            .unwrap();
        assert!(rows.unwrap().is_empty());
    }

    #[test]
    fn scheduled_protection_and_bypass_survive_reopening_database() {
        use chrono::Datelike;
        use focuser_common::types::{Schedule, ScheduledProtection, TimeSlot, new_id};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scheduled.db");
        let mut list = BlockList::new("Scheduled");
        list.schedule = Some(Schedule {
            id: new_id(),
            name: "Today".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                chrono::Local::now().weekday(),
                chrono::NaiveTime::MIN,
                chrono::NaiveTime::MIN,
            )],
        });
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        {
            let db = Database::open(&path).unwrap();
            db.create_block_list(&list).unwrap();
        }
        {
            let engine = crate::BlockEngine::new(Database::open(&path).unwrap()).unwrap();
            assert!(engine.is_block_list_protected(list.id));
            assert!(engine.has_service_protection());
            assert_eq!(engine.active_protection_info().len(), 1);
            list.schedule_unlocked_until = list.effective_protection().unwrap().expires_at;
            engine.db().update_block_list(&list).unwrap();
        }
        {
            let engine = crate::BlockEngine::new(Database::open(&path).unwrap()).unwrap();
            assert!(!engine.is_block_list_protected(list.id));
            assert!(!engine.has_service_protection());
            assert!(engine.active_protection_info().is_empty());
        }
    }

    #[test]
    fn existing_database_records_default_to_no_scheduled_protection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        let list = BlockList::new("Legacy");
        {
            let db = Database::open(&path).unwrap();
            db.create_block_list(&list).unwrap();
            let mut legacy = serde_json::to_value(&list).unwrap();
            legacy
                .as_object_mut()
                .unwrap()
                .remove("scheduled_protection");
            legacy
                .as_object_mut()
                .unwrap()
                .remove("schedule_unlocked_until");
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE block_lists SET data = ?1 WHERE id = ?2",
                    rusqlite::params![legacy.to_string(), list.id.to_string()],
                )
                .unwrap();
        }
        let db = Database::open(&path).unwrap();
        let loaded = db.get_block_list(list.id).unwrap();
        assert!(loaded.scheduled_protection.is_none());
        assert!(loaded.schedule_unlocked_until.is_none());
        assert!(!loaded.is_modification_protected());
        db.update_block_list(&loaded).unwrap();
        assert_eq!(db.get_block_list(list.id).unwrap().name, "Legacy");
    }

    #[test]
    fn test_crud_block_list() {
        let db = Database::open_in_memory().unwrap();
        let list = BlockList::new("Social Media");

        db.create_block_list(&list).unwrap();
        let fetched = db.get_block_list(list.id).unwrap();
        assert_eq!(fetched.name, "Social Media");

        let all = db.list_block_lists().unwrap();
        assert_eq!(all.len(), 1);

        db.delete_block_list(list.id).unwrap();
        let all = db.list_block_lists().unwrap();
        assert_eq!(all.len(), 0);
    }

    #[test]
    fn test_settings() {
        let db = Database::open_in_memory().unwrap();

        // Not set → None
        assert_eq!(db.get_setting("missing").unwrap(), None);

        // Default fallback
        assert_eq!(db.get_setting_or_default("missing", "42").unwrap(), "42");

        // Set and get
        db.set_setting("grace_period", "60").unwrap();
        assert_eq!(db.get_setting("grace_period").unwrap(), Some("60".into()));

        // Repeating a save must not invalidate unchanged dashboard data.
        let revision = Database::stats_revision(&db.conn_lock().unwrap()).unwrap();
        db.set_setting("grace_period", "60").unwrap();
        assert_eq!(
            Database::stats_revision(&db.conn_lock().unwrap()).unwrap(),
            revision
        );

        // Upsert
        db.set_setting("grace_period", "120").unwrap();
        assert_eq!(db.get_setting("grace_period").unwrap(), Some("120".into()));
    }

    #[test]
    fn test_statistics() {
        let db = Database::open_in_memory().unwrap();
        db.record_blocked_attempt("reddit.com").unwrap();
        db.record_blocked_attempt("reddit.com").unwrap();
        db.record_blocked_attempt("twitter.com").unwrap();

        let total = db.get_total_blocked_today().unwrap();
        assert_eq!(total, 3);
    }

    #[test]
    fn all_time_ranking_includes_usage_outside_statistics_range() {
        let db = Database::open_in_memory().unwrap();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        for (target, date, attempts, seconds) in [
            ("example.com", today, 4, 35),
            ("example.com", today.pred_opt().unwrap(), 1, 60),
            ("editor.exe", today, 3, 90000),
            ("usage-only.test", today, 0, 3600),
        ] {
            db.record_usage_on(target, &date.to_string(), attempts, seconds)
                .unwrap();
        }
        let (_, all_time) = db.dashboard_history_if_changed(None, None).unwrap();
        let all_time = all_time.unwrap();
        assert_eq!(all_time.len(), 2);
        assert_eq!(
            (
                all_time[0].domain_or_app.as_str(),
                all_time[0].blocked_attempts,
                all_time[0].duration_seconds
            ),
            ("example.com", 5, 95)
        );
        assert_eq!(all_time[1].duration_seconds, 90000);
        let (_, today_only) = db
            .dashboard_history_if_changed(Some((today, today)), None)
            .unwrap();
        assert_eq!(today_only.unwrap()[0].duration_seconds, 35);
    }

    #[test]
    fn daily_activity_aggregates_only_days_in_range() {
        let db = Database::open_in_memory().unwrap();
        let first = chrono::NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let last = first + chrono::Days::new(6);
        for (target, day, attempts, seconds) in [
            ("example.test", first - chrono::Days::new(1), 100, 500),
            ("example.test", first, 2, 20),
            ("editor.exe", first, 3, 40),
            ("example.test", last, 4, 10),
            ("example.test", last + chrono::Days::new(1), 100, 500),
        ] {
            db.record_usage_on(target, &day.to_string(), attempts, seconds)
                .unwrap();
        }
        let (revision, days) = db.get_daily_activity_if_changed(first, last, None).unwrap();
        assert_eq!(days.unwrap(), vec![(first, 5, 60), (last, 4, 10)]);
        assert_eq!(
            db.get_daily_activity_if_changed(first, last, Some(revision))
                .unwrap(),
            (revision, None),
        );
    }

    #[test]
    fn allowance_unlock_challenge_requires_committed_issue_and_consumption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("challenge.db");
        let db = Database::open(&path).unwrap();
        let id = new_id();
        db.conn_lock()
            .unwrap()
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        db.issue_unlock_challenge(id, "first").unwrap();
        let reader = Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT * FROM unlock_challenges")
            .unwrap();
        assert!(db.issue_unlock_challenge(id, "longer").is_err());
        assert!(db.take_unlock_challenge(id).is_err());
        reader.execute_batch("COMMIT").unwrap();
        assert_eq!(
            db.take_unlock_challenge(id).unwrap().as_deref(),
            Some("first")
        );
        assert_eq!(db.take_unlock_challenge(id).unwrap(), None);
    }

    #[test]
    fn unlock_challenge_is_single_use_and_per_list() {
        let db = Database::open_in_memory().unwrap();
        let a = focuser_common::types::new_id();
        let b = focuser_common::types::new_id();

        assert_eq!(db.take_unlock_challenge(a).unwrap(), None);

        db.issue_unlock_challenge(a, "abc123").unwrap();
        db.issue_unlock_challenge(b, "xyz789").unwrap();

        // Taking it once returns the value...
        assert_eq!(db.take_unlock_challenge(a).unwrap(), Some("abc123".into()));
        // ...and a second take finds nothing, whether the first answer was
        // right or wrong — this is what makes a challenge single-use.
        assert_eq!(db.take_unlock_challenge(a).unwrap(), None);

        // A separate list's challenge is unaffected.
        assert_eq!(db.take_unlock_challenge(b).unwrap(), Some("xyz789".into()));
    }

    #[test]
    fn asking_again_returns_the_challenge_already_out() {
        // The screen asked twice (React runs effects twice in development)
        // and showed the first answer while the second replaced it here.
        let db = Database::open_in_memory().unwrap();
        let id = focuser_common::types::new_id();

        assert_eq!(db.issue_unlock_challenge(id, "first").unwrap(), "first");
        assert_eq!(db.issue_unlock_challenge(id, "again").unwrap(), "first");
        assert_eq!(db.take_unlock_challenge(id).unwrap(), Some("first".into()));

        // Once answered, the next one is fresh.
        assert_eq!(db.issue_unlock_challenge(id, "third").unwrap(), "third");

        // Another length means the list's other lock is asking. The short text
        // left over must not be the answer to the long one.
        let longer = "a much longer text";
        assert_eq!(db.issue_unlock_challenge(id, longer).unwrap(), longer);
    }

    #[test]
    fn unlock_challenge_survives_a_fresh_connection_to_the_same_file() {
        // `protect unlock` runs in its own process, so the challenge the app
        // issued must live in the file, not in any in-process state.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("focuser.db");
        let id = focuser_common::types::new_id();

        {
            let db = Database::open(&path).unwrap();
            db.issue_unlock_challenge(id, "persisted").unwrap();
        }
        {
            let db = Database::open(&path).unwrap();
            assert_eq!(
                db.take_unlock_challenge(id).unwrap(),
                Some("persisted".into())
            );
        }
    }
}
