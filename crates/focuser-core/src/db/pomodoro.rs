use chrono::{DateTime, Utc};
use focuser_common::error::{FocuserError, Result};
use focuser_common::pomodoro::{PomodoroConfig, PomodoroPhase, PomodoroSession};
use focuser_common::types::EntityId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Database, data_version};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FocusPhaseRecord {
    pub phase: PomodoroPhase,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub elapsed_secs: u32,
    pub list_name: Option<String>,
    pub disposition: PhaseDisposition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PhaseDisposition {
    Completed,
    Cancelled,
    Interrupted,
    Unrecorded,
}

impl PhaseDisposition {
    fn key(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Unrecorded => "unrecorded",
        }
    }
}

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}

impl Database {
    /// Insert a freshly created session.
    pub fn create_pomodoro_session(&self, session: &PomodoroSession) -> Result<()> {
        let conn = self.conn_lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        tx.execute(
            "INSERT INTO pomodoro_sessions (
                id, block_list_id, work_secs, short_break_secs, long_break_secs,
                cycles_until_long_break, started_at, ended_at, completed_cycles,
                current_phase, current_cycle, phase_started_at,
                paused_remaining_secs, prev_enabled, locked_rounds, list_name
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                       (SELECT name FROM block_lists WHERE id = ?2))",
            params![
                session.id.to_string(),
                session.block_list_id.to_string(),
                session.config.work_secs as i64,
                session.config.short_break_secs as i64,
                session.config.long_break_secs as i64,
                session.config.cycles_until_long_break as i64,
                session.started_at.to_rfc3339(),
                session.completed_cycles as i64,
                session.current_phase.as_str(),
                session.current_cycle as i64,
                session.phase_started_at.to_rfc3339(),
                session.paused_remaining_secs.map(|v| v as i64),
                session.prev_enabled as i64,
                session.locked_rounds as i64,
            ],
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
        open_phase(&tx, session)?;
        tx.commit().map_err(db_error)?;
        self.invalidate_active_session();
        Ok(())
    }

    /// Persist an update to an in-progress session.
    pub fn update_pomodoro_session(&self, session: &PomodoroSession) -> Result<()> {
        let conn = self.conn_lock()?;
        update_session(&conn, session)?;
        self.invalidate_active_session();
        Ok(())
    }

    /// Close and open phase rows together with the session transition.
    pub fn transition_pomodoro(
        &self,
        previous: &PomodoroSession,
        next: &PomodoroSession,
        ended_at: DateTime<Utc>,
        elapsed_secs: u32,
        disposition: PhaseDisposition,
    ) -> Result<()> {
        let conn = self.conn_lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        if phase_is_current(&tx, previous)? {
            close_phase(&tx, previous.id, ended_at, elapsed_secs, disposition)?;
            open_phase(&tx, next)?;
            update_session(&tx, next)?;
        }
        tx.commit().map_err(db_error)?;
        self.invalidate_active_session();
        Ok(())
    }

    /// Mark an active session and its current phase ended atomically.
    pub fn end_pomodoro_session(
        &self,
        session_id: EntityId,
        ended_at: DateTime<Utc>,
    ) -> Result<()> {
        self.finish_pomodoro_session(session_id, ended_at, ended_at, PhaseDisposition::Cancelled)
    }

