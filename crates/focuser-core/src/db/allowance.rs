use chrono::{DateTime, NaiveDate, Utc};
use focuser_common::allowance::{Allowance, AllowanceMatch, AllowanceStatus};
use focuser_common::error::{FocuserError, Result};
use focuser_common::types::{EntityId, Lock};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

use super::Database;

/// Stored with the allowance, outside its browser-facing representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowanceProtection {
    pub challenge_id: EntityId,
    pub started_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub lock: Option<Lock>,
}

impl AllowanceProtection {
    pub fn is_active(&self) -> bool {
        self.expires_at
            .is_none_or(|end| focuser_common::blocking_time::utc_now() < end)
    }
}

pub(super) struct AppAllowanceSnapshot {
    day: NaiveDate,
    revision: (i64, u64),
    rows: Arc<[AllowanceStatus]>,
}

impl Database {
    pub fn create_allowance(&self, a: &Allowance) -> Result<()> {
        let conn = self.conn_lock()?;
        insert_allowance(&conn, a)
    }

    pub fn update_allowance(&self, a: &Allowance) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        ensure_unprotected(&tx, a.id)?;
        let rows = tx
            .execute(
                "UPDATE allowances SET
                    match_type = ?1,
                    match_value = ?2,
                    daily_limit_secs = ?3,
                    strict_mode = ?4,
                    enabled = ?5
                 WHERE id = ?6",
                params![
                    a.target.kind_str(),
                    a.target.value_str(),
                    a.daily_limit_secs as i64,
                    a.strict_mode as i64,
                    a.enabled as i64,
                    a.id.to_string(),
                ],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        if rows == 0 {
            return Err(FocuserError::Database(format!(
                "allowance {} not found",
                a.id
            )));
        }
        tx.commit().map_err(db_error)
    }

    pub fn delete_allowance(&self, id: EntityId) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        ensure_unprotected(&tx, id)?;
        if let Some(scope) = read_protection(&tx, id)? {
            tx.execute(
                "DELETE FROM unlock_challenges WHERE block_list_id = ?1",
                [scope.challenge_id.to_string()],
            )
            .map_err(db_error)?;
        }
        tx.execute(
            "DELETE FROM allowance_usage WHERE allowance_id = ?1",
            params![id.to_string()],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.execute(
            "DELETE FROM allowances WHERE id = ?1",
            params![id.to_string()],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.commit().map_err(db_error)
    }

    pub fn allowance_protection(&self, id: EntityId) -> Result<Option<AllowanceProtection>> {
        let conn = self.conn_lock()?;
        Ok(read_protection(&conn, id)?.filter(AllowanceProtection::is_active))
    }

    pub fn allowance_protections(&self) -> Result<BTreeMap<EntityId, AllowanceProtection>> {
        let conn = self.conn_lock()?;
        read_protections(&conn)
    }

    pub fn has_active_allowance_protection(&self) -> Result<bool> {
        Ok(self
            .allowance_protections()?
            .values()
            .any(AllowanceProtection::is_active))
    }

    pub fn protect_allowance(&self, id: EntityId, protection: &AllowanceProtection) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let previous = read_protection(&tx, id)?;
        if previous
            .as_ref()
            .is_some_and(AllowanceProtection::is_active)
        {
            return Err(protected());
        }
        let updated = tx
            .execute(
                "UPDATE allowances SET protection = ?1 WHERE id = ?2 AND enabled != 0",
                params![serde_json::to_string(protection)?, id.to_string()],
            )
            .map_err(db_error)?;
        if updated == 0 {
            return Err(FocuserError::InvalidConfig(
                "enable the allowance before locking it".into(),
            ));
        }
        if let Some(previous) = previous {
            tx.execute(
                "DELETE FROM unlock_challenges WHERE block_list_id = ?1",
                [previous.challenge_id.to_string()],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)
    }

    /// Confirm only the commitment that was verified, even if a different
    /// process replaced the configuration between authorization and confirmation.
    pub fn unlock_allowance(&self, id: EntityId, expected: &AllowanceProtection) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        if !expected.is_active() || read_protection(&tx, id)?.as_ref() != Some(expected) {
            return Err(protected());
        }
        tx.execute(
            "UPDATE allowances SET protection = NULL WHERE id = ?1",
            [id.to_string()],
        )
        .map_err(db_error)?;
        tx.execute(
            "DELETE FROM unlock_challenges WHERE block_list_id = ?1",
            [expected.challenge_id.to_string()],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)
    }

