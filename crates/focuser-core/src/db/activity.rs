//! Persist measured activity independently of allowance budgets.
use chrono::{DateTime, TimeZone};
use focuser_common::error::{FocuserError, Result};
use rusqlite::{OptionalExtension, params};

use super::Database;
use crate::allowance::{activity_slices, interval_seconds, merge_usage_interval};

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}

impl Database {
    pub(crate) fn record_active_usage<T: TimeZone>(
        &self,
        target: &str,
        now: &DateTime<T>,
        seconds: u32,
    ) -> Result<()> {
        let to = now.timestamp();
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        for (day, from, to) in activity_slices(now, to - i64::from(seconds), to) {
            let day = day.to_string();
            let raw: Option<String> = tx
                .prepare_cached("SELECT intervals FROM statistics_activity WHERE date=?1")
                .map_err(db_error)?
                .query_row([&day], |row| row.get(0))
                .optional()
                .map_err(db_error)?;
            let mut intervals = match raw {
                Some(raw) => serde_json::from_str(&raw)?,
                None => Vec::new(),
            };
            let before = interval_seconds(&intervals);
            merge_usage_interval(&mut intervals, from, to, 0);
            let added = interval_seconds(&intervals) - before;
            if added == 0 {
                continue;
            }
            // The first measured target to claim a second keeps it. Parallel
            // extension and foreground reports cannot inflate the day's total.
            tx.prepare_cached(
                "INSERT INTO statistics_activity VALUES (?1,?2)
                 ON CONFLICT(date) DO UPDATE SET intervals=excluded.intervals",
            )
            .map_err(db_error)?
            .execute(params![day, serde_json::to_string(&intervals)?])
            .map_err(db_error)?;
            tx.prepare_cached(
                "INSERT INTO statistics (domain_or_app, date, duration_seconds) VALUES (?1,?2,?3)
                 ON CONFLICT(domain_or_app,date)
                 DO UPDATE SET duration_seconds=duration_seconds+excluded.duration_seconds",
            )
            .map_err(db_error)?
            .execute(params![target, day, added])
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)
    }
}