    pub fn finish_pomodoro_session(
        &self,
        session_id: EntityId,
        ended_at: DateTime<Utc>,
        measured_at: DateTime<Utc>,
        disposition: PhaseDisposition,
    ) -> Result<()> {
        let conn = self.conn_lock()?;
        let tx = conn.unchecked_transaction().map_err(db_error)?;
        if let Some(session) = active_session(&tx)?.filter(|session| session.id == session_id) {
            let elapsed = session
                .current_phase_duration_secs()
                .saturating_sub(session.remaining_secs(measured_at));
            close_phase(&tx, session_id, ended_at, elapsed, disposition)?;
            tx.execute(
                "UPDATE pomodoro_sessions SET ended_at = ?1 WHERE id = ?2",
                params![ended_at.to_rfc3339(), session_id.to_string()],
            )
            .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        self.invalidate_active_session();
        Ok(())
    }

    /// Fetch the single active (not-yet-ended) session, if any.
    pub fn get_active_pomodoro_session(&self) -> Result<Option<PomodoroSession>> {
        let conn = self.conn_lock()?;
        // Sample before reading. A concurrent commit between these reads
        // will invalidate this entry on the next call.
        let version = data_version(&conn).ok();
        let mut cached = self.active_session.lock().unwrap();
        if let Some((previous, session)) = &*cached
            && version == Some(*previous)
        {
            return Ok(session.clone());
        }
        let session = active_session(&conn)?;
        *cached = version.map(|version| (version, session.clone()));
        Ok(session)
    }

    // Call while holding the connection lock, including after clearing data.
    pub(super) fn invalidate_active_session(&self) {
        *self.active_session.lock().unwrap() = None;
    }

    // Live countdowns need only the current name. Read the same column used
    // to label phase history, so list edits are visible on the next poll.
    pub(crate) fn focus_list_name(&self, id: EntityId) -> Result<String> {
        self.conn_lock()?
            .prepare_cached("SELECT name FROM block_lists WHERE id = ?1")
            .and_then(|mut query| query.query_row([id.to_string()], |row| row.get(0)))
            .map_err(db_error)
    }

    /// Latest ended row, used to avoid reloading an unchanged range.
    pub fn focus_history_revision(&self) -> Result<i64> {
        let conn = self.conn_lock()?;
        conn.prepare_cached(
            "SELECT coalesce((SELECT id FROM pomodoro_phases WHERE ended_at IS NOT NULL
                ORDER BY id DESC LIMIT 1), 0)",
        )
        .and_then(|mut query| query.query_row([], |row| row.get(0)))
        .map_err(db_error)
    }

    /// Ended phases assigned to the local calendar day on which they ended.
    pub fn focus_history(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<FocusPhaseRecord>> {
        let conn = self.conn_lock()?;
        let mut query = conn.prepare_cached(
            "SELECT p.phase_type, p.started_at, p.ended_at,
                    coalesce(p.elapsed_secs, max(0, min(unixepoch(p.ended_at) - unixepoch(p.started_at),
                        CASE p.phase_type WHEN 'work' THEN s.work_secs
                            WHEN 'short_break' THEN s.short_break_secs ELSE s.long_break_secs END))),
                    coalesce(s.list_name, l.name), p.disposition
             FROM pomodoro_phases p JOIN pomodoro_sessions s ON s.id = p.session_id
             LEFT JOIN block_lists l ON l.id = s.block_list_id
             WHERE p.ended_at IS NOT NULL AND unixepoch(p.ended_at) >= ?1 AND unixepoch(p.ended_at) < ?2
             ORDER BY unixepoch(p.ended_at) DESC, p.id DESC",
        ).map_err(db_error)?;
        let rows = query
            .query_map(params![from.timestamp(), to.timestamp()], |row| {
                let phase: String = row.get(0)?;
                let disposition: Option<String> = row.get(5)?;
                Ok(FocusPhaseRecord {
                    phase: PomodoroPhase::parse(&phase).ok_or(rusqlite::Error::InvalidQuery)?,
                    started_at: timestamp_column(row, 1)?,
                    ended_at: timestamp_column(row, 2)?,
                    elapsed_secs: row.get(3)?,
                    list_name: row.get(4)?,
                    disposition: match disposition.as_deref() {
                        Some("completed") => PhaseDisposition::Completed,
                        Some("cancelled") => PhaseDisposition::Cancelled,
                        Some("interrupted") => PhaseDisposition::Interrupted,
                        _ => PhaseDisposition::Unrecorded,
                    },
                })
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// Aggregate completed-cycle count per session for the last N days (for stats).
    pub fn get_pomodoro_history(&self, days: u32) -> Result<Vec<(DateTime<Utc>, u32, u32)>> {
        // Returns (started_at, completed_cycles, total_work_secs)
        let conn = self.conn_lock()?;
        let cutoff = (Utc::now() - chrono::Duration::days(days as i64)).to_rfc3339();
        let mut stmt = conn
            .prepare(
                "SELECT s.started_at, s.completed_cycles, s.work_secs
                 FROM pomodoro_sessions s
                 WHERE s.started_at >= ?1
                 ORDER BY s.started_at DESC",
            )
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let rows = stmt
            .query_map(params![cutoff], |row| {
                let started_str: String = row.get(0)?;
                let completed: i64 = row.get(1)?;
                let work_secs: i64 = row.get(2)?;
                let started_at = DateTime::parse_from_rfc3339(&started_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                Ok((
                    started_at,
                    completed as u32,
                    (completed as u32) * (work_secs as u32),
                ))
            })
            .map_err(|e| FocuserError::Database(e.to_string()))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }

    pub(crate) fn conn_lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))
    }
}

fn timestamp_column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    let value: String = row.get(index)?;
    DateTime::parse_from_rfc3339(&value)
        .map(|date| date.with_timezone(&Utc))
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
}

