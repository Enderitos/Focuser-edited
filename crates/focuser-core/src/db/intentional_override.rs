use super::Database;
use crate::intentional_override::SiteGrant;
use focuser_common::error::{FocuserError, Result};
use focuser_common::types::{BlockList, EntityId, IntentionalOverride};
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;

impl Database {
    pub(crate) fn active_site_grants(&self, now: i64) -> Result<HashMap<String, Vec<SiteGrant>>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let mut stmt = conn
            .prepare(
                "SELECT list_id, hostname, expires_at FROM intentional_overrides
                 WHERE expires_at > ?1 ORDER BY list_id, hostname",
            )
            .map_err(db_error)?;
        let mut grants: HashMap<String, Vec<SiteGrant>> = HashMap::new();
        let rows = stmt
            .query_map([now], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    SiteGrant {
                        hostname: row.get(1)?,
                        expires_at: row.get::<_, i64>(2)?,
                    },
                ))
            })
            .map_err(db_error)?;
        for row in rows {
            let (list, grant) = row.map_err(db_error)?;
            grants.entry(list).or_default().push(grant);
        }
        Ok(grants)
    }

    pub(crate) fn save_site_grant(
        &self,
        list_id: EntityId,
        config: &IntentionalOverride,
        hostname: &str,
        expires_at: i64,
        now: i64,
    ) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let id = list_id.to_string();
        let json: Option<String> = tx
            .query_row("SELECT data FROM block_lists WHERE id = ?1", [&id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(db_error)?;
        let Some(json) = json else { return Ok(false) };
        let stored: BlockList = serde_json::from_str(&json)?;
        if stored.intentional_override.as_ref() != Some(config) {
            return Ok(false);
        }

        tx.execute(
            "DELETE FROM intentional_overrides WHERE expires_at <= ?1",
            [now],
        )
        .map_err(db_error)?;
        tx.execute(
            "INSERT INTO intentional_overrides (list_id, hostname, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (list_id, hostname) DO UPDATE SET expires_at = excluded.expires_at",
            params![id, hostname, expires_at],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(true)
    }
}

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}
