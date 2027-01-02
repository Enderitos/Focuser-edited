use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::types::{EntityId, new_id};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SharedAllowanceConfig {
    pub minutes: u32,
}

impl SharedAllowanceConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=1440).contains(&self.minutes) {
            return Err("shared allowance must be between 1 minute and 24 hours".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SharedAllowanceStatus {
    pub block_list_id: EntityId,
    pub limit_secs: u32,
    pub remaining_secs: u32,
    pub active: bool,
}

/// What an allowance targets: a domain or an application.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Type)]
#[serde(tag = "kind", content = "value")]
pub enum AllowanceMatch {
    /// A domain (matches the domain itself and any subdomain).
    Domain(String),
    /// An app matched by executable name (e.g., "steam.exe").
    AppExecutable(String),
    AppPath(String),
    AppWindowTitle(String),
    AppFolder {
        path: String,
        include_subfolders: bool,
    },
}

impl AllowanceMatch {
    pub fn display(&self) -> &str {
        self.value_str()
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Domain(_) => "domain",
            Self::AppExecutable(_) => "app",
            Self::AppPath(_) => "app_path",
            Self::AppWindowTitle(_) => "app_title",
            Self::AppFolder {
                include_subfolders: false,
                ..
            } => "app_folder",
            Self::AppFolder {
                include_subfolders: true,
                ..
            } => "app_tree",
        }
    }

    pub fn value_str(&self) -> &str {
        match self {
            Self::Domain(v)
            | Self::AppExecutable(v)
            | Self::AppPath(v)
            | Self::AppWindowTitle(v) => v,
            Self::AppFolder { path, .. } => path,
        }
    }

    pub fn app_match(&self) -> Option<crate::types::AppMatchType> {
        use crate::types::AppMatchType;
        Some(match self {
            Self::Domain(_) => return None,
            Self::AppExecutable(name) => AppMatchType::ExecutableName(name.clone()),
            Self::AppPath(path) => AppMatchType::ExecutablePath(path.clone()),
            Self::AppWindowTitle(title) => AppMatchType::WindowTitle(title.clone()),
            Self::AppFolder {
                path,
                include_subfolders,
            } => AppMatchType::ExecutableFolder {
                path: path.clone(),
                include_subfolders: *include_subfolders,
            },
        })
    }

    /// Application allowances never match domains.
    pub fn matches_hostname(&self, hostname: &str) -> bool {
        match self {
            Self::Domain(d) => crate::host::host_matches(d, hostname),
            _ => false,
        }
    }
}

/// A user-configured daily time budget for a domain or app.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct Allowance {
    pub id: EntityId,
    pub target: AllowanceMatch,
    pub daily_limit_secs: u32,
    /// If true, only count time when the tab/app is actively focused.
    /// If false, count as long as it's open.
    pub strict_mode: bool,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

impl Allowance {
    pub fn new(target: AllowanceMatch, daily_limit_secs: u32, strict_mode: bool) -> Self {
        Self {
            id: new_id(),
            target,
            daily_limit_secs,
            strict_mode,
            enabled: true,
            created_at: Utc::now(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.daily_limit_secs < 60 || self.daily_limit_secs > 24 * 3600 {
            return Err("daily limit must be between 1 minute and 24 hours".into());
        }
        if self.target.value_str().trim().is_empty() {
            return Err("allowance target cannot be empty".into());
        }
        if let AllowanceMatch::AppFolder { path, .. } = &self.target
            && crate::block::normalized_windows_path(path).is_none()
        {
            return Err("enter an absolute Windows executable folder".into());
        }
        Ok(())
    }
}

/// A snapshot of an allowance with today's usage, for the UI.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AllowanceStatus {
    #[serde(default)]
    pub paused_by_shared: bool,
    pub allowance: Allowance,
    pub used_today_secs: u32,
    /// `remaining = max(daily_limit - used, 0)`.
    pub remaining_secs: u32,
    /// True once `used_today_secs >= daily_limit_secs`.
    pub exhausted: bool,
}

impl AllowanceStatus {
    /// A denied editor row can have no usable measurement. With a positive
    /// limit, a real zero cannot exhaust the allowance.
    pub fn usage_unavailable(&self) -> bool {
        self.exhausted && self.used_today_secs == 0 && self.allowance.daily_limit_secs > 0
    }

    pub fn new(allowance: Allowance, used_today_secs: u32) -> Self {
        let remaining_secs = allowance.daily_limit_secs.saturating_sub(used_today_secs);
        let exhausted = used_today_secs >= allowance.daily_limit_secs;
        Self {
            allowance,
            paused_by_shared: false,
            used_today_secs,
            remaining_secs,
            exhausted,
        }
    }
}

/// Tick payload from the extension / app watcher.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AllowanceTick {
    /// Full URL for path/keyword rules. Old extensions cannot spend shared time.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub shared_active: bool,
    #[serde(default)]
    pub shared_only: bool,
    /// Hostname of the active tab (e.g., "youtube.com"). None for app ticks.
    pub hostname: Option<String>,
    /// App executable name (e.g., "steam.exe"). None for web ticks.
    pub app_exe: Option<String>,
    /// True if this is the user-focused tab/window.
    pub active: bool,
    /// Tick source identifier (e.g., "chrome-extension", "windows-app-watcher").
    pub source: String,
    /// Seconds elapsed since the last tick (defaults to 5 if missing).
    /// Clamped to [1, 120] server-side.
    #[serde(default)]
    pub increment_secs: Option<u32>,
}