fn update_session(conn: &Connection, session: &PomodoroSession) -> Result<()> {
    conn.execute(
        "UPDATE pomodoro_sessions SET
                completed_cycles = ?1,
                current_phase = ?2,
                current_cycle = ?3,
                phase_started_at = ?4,
                paused_remaining_secs = ?5
             WHERE id = ?6",
        params![
            session.completed_cycles as i64,
            session.current_phase.as_str(),
            session.current_cycle as i64,
            session.phase_started_at.to_rfc3339(),
            session.paused_remaining_secs.map(|v| v as i64),
            session.id.to_string(),
        ],
    )
    .map_err(|e| FocuserError::Database(e.to_string()))?;
    Ok(())
}

fn open_phase(conn: &Connection, session: &PomodoroSession) -> Result<()> {
    conn.execute(
        "INSERT INTO pomodoro_phases (session_id, phase_type, started_at, cycle_number)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            session.id.to_string(),
            session.current_phase.as_str(),
            session.phase_started_at.to_rfc3339(),
            session.current_cycle
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

fn phase_is_current(conn: &Connection, session: &PomodoroSession) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pomodoro_sessions
            WHERE id = ?1 AND ended_at IS NULL AND phase_started_at = ?2
                AND current_cycle = ?3 AND current_phase = ?4
                AND paused_remaining_secs IS ?5)",
        params![
            session.id.to_string(),
            session.phase_started_at.to_rfc3339(),
            session.current_cycle,
            session.current_phase.as_str(),
            session.paused_remaining_secs
        ],
        |row| row.get(0),
    )
    .map_err(db_error)
}

fn close_phase(
    conn: &Connection,
    id: EntityId,
    end: DateTime<Utc>,
    elapsed: u32,
    disposition: PhaseDisposition,
) -> Result<()> {
    conn.execute(
        "UPDATE pomodoro_phases SET ended_at = ?1, elapsed_secs = ?2, disposition = ?3
         WHERE id = (SELECT max(id) FROM pomodoro_phases WHERE session_id = ?4 AND ended_at IS NULL)",
        params![end.to_rfc3339(), elapsed, disposition.key(), id.to_string()],
    ).map_err(db_error)?;
    Ok(())
}

