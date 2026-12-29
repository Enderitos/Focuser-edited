//! Navigation preferences for the on-demand UI. This is presentation state, kept out
//! of the protected blocking database and its portable configuration export.
use std::{fs, path::Path};

use focuser_common::types::EntityId;

pub(super) const WEBSITES: i32 = 0;
pub(super) const BLOCK_LISTS: i32 = 1;
pub(super) const SCHEDULE: i32 = 2;
pub(super) const DASHBOARD: i32 = 3;
pub(super) const SETTINGS: i32 = 4;
pub(super) const APPLICATIONS: i32 = 5;
pub(super) const ALLOWANCES: i32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Navigation {
    pub page: i32,
    pub dashboard: i32,
    pub dashboard_tab: i32,
    pub rules: i32,
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            page: DASHBOARD,
            dashboard: DASHBOARD,
            dashboard_tab: 0,
            rules: WEBSITES,
        }
    }
}

impl Navigation {
    fn parse(value: &str) -> Option<Self> {
        let fields: Vec<_> = value.split_whitespace().collect();
        match fields.as_slice() {
            ["v2", page, dashboard, dashboard_tab, rules] => Some(Self {
                page: leaf(page)?,
                dashboard: leaf(dashboard).filter(|p| matches!(*p, DASHBOARD | BLOCK_LISTS))?,
                dashboard_tab: dashboard_tab.parse().ok().filter(|n| matches!(n, 0 | 1))?,
                rules: leaf(rules)
                    .filter(|p| matches!(*p, WEBSITES | APPLICATIONS | ALLOWANCES))?,
            }),
            [old] => {
                let page = match *old {
                    "Allowances" | "allowances" => ALLOWANCES,
                    other => leaf(other)?,
                };
                let mut navigation = Self {
                    page,
                    ..Self::default()
                };
                match page {
                    BLOCK_LISTS => navigation.dashboard = page,
                    WEBSITES | APPLICATIONS | ALLOWANCES => navigation.rules = page,
                    _ => {}
                }
                Some(navigation)
            }
            _ => None,
        }
    }

    pub(super) fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub(super) fn save(self, path: &Path) -> std::io::Result<()> {
        write_preference(
            path,
            &format!(
                "v2 {} {} {} {}",
                self.page, self.dashboard, self.dashboard_tab, self.rules
            ),
        )
    }
}

fn leaf(value: &str) -> Option<i32> {
    value
        .parse()
        .ok()
        .filter(|page| matches!(*page, WEBSITES..=ALLOWANCES))
}

pub(super) fn saved_list(path: &Path) -> Option<EntityId> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub(super) fn save_list(path: &Path, list: Option<EntityId>) -> std::io::Result<()> {
    let value = list.map(|id| id.to_string()).unwrap_or_default();
    write_preference(path, &value)
}

fn write_preference(path: &Path, value: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, value)
}

pub(super) fn path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("com", "focuser", "Focuser")
        .map(|dirs| dirs.data_local_dir().join("last-page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_legacy_destinations() {
        for (stored, page, dashboard, rules) in [
            ("0", WEBSITES, DASHBOARD, WEBSITES),
            ("1", BLOCK_LISTS, BLOCK_LISTS, WEBSITES),
            ("2", SCHEDULE, DASHBOARD, WEBSITES),
            ("3", DASHBOARD, DASHBOARD, WEBSITES),
            ("4", SETTINGS, DASHBOARD, WEBSITES),
            ("5", APPLICATIONS, DASHBOARD, APPLICATIONS),
            ("Allowances", ALLOWANCES, DASHBOARD, ALLOWANCES),
        ] {
            let preference = Navigation::parse(stored).unwrap();
            assert_eq!(
                (preference.page, preference.dashboard, preference.rules),
                (page, dashboard, rules)
            );
        }
    }

    #[test]
    fn restore_independent_tabs_and_reject_invalid_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last-page");
        assert_eq!(Navigation::load(&path), Navigation::default());
        let preferences = Navigation {
            page: SETTINGS,
            dashboard: DASHBOARD,
            dashboard_tab: 1,
            rules: ALLOWANCES,
        };
        preferences.save(&path).unwrap();
        assert_eq!(Navigation::load(&path), preferences);
        for invalid in [
            "unavailable",
            "-1",
            "42",
            "v2 4 2 1 5",
            "v2 4 3 6 5",
            "v2 4 3 1 2",
        ] {
            fs::write(&path, invalid).unwrap();
            assert_eq!(Navigation::load(&path), Navigation::default());
        }
    }
}