    /// Read both sides of the daily limit in one statement. Another process
    /// may spend or reset a budget without updating this process's tracker.
    pub(crate) fn domain_budgets(&self, day: chrono::NaiveDate) -> Result<Vec<(String, bool)>> {
        let conn = self.conn_lock()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT a.match_value, COALESCE(u.used_secs, 0) >= a.daily_limit_secs
                 FROM allowances a LEFT JOIN allowance_usage u
                   ON u.allowance_id = a.id AND u.usage_date = ?1
                 WHERE a.enabled != 0 AND a.match_type = 'domain'
                 ORDER BY a.created_at",
            )
            .map_err(db_error)?;
        stmt.query_map([day.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_error)
    }

    pub fn list_allowances(&self) -> Result<Vec<Allowance>> {
        let conn = self.conn_lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, match_type, match_value, daily_limit_secs,
                        strict_mode, enabled, created_at
                 FROM allowances
                 ORDER BY created_at ASC",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = stmt
            .query_map([], row_to_allowance)
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }

    pub fn get_allowance(&self, id: EntityId) -> Result<Option<Allowance>> {
        let conn = self.conn_lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, match_type, match_value, daily_limit_secs,
                        strict_mode, enabled, created_at
                 FROM allowances WHERE id = ?1",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        stmt.query_row(params![id.to_string()], row_to_allowance)
            .optional()
            .map_err(|e| FocuserError::Database(e.to_string()))
    }

    /// Increment today's used_secs for an allowance. Upserts the row if needed.
    pub fn increment_allowance_usage(&self, id: EntityId, add_secs: u32) -> Result<u32> {
        self.increment_allowance_usage_on(
            id,
            add_secs,
            focuser_common::blocking_time::local_now().date_naive(),
        )
    }