pub(super) fn active_session(conn: &Connection) -> Result<Option<PomodoroSession>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, block_list_id, work_secs, short_break_secs, long_break_secs,
                        cycles_until_long_break, started_at, completed_cycles,
                        current_phase, current_cycle, phase_started_at,
                        paused_remaining_secs, prev_enabled, locked_rounds
                 FROM pomodoro_sessions
                 WHERE ended_at IS NULL
                 ORDER BY started_at DESC
                 LIMIT 1",
        )
        .map_err(|e| FocuserError::Database(e.to_string()))?;
    stmt.query_row([], row_to_session)
        .optional()
        .map_err(|e| FocuserError::Database(e.to_string()))
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<PomodoroSession> {
    let id_str: String = row.get(0)?;
    let bl_str: String = row.get(1)?;
    let phase_str: String = row.get(8)?;
    let started_str: String = row.get(6)?;
    let phase_started_str: String = row.get(10)?;
    let paused: Option<i64> = row.get(11)?;
    let prev_enabled: i64 = row.get(12)?;

    let id = uuid::Uuid::parse_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let block_list_id = uuid::Uuid::parse_str(&bl_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let phase = PomodoroPhase::parse(&phase_str).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            8,
            rusqlite::types::Type::Text,
            Box::<dyn std::error::Error + Send + Sync>::from(format!("bad phase: {phase_str}")),
        )
    })?;
    let started_at = DateTime::parse_from_rfc3339(&started_str)
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
        })?
        .with_timezone(&Utc);
    let phase_started_at = DateTime::parse_from_rfc3339(&phase_started_str)
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
        })?
        .with_timezone(&Utc);

    let work_secs: i64 = row.get(2)?;
    let short_break_secs: i64 = row.get(3)?;
    let long_break_secs: i64 = row.get(4)?;
    let cycles: i64 = row.get(5)?;
    let completed_cycles: i64 = row.get(7)?;
    let current_cycle: i64 = row.get(9)?;
    let locked_rounds: i64 = row.get(13)?;

    Ok(PomodoroSession {
        id,
        block_list_id,
        config: PomodoroConfig {
            work_secs: work_secs as u32,
            short_break_secs: short_break_secs as u32,
            long_break_secs: long_break_secs as u32,
            cycles_until_long_break: cycles as u32,
        },
        current_phase: phase,
        current_cycle: current_cycle as u32,
        phase_started_at,
        paused_remaining_secs: paused.map(|v| v as u32),
        completed_cycles: completed_cycles as u32,
        started_at,
        prev_enabled: prev_enabled != 0,
        locked_rounds: locked_rounds.max(0) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::BlockList;

    #[test]
    fn focus_history_records_partial_paused_phases_once_and_filters_by_end() {
        let db = Database::open_in_memory().unwrap();
        let list = BlockList::new("Study");
        db.create_block_list(&list).unwrap();
        let start = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let mut work = PomodoroSession::new(list.id, PomodoroConfig::CLASSIC, false);
        work.started_at = start;
        work.phase_started_at = start;
        db.create_pomodoro_session(&work).unwrap();

        let at = |seconds| start + chrono::Duration::seconds(seconds);
        let mut pause = work.clone();
        pause.current_phase = PomodoroPhase::ShortBreak;
        pause.completed_cycles = 1;
        pause.phase_started_at = at(1500);
        for _ in 0..2 {
            db.transition_pomodoro(&work, &pause, at(1500), 1500, PhaseDisposition::Completed)
                .unwrap();
        }
        pause.paused_remaining_secs = Some(255);
        db.update_pomodoro_session(&pause).unwrap();
        for _ in 0..2 {
            db.end_pomodoro_session(work.id, at(1800)).unwrap();
        }
        db.delete_block_list(list.id).unwrap();

        let all = db.focus_history(at(0), at(1801)).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].elapsed_secs, 45);
        assert_eq!(all[0].disposition, PhaseDisposition::Cancelled);
        assert_eq!(all[0].list_name.as_deref(), Some("Study"));
        assert_eq!(all[1].elapsed_secs, 1500);
        assert_eq!(all[1].disposition, PhaseDisposition::Completed);
        assert_eq!(db.focus_history(at(1500), at(1800)).unwrap().len(), 1);
        assert!(db.focus_history(at(1801), at(2000)).unwrap().is_empty());
    }
}
