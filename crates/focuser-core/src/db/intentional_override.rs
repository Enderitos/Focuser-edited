use super::Database;
use focuser_common::error::{FocuserError, Result};
use focuser_common::types::{BlockList, EntityId, IntentionalOverride};
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;

use crate::intentional_override::SiteGrant;

impl Database {
    pub(crate) fn active_site_grants(&self, now: i64) -> Result<HashMap<String, Vec<String>>> {
        let mut grants: HashMap<String, Vec<String>> = HashMap::new();
        for (list, grant) in self.unexpired_site_grants(now)? {
            grants.entry(list).or_default().push(grant.hostname);
        }
        Ok(grants)
    }

    pub(crate) fn unexpired_site_grants(&self, now: i64) -> Result<Vec<(String, SiteGrant)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| FocuserError::Database(e.to_string()))?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT list_id, hostname, expires_at FROM intentional_overrides
                 WHERE expires_at > ?1 ORDER BY list_id, hostname",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map([now], |row| {
                Ok((
                    row.get(0)?,
                    SiteGrant {
                        hostname: row.get(1)?,
                        expires_at_ms: row.get(2)?,
                    },
                ))
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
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

    pub(crate) fn cancel_site_grants<'a>(
        &self,
        grants: impl IntoIterator<Item = (EntityId, &'a SiteGrant)>,
        now: i64,
    ) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|err| FocuserError::Database(err.to_string()))?;
        let tx = conn.transaction().map_err(db_error)?;
        {
            let mut delete = tx
                .prepare_cached(
                    "DELETE FROM intentional_overrides
                     WHERE list_id = ?1 AND hostname = ?2 AND expires_at = ?3 AND expires_at > ?4",
                )
                .map_err(db_error)?;
            for (list, grant) in grants {
                delete
                    .execute(params![
                        list.to_string(),
                        grant.hostname,
                        grant.expires_at_ms,
                        now
                    ])
                    .map_err(db_error)?;
            }
        }
        tx.commit().map_err(db_error)
    }
}

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}
