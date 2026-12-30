use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

use focuser_common::{
    allowance::Allowance,
    error::{FocuserError, Result},
    types::{AppMatchType, BlockList, EntityId, ExceptionType, Lock, WebsiteMatchType, new_id},
};
use focuser_core::{
    Database,
    db::{AllowanceProtection, Configuration},
};
use serde::{Deserialize, Serialize};

use super::{
    MAX_STATS_RETENTION_DAYS, SETTING_CLOSE_BROWSERS, SETTING_GRACE_PERIOD,
    SETTING_GUARD_EXTENSIONS_PAGE, SETTING_SPARE_AUTOMATION, SETTING_STATS_RETENTION,
    ensure_schedule_ends, normalize,
};
use crate::error::{CommandError, CommandOutcome};

const FORMAT: u32 = 3;
const PREFERENCES: &[&str] = &[
    SETTING_CLOSE_BROWSERS,
    SETTING_GRACE_PERIOD,
    SETTING_GUARD_EXTENSIONS_PAGE,
    SETTING_SPARE_AUTOMATION,
    SETTING_STATS_RETENTION,
    "pomodoro_sound",
    "pomodoro_sound_volume",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    app: String,
    exported_at: chrono::DateTime<chrono::Utc>,
    block_lists: Vec<BlockList>,
    // Version 1 contained only lists. Importing it keeps current preferences
    // and individual allowances.
    allowances: Option<Vec<Allowance>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    allowance_protections: BTreeMap<EntityId, AllowanceProtection>,
    preferences: Option<BTreeMap<String, String>>,
}

impl From<Configuration> for Document {
    fn from(config: Configuration) -> Self {
        let mut block_lists = config.block_lists;
        for list in &mut block_lists {
            list.schedule_unlocked_until = None;
            list.manual_edit_until = None;
            list.scheduled_edit_until = None;
        }
        let mut allowance_protections = config.allowance_protections;
        allowance_protections.retain(|_, scope| scope.is_active());
        Self {
            version: if allowance_protections.is_empty() {
                2
            } else {
                FORMAT
            },
            app: "Focuser".into(),
            exported_at: chrono::Utc::now(),
            block_lists,
            allowances: Some(config.allowances),
            allowance_protections,
            preferences: Some(config.preferences),
        }
    }
}

pub(super) fn export(db: &Database) -> CommandOutcome<String> {
    Ok(encode(Document::from(db.configuration(PREFERENCES)?))?)
}

fn encode(document: Document) -> Result<String> {
    let json = serde_json::to_string_pretty(&document)?;
    if json.len() > crate::MAX_CONFIGURATION_BYTES {
        return Err(FocuserError::InvalidConfig(
            "configuration is larger than 16 MB".into(),
        ));
    }
    Ok(json)
}

pub(super) fn restore(db: &Database, json: &str) -> CommandOutcome<u32> {
    if json.len() > crate::MAX_CONFIGURATION_BYTES {
        return Err(invalid("configuration file is larger than 16 MB"));
    }
    let mut document: Document = serde_json::from_str(json.trim_start_matches('\u{feff}'))
        .map_err(|error| invalid(format!("invalid Focuser configuration file: {error}")))?;
    if document.version > FORMAT {
        return Err(invalid("file was written by a newer version of Focuser"));
    }
    if document.app != "Focuser" || document.version == 0 {
        return Err(invalid("unrecognized Focuser configuration format"));
    }
    match (
        document.version,
        &document.allowances,
        &document.preferences,
    ) {
        (1, None, None) | (2..=FORMAT, Some(_), Some(_)) => {}
        _ => return Err(invalid("the configuration file is incomplete")),
    }
    if document.version < FORMAT && !document.allowance_protections.is_empty() {
        return Err(invalid(
            "daily allowance protection requires configuration format 3",
        ));
    }
    validate(&mut document)?;
    db.restore_configuration(
        &document.block_lists,
        document
            .allowances
            .as_deref()
            .map(|items| (items, &document.allowance_protections)),
        document.preferences.as_ref(),
        PREFERENCES,
        backup,
    )?;
    Ok(document.block_lists.len() as u32)
}

