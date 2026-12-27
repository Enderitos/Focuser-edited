use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use focuser_common::{
    allowance::Allowance,
    error::{FocuserError, Result},
    types::{BlockList, EntityId},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{AllowanceProtection, Database, allowance, insert_block_list, pomodoro};

pub struct Configuration {
    pub block_lists: Vec<BlockList>,
    pub allowances: Vec<Allowance>,
    pub allowance_protections: BTreeMap<EntityId, AllowanceProtection>,
    pub preferences: BTreeMap<String, String>,
}

impl Database {
    pub fn configuration(&self, keys: &[&str]) -> Result<Configuration> {
        let mut conn = self.conn_lock()?;
        let tx = conn.transaction().map_err(db_error)?;
        read_configuration(&tx, keys)
    }

    /// Take the recovery snapshot and replace configuration under one SQLite
    /// write lock, including when the CLI has another connection open.
    pub fn restore_configuration(
        &self,
        lists: &[BlockList],
        allowances: Option<(&[Allowance], &BTreeMap<EntityId, AllowanceProtection>)>,
        preferences: Option<&BTreeMap<String, String>>,
        keys: &[&str],
        backup: impl FnOnce(Configuration, Option<&Path>) -> Result<()>,
    ) -> Result<()> {
        let mut conn = self.conn_lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let existing = read_configuration(&tx, keys)?;
        ensure_replaceable(&tx, &existing.block_lists)?;
        if existing
            .allowance_protections
            .values()
            .any(AllowanceProtection::is_active)
        {
            return Err(FocuserError::ProtectionActive(
                "daily allowance is protected".into(),
            ));
        }
        let previous: HashMap<_, _> = existing
            .block_lists
            .iter()
            .map(|list| (list.id, list))
            .collect();
        let now = focuser_common::blocking_time::local_now();
        for list in lists {
            if let Some(old) = previous.get(&list.id) {
                crate::shared_allowance::schedule_edited(&tx, old, list, now)?;
            }
        }
        tx.execute_batch(
            "DELETE FROM block_lists;
                          DELETE FROM unlock_challenges;
                          DELETE FROM intentional_overrides;",
        )
        .map_err(db_error)?;
        for list in lists {
            insert_block_list(&tx, list)?;
        }
        tx.execute_batch(
            "DELETE FROM shared_allowance_usage WHERE block_list_id NOT IN (SELECT id FROM block_lists);
             DELETE FROM shared_allowance_occurrences WHERE block_list_id NOT IN (SELECT id FROM block_lists);",
        ).map_err(db_error)?;

        if let Some((allowances, protections)) = allowances {
            // Retain locally consumed time only for the same allowance and target.
            tx.execute_batch(
                "CREATE TEMP TABLE restored_allowances AS SELECT id, match_type, match_value FROM allowances;
                 DELETE FROM allowances;",
            ).map_err(db_error)?;
            for item in allowances {
                allowance::insert_allowance(&tx, item)?;
                if let Some(scope) = protections.get(&item.id) {
                    tx.execute(
                        "UPDATE allowances SET protection = ?1 WHERE id = ?2",
                        params![serde_json::to_string(scope)?, item.id.to_string()],
                    )
                    .map_err(db_error)?;
                }
            }
            tx.execute_batch(
                "DELETE FROM allowance_usage WHERE allowance_id NOT IN (
                    SELECT id FROM restored_allowances JOIN allowances USING (id, match_type, match_value)
                 );
                 DROP TABLE restored_allowances;",
            ).map_err(db_error)?;
        }
        if let Some(preferences) = preferences {
            for key in keys {
                tx.execute("DELETE FROM settings WHERE key = ?1", [key])
                    .map_err(db_error)?;
            }
            for (key, value) in preferences {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)",
                    params![key, value],
                )
                .map_err(db_error)?;
            }
        }
        // Staged writes are invisible until commit. A failed recovery write
        // aborts the transaction, even after all SQLite statements succeeded.
        backup(existing, tx.path().filter(|p| !p.is_empty()).map(Path::new))?;
        tx.commit().map_err(db_error)?;
        self.block_lists_changed();
        Ok(())
    }
}

pub(super) fn ensure_replaceable(conn: &Connection, lists: &[BlockList]) -> Result<()> {
    if lists.iter().any(|list| {
        list.is_modification_protected()
            || list.has_active_protection()
            || list.temporary_unlock_until().is_some()
            || list
                .intentional_override_protection
                .as_ref()
                .is_some_and(|scope| scope.is_active())
    }) || pomodoro::active_session(conn)?.is_some_and(|session| session.locked_rounds_left() > 0)
    {
        return Err(FocuserError::ProtectionActive(
            "configuration is locked".into(),
        ));
    }
    Ok(())
}

fn read_configuration(conn: &Connection, keys: &[&str]) -> Result<Configuration> {
    let block_lists = read_lists(conn)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, match_type, match_value, daily_limit_secs, strict_mode, enabled, created_at
         FROM allowances ORDER BY created_at",
        )
        .map_err(db_error)?;
    let allowances = stmt
        .query_map([], allowance::row_to_allowance)
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)?;
    let mut preferences = BTreeMap::new();
    let mut stmt = conn
        .prepare("SELECT value FROM settings WHERE key = ?1")
        .map_err(db_error)?;
    for key in keys {
        if let Some(value) = stmt
            .query_row([key], |row| row.get(0))
            .optional()
            .map_err(db_error)?
        {
            preferences.insert((*key).into(), value);
        }
    }
    Ok(Configuration {
        block_lists,
        allowances,
        allowance_protections: allowance::read_protections(conn)?,
        preferences,
    })
}

pub(super) fn read_lists(conn: &Connection) -> Result<Vec<BlockList>> {
    // A recovery snapshot must fail if an existing row cannot be read.
    let mut stmt = conn
        .prepare("SELECT data FROM block_lists ORDER BY created_at")
        .map_err(db_error)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    rows.map(|row| Ok(serde_json::from_str(&row.map_err(db_error)?)?))
        .collect()
}

fn db_error(error: rusqlite::Error) -> FocuserError {
    FocuserError::Database(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::allowance::AllowanceMatch;

    #[test]
    fn import_rolls_back_lists_allowances_and_preferences_on_write_error() {
        let db = Database::open_in_memory().unwrap();
        let existing = BlockList::new("Existing");
        db.create_block_list(&existing).unwrap();
        let allowance = Allowance::new(AllowanceMatch::Domain("existing.test".into()), 60, true);
        db.create_allowance(&allowance).unwrap();
        db.increment_allowance_usage(allowance.id, 50).unwrap();
        db.set_setting("preference", "original").unwrap();

        db.conn_lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_import BEFORE INSERT ON settings
             BEGIN SELECT RAISE(ABORT, 'forced write failure'); END;",
            )
            .unwrap();

        let result = db.restore_configuration(
            &[BlockList::new("Replacement")],
            Some((&[], &BTreeMap::new())),
            Some(&BTreeMap::from([(
                "preference".into(),
                "replacement".into(),
            )])),
            &["preference"],
            |snapshot, _| {
                assert_eq!(snapshot.block_lists[0].id, existing.id);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(db.list_block_lists().unwrap()[0].id, existing.id);
        assert_eq!(db.list_allowances().unwrap()[0].id, allowance.id);
        assert_eq!(db.get_allowance_used_today(allowance.id).unwrap(), 50);
        assert_eq!(
            db.get_setting("preference").unwrap().as_deref(),
            Some("original")
        );
    }
}