    pub(crate) fn increment_allowance_usage_on(
        &self,
        id: EntityId,
        add_secs: u32,
        day: NaiveDate,
    ) -> Result<u32> {
        let conn = self.conn_lock()?;
        let today = day.to_string();
        conn.execute(
            "INSERT INTO allowance_usage (allowance_id, usage_date, used_secs)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(allowance_id, usage_date)
             DO UPDATE SET used_secs = used_secs + ?3",
            params![id.to_string(), today, add_secs as i64],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        let used: i64 = conn
            .query_row(
                "SELECT used_secs FROM allowance_usage
                 WHERE allowance_id = ?1 AND usage_date = ?2",
                params![id.to_string(), today],
                |row| row.get(0),
            )
            .unwrap_or(0);
        Ok(used.max(0) as u32)
    }

    pub fn get_allowance_used_today(&self, id: EntityId) -> Result<u32> {
        self.get_allowance_used_on(id, focuser_common::blocking_time::local_now().date_naive())
    }

    pub(crate) fn get_allowance_used_on(&self, id: EntityId, day: NaiveDate) -> Result<u32> {
        let conn = self.conn_lock()?;
        let today = day.to_string();
        let used: i64 = conn
            .query_row(
                "SELECT used_secs FROM allowance_usage
                 WHERE allowance_id = ?1 AND usage_date = ?2",
                params![id.to_string(), today],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .unwrap_or(0);
        Ok(used.max(0) as u32)
    }

    pub fn reset_allowance_usage_today(&self, id: EntityId) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        ensure_unprotected(&tx, id)?;
        let today = focuser_common::blocking_time::local_now()
            .date_naive()
            .to_string();
        tx.execute(
            "DELETE FROM allowance_usage
             WHERE allowance_id = ?1 AND usage_date = ?2",
            params![id.to_string(), today],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        tx.commit().map_err(db_error)
    }

    pub fn list_allowance_statuses(&self) -> Result<Vec<AllowanceStatus>> {
        let conn = self.conn_lock()?;
        Self::allowance_statuses_on(
            &conn,
            focuser_common::blocking_time::local_now().date_naive(),
            false,
        )
    }

    pub fn app_allowance_statuses_on(&self, day: NaiveDate) -> Result<Arc<[AllowanceStatus]>> {
        let conn = self.conn_lock()?;
        // data_version observes other connections; total_changes also notices
        // edits and usage written by this resident, including configuration imports.
        let revision = (
            super::data_version(&conn).map_err(db_error)?,
            conn.total_changes(),
        );
        let mut snapshot = self
            .app_allowances
            .lock()
            .map_err(|error| FocuserError::Database(error.to_string()))?;
        if let Some(cached) = snapshot.as_ref()
            && cached.day == day
            && cached.revision == revision
        {
            return Ok(cached.rows.clone());
        }
        let rows: Arc<[AllowanceStatus]> = Self::allowance_statuses_on(&conn, day, true)?.into();
        *snapshot = Some(AppAllowanceSnapshot {
            day,
            revision,
            rows: rows.clone(),
        });
        Ok(rows)
    }

    /// Keep known exhausted policies enforceable during a transient read failure.
    pub fn last_app_allowance_statuses_on(&self, day: NaiveDate) -> Arc<[AllowanceStatus]> {
        self.app_allowances
            .lock()
            .ok()
            .and_then(|snapshot| {
                snapshot
                    .as_ref()
                    .filter(|cached| cached.day == day)
                    .map(|cached| cached.rows.clone())
            })
            .unwrap_or_default()
    }

    fn allowance_statuses_on(
        conn: &Connection,
        day: NaiveDate,
        apps_only: bool,
    ) -> Result<Vec<AllowanceStatus>> {
        let mut stmt = conn
            .prepare_cached(
                "SELECT a.id, a.match_type, a.match_value, a.daily_limit_secs, a.strict_mode,
                    a.enabled, a.created_at, COALESCE(u.used_secs, 0)
             FROM allowances a LEFT JOIN allowance_usage u
                ON u.allowance_id = a.id AND u.usage_date = ?1
             WHERE NOT ?2 OR (a.enabled != 0 AND a.match_type IN ('app', 'app_path', 'app_title', 'app_folder', 'app_tree'))
             ORDER BY a.created_at, a.id",
            )
            .map_err(db_error)?;
        stmt.query_map(params![day.to_string(), apps_only], |row| {
            let used: i64 = row.get(7)?;
            Ok(AllowanceStatus::new(
                row_to_allowance(row)?,
                used.clamp(0, u32::MAX as i64) as u32,
            ))
        })
        .map_err(db_error)
        .map(|rows| rows.filter_map(std::result::Result::ok).collect())
    }

    pub(crate) fn record_app_allowance_usage(
        &self,
        day: NaiveDate,
        seconds: u32,
        allowance: &Allowance,
    ) -> Result<Option<u32>> {
        let conn = self.conn_lock()?;
        conn.prepare_cached(
            "INSERT INTO allowance_usage (allowance_id, usage_date, used_secs)
             SELECT id, ?1, MIN(?2, daily_limit_secs) FROM allowances
             WHERE id = ?3 AND enabled != 0 AND match_type = ?4 AND match_value = ?5
               AND strict_mode = ?6 AND daily_limit_secs = ?7
             ON CONFLICT(allowance_id, usage_date) DO UPDATE
             SET used_secs = MIN(used_secs + ?2, (SELECT daily_limit_secs FROM allowances WHERE id = ?3))
             WHERE used_secs < (SELECT daily_limit_secs FROM allowances WHERE id = ?3)
             RETURNING used_secs",
        ).map_err(db_error)?.query_row(
            params![day.to_string(), seconds, allowance.id.to_string(),
                allowance.target.kind_str(), allowance.target.value_str(),
                allowance.strict_mode, allowance.daily_limit_secs],
            |row| row.get(0),
        ).optional().map_err(db_error)
    }

    /// Delete usage rows older than `keep_days`.
    pub fn cleanup_old_allowance_usage(&self, keep_days: u32) -> Result<u64> {
        let conn = self.conn_lock()?;
        let cutoff = (focuser_common::blocking_time::local_now().date_naive()
            - chrono::Duration::days(keep_days as i64))
        .to_string();
        let deleted = conn
            .execute(
                "DELETE FROM allowance_usage WHERE usage_date < ?1",
                params![cutoff],
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        Ok(deleted as u64)
    }

    /// Per-day usage for one allowance over the last N days (for stats).
    pub fn get_allowance_usage_history(
        &self,
        id: EntityId,
        days: u32,
    ) -> Result<Vec<(String, u32)>> {
        let conn = self.conn_lock()?;
        let cutoff = (focuser_common::blocking_time::local_now().date_naive()
            - chrono::Duration::days(days as i64))
        .to_string();
        let mut stmt = conn
            .prepare(
                "SELECT usage_date, used_secs FROM allowance_usage
                 WHERE allowance_id = ?1 AND usage_date >= ?2
                 ORDER BY usage_date ASC",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(params![id.to_string(), cutoff], |row| {
                let date: String = row.get(0)?;
                let secs: i64 = row.get(1)?;
                Ok((date, secs.max(0) as u32))
            })
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }
}

fn read_protection(conn: &Connection, id: EntityId) -> Result<Option<AllowanceProtection>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT protection FROM allowances WHERE id = ?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?
        .flatten();
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(super) fn read_protections(
    conn: &Connection,
) -> Result<BTreeMap<EntityId, AllowanceProtection>> {
    let mut stmt = conn
        .prepare("SELECT id, protection FROM allowances WHERE protection IS NOT NULL")
        .map_err(db_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(db_error)?;
    rows.map(|row| {
        let (id, raw) = row.map_err(db_error)?;
        let id = id
            .parse()
            .map_err(|error: uuid::Error| FocuserError::Database(error.to_string()))?;
        Ok((id, serde_json::from_str(&raw)?))
    })
    .collect()
}

pub(super) fn ensure_no_active_protection(conn: &Connection) -> Result<()> {
    if read_protections(conn)?
        .values()
        .any(AllowanceProtection::is_active)
    {
        return Err(protected());
    }
    Ok(())
}

fn ensure_unprotected(conn: &Connection, id: EntityId) -> Result<()> {
    if read_protection(conn, id)?.is_some_and(|scope| scope.is_active()) {
        return Err(protected());
    }
    Ok(())
}

fn protected() -> FocuserError {
    FocuserError::ProtectionActive("daily allowance is protected".into())
}

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}

pub(super) fn insert_allowance(conn: &Connection, a: &Allowance) -> Result<()> {
    conn.execute(
        "INSERT INTO allowances (
                id, match_type, match_value, daily_limit_secs, strict_mode, enabled, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            a.id.to_string(),
            a.target.kind_str(),
            a.target.value_str(),
            a.daily_limit_secs as i64,
            a.strict_mode as i64,
            a.enabled as i64,
            a.created_at.to_rfc3339(),
        ],
    )
    .map_err(|e| FocuserError::Database(e.to_string()))?;
    Ok(())
}

pub(super) fn row_to_allowance(row: &rusqlite::Row<'_>) -> rusqlite::Result<Allowance> {
    let id_str: String = row.get(0)?;
    let kind: String = row.get(1)?;
    let value: String = row.get(2)?;
    let limit: i64 = row.get(3)?;
    let strict: i64 = row.get(4)?;
    let enabled: i64 = row.get(5)?;
    let created_str: String = row.get(6)?;

    let id = uuid::Uuid::parse_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let target = match kind.as_str() {
        "domain" => AllowanceMatch::Domain(value),
        "app" => AllowanceMatch::AppExecutable(value),
        "app_path" => AllowanceMatch::AppPath(value),
        "app_title" => AllowanceMatch::AppWindowTitle(value),
        "app_folder" | "app_tree" => AllowanceMatch::AppFolder {
            path: value,
            include_subfolders: kind == "app_tree",
        },
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Text,
                Box::<dyn std::error::Error + Send + Sync>::from(format!(
                    "unknown allowance kind: {other}"
                )),
            ));
        }
    };
    let created_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&created_str)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(Allowance {
        id,
        target,
        daily_limit_secs: limit.max(0) as u32,
        strict_mode: strict != 0,
        enabled: enabled != 0,
        created_at,
    })
}