fn validate(document: &mut Document) -> CommandOutcome<()> {
    let mut list_ids = HashSet::new();
    for list in &mut document.block_lists {
        unique(&mut list_ids, list.id, "block list")?;
        nonempty(&list.name, "list name")?;
        let mut rule_ids = HashSet::new();
        for rule in &mut list.websites {
            unique(&mut rule_ids, rule.id, "rule")?;
            normalize(&mut rule.match_type).map_err(invalid)?;
            match &rule.match_type {
                WebsiteMatchType::Domain(value)
                | WebsiteMatchType::Wildcard(value)
                | WebsiteMatchType::Keyword(value)
                | WebsiteMatchType::UrlPath(value) => nonempty(value, "website rule")?,
                WebsiteMatchType::EntireInternet => {}
            }
        }
        for rule in &list.applications {
            unique(&mut rule_ids, rule.id, "rule")?;
            let value = match &rule.match_type {
                AppMatchType::ExecutableName(value)
                | AppMatchType::ExecutablePath(value)
                | AppMatchType::WindowTitle(value)
                | AppMatchType::BundleId(value) => value,
                AppMatchType::ExecutableFolder { path, .. } => {
                    focuser_common::block::normalized_windows_path(path)
                        .ok_or_else(|| invalid("Enter an absolute Windows executable folder."))?;
                    path
                }
            };
            nonempty(value, "application rule")?;
        }
        for rule in &mut list.exceptions {
            unique(&mut rule_ids, rule.id, "rule")?;
            if let ExceptionType::Wildcard(value) = &rule.exception_type {
                let normalized =
                    focuser_common::host::normalize_website_wildcard(value).map_err(invalid)?;
                if normalized.contains(['/', '#', '@', ':']) {
                    return Err(invalid("wildcard exceptions must match hostnames"));
                }
                rule.exception_type = ExceptionType::Wildcard(normalized.into());
            } else {
                rule.exception_type = rule
                    .exception_type
                    .clone()
                    .normalized()
                    .ok_or_else(|| invalid("invalid website exception"))?;
            }
        }
        if list.scheduled_protection.is_some() || list.shared_allowance.is_some() {
            ensure_schedule_ends(list)?;
        }
        if let Some(config) = &list.shared_allowance {
            config.validate().map_err(invalid)?;
        }
        if let Some(lock) = &list.lock {
            validate_lock(lock)?;
        }
        if let Some(lock) = list
            .scheduled_protection
            .as_ref()
            .and_then(|p| p.lock.as_ref())
        {
            validate_lock(lock)?;
        }
        if let Some(config) = &list.intentional_override {
            nonempty(&config.question, "Intentional Override question")?;
            if !Lock::valid_password_hash(&config.answer_hash) {
                return Err(invalid("invalid Intentional Override answer hash"));
            }
        }
        if let Some(scope) = &mut list.intentional_override_protection {
            if let Some(lock) = &scope.lock {
                validate_lock(lock)?;
            }
            scope.id = new_id();
        }
        list.schedule_unlocked_until = None;
        list.manual_edit_until = None;
        list.scheduled_edit_until = None;
    }
    let mut ids = HashSet::new();
    let mut enabled_ids = HashSet::new();
    for item in document.allowances.iter().flatten() {
        unique(&mut ids, item.id, "allowance")?;
        item.validate().map_err(invalid)?;
        if item.enabled {
            enabled_ids.insert(item.id);
        }
    }
    for (id, scope) in &mut document.allowance_protections {
        if !enabled_ids.contains(id)
            || scope.expires_at.is_some_and(|end| end <= scope.started_at)
            || (scope.expires_at.is_none() && scope.lock.is_none())
        {
            return Err(invalid("invalid daily allowance protection"));
        }
        if let Some(lock) = &scope.lock {
            validate_lock(lock)?;
        }
        // Challenges and pending authorization are local to the original lock.
        scope.challenge_id = new_id();
    }
    for (key, value) in document.preferences.iter().flatten() {
        let valid = match key.as_str() {
            SETTING_CLOSE_BROWSERS
            | SETTING_GUARD_EXTENSIONS_PAGE
            | SETTING_SPARE_AUTOMATION
            | "pomodoro_sound" => matches!(value.as_str(), "true" | "false"),
            SETTING_GRACE_PERIOD => value.parse::<u64>().is_ok(),
            SETTING_STATS_RETENTION => value
                .parse::<u32>()
                .is_ok_and(|n| (1..=MAX_STATS_RETENTION_DAYS).contains(&n)),
            "pomodoro_sound_volume" => value.parse::<u8>().is_ok_and(|n| n <= 100),
            _ => false,
        };
        if !valid {
            return Err(invalid(format!("invalid portable preference: {key}")));
        }
    }
    Ok(())
}

fn validate_lock(lock: &Lock) -> CommandOutcome<()> {
    let valid = match lock {
        Lock::Password { hash } => Lock::valid_password_hash(hash),
        Lock::RandomText { length } => {
            (Lock::MIN_RANDOM_TEXT_LEN..=Lock::MAX_RANDOM_TEXT_LEN).contains(length)
        }
    };
    if valid {
        Ok(())
    } else {
        Err(invalid("invalid protection unlock method"))
    }
}

fn unique(ids: &mut HashSet<EntityId>, id: EntityId, kind: &str) -> CommandOutcome<()> {
    if id.is_nil() || !ids.insert(id) {
        return Err(invalid(format!("missing or duplicate {kind} ID")));
    }
    Ok(())
}

fn nonempty(value: &str, field: &str) -> CommandOutcome<()> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(invalid(format!("invalid {field}")));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::Validation(message.into())
}

fn backup(existing: Configuration, db_path: Option<&Path>) -> Result<()> {
    let Some(directory) = db_path.and_then(Path::parent) else {
        // An ephemeral database has no durable settings directory.
        return Ok(());
    };
    let directory = directory.join("backups");
    fs::create_dir_all(&directory).map_err(backup_error)?;
    let json = encode(Document::from(existing))?;
    let name = format!(
        "Focuser-before-import-{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
        new_id()
    );
    let temporary = directory.join(format!("{name}.tmp"));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, directory.join(format!("{name}.json")))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(backup_error)
}

fn backup_error(error: std::io::Error) -> FocuserError {
    FocuserError::Io(std::io::Error::new(
        error.kind(),
        format!("Could not save a recovery backup: {error}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::{
        allowance::AllowanceMatch,
        types::{AppRule, ExceptionRule, IntentionalOverride, WebsiteRule},
    };

    #[test]
    fn import_round_trips_portable_configuration_and_backs_up_before_replacing() {
        let source = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("example.org"));
        list.applications.push(AppRule::executable("example.exe"));
        list.exceptions.push(ExceptionRule {
            id: new_id(),
            exception_type: ExceptionType::Domain("docs.example.org".into()),
            enabled: true,
        });
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "What are you working on?".into(),
            answer_hash: IntentionalOverride::hash_answer("Research").unwrap(),
        });
        source.create_block_list(&list).unwrap();
        let allowance = Allowance::new(AllowanceMatch::Domain("example.org".into()), 120, true);
        source.create_allowance(&allowance).unwrap();
        source.increment_allowance_usage(allowance.id, 111).unwrap();
        source.set_setting("autostart_enabled", "1").unwrap();
        source
            .set_setting("pomodoro_sound_file", "custom.wav")
            .unwrap();
        source.set_setting("pomodoro_sound_volume", "40").unwrap();
        let json = export(&source).unwrap();
        let document: Document = serde_json::from_str(&json).unwrap();
        assert_eq!(
            document.preferences.unwrap(),
            BTreeMap::from([("pomodoro_sound_volume".into(), "40".into())])
        );

        let dir = tempfile::tempdir().unwrap();
        let target = Database::open(dir.path().join("focuser.db")).unwrap();
        let original = BlockList::new("Original");
        target.create_block_list(&original).unwrap();
        target.set_setting("pomodoro_sound_volume", "60").unwrap();
        target.set_setting("autostart_enabled", "0").unwrap();
        target
            .set_setting("pomodoro_sound_file", "local.wav")
            .unwrap();
        let backups = dir.path().join("backups");
        let mut malformed: serde_json::Value = serde_json::from_str(&json).unwrap();
        malformed["block_lists"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(&list).unwrap());
        assert!(matches!(
            restore(&target, &malformed.to_string()),
            Err(CommandError::Validation(_))
        ));
        assert!(!backups.exists());

        // An unwritable backup destination must block an otherwise valid import.
        fs::write(&backups, "occupied").unwrap();
        assert!(restore(&target, &json).is_err());
        assert_eq!(target.get_block_list(original.id).unwrap().name, "Original");
        assert_eq!(
            target
                .get_setting("pomodoro_sound_volume")
                .unwrap()
                .as_deref(),
            Some("60")
        );
        fs::remove_file(&backups).unwrap();

        assert_eq!(restore(&target, &json).unwrap(), 1);
        let saved = fs::read_dir(&backups)
            .unwrap()
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(saved.len(), 1);
        let backup: Document =
            serde_json::from_reader(fs::File::open(saved[0].path()).unwrap()).unwrap();
        assert_eq!(backup.block_lists[0].id, original.id);
        assert_eq!(backup.preferences.unwrap()["pomodoro_sound_volume"], "60");

        let restored = target.get_block_list(list.id).unwrap();
        assert_eq!(restored.websites.len(), 1);
        assert_eq!(restored.applications.len(), 1);
        assert_eq!(restored.exceptions.len(), 1);
        assert!(restored.intentional_override.unwrap().accepts("research"));
        assert_eq!(
            target
                .get_allowance(allowance.id)
                .unwrap()
                .unwrap()
                .daily_limit_secs,
            120
        );
        assert_eq!(target.get_allowance_used_today(allowance.id).unwrap(), 0);
        assert_eq!(
            target.get_setting("autostart_enabled").unwrap().as_deref(),
            Some("0")
        );
        assert_eq!(
            target
                .get_setting("pomodoro_sound_file")
                .unwrap()
                .as_deref(),
            Some("local.wav")
        );
        assert_eq!(
            target
                .get_setting("pomodoro_sound_volume")
                .unwrap()
                .as_deref(),
            Some("40")
        );
    }
}
