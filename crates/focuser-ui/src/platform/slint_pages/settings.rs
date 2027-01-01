use std::{fs, io::Read, path::Path};

use focuser_app::{Command, CommandResult, command::BrowserStatus};
use focuser_common::types::EntityId;
use slint::Model;

use super::{WebsitesWindow, model};
use crate::{
    native,
    platform::{
        settings_files::Picker,
        slint_backend::{Backend, ListSummary, Request, SettingsStatus, execute},
        slint_websites::{DuplicateSource, SettingsBrowser, SettingsValues},
    },
    sound,
};

pub(super) fn publish_duplicate_sources(
    view: &WebsitesWindow,
    lists: &[ListSummary],
    focus_lock: Option<EntityId>,
) {
    let rows: Vec<_> = lists
        .iter()
        .map(|summary| {
            let list = &summary.list;
            let protected = list.has_active_protection()
                || focus_lock == Some(list.id)
                || list
                    .intentional_override_protection
                    .as_ref()
                    .is_some_and(|scope| scope.is_active());
            let protection = if list.temporary_unlock_until().is_some() {
                "Temporary edit"
            } else if protected {
                "Protected"
            } else {
                "Unlocked"
            };
            let schedule = if list.schedule.is_some() {
                "Schedule included"
            } else {
                "No schedule"
            };
            let allowances = if summary.list_allowance {
                "Allowance included"
            } else {
                "No list allowance"
            };
            let override_status = match &list.intentional_override {
                Some(config) if config.enabled => "Enabled · Included",
                Some(_) => "Disabled · Included",
                None => "Unconfigured",
            };
            let websites = summary.website_count;
            let apps = summary.application_count;
            let site_label = if websites == 1 { "website" } else { "websites" };
            let app_label = if apps == 1 { "app" } else { "apps" };
            DuplicateSource {
                id: list.id.to_string().into(),
                rules: format!("{websites} {site_label} · {apps} {app_label}").into(),
                schedule_allowances: format!("{schedule} · {allowances}").into(),
                override_status: override_status.into(),
                protection: protection.into(),
                protected,
            }
        })
        .collect();
    if !view.get_duplicate_sources().iter().eq(rows.iter().cloned()) {
        view.set_duplicate_sources(model(rows));
    }
}

pub(super) fn refresh(view: &WebsitesWindow, state: &Backend) -> Result<(), String> {
    let SettingsStatus {
        locked,
        startup_locked,
        restore_locked,
        startup,
        recovery,
    } = state.call(Request::Settings)?;
    let CommandResult::Count(retention) = run(state, Command::GetStatsRetention)? else {
        return Err("Could not read statistics retention.".into());
    };
    let CommandResult::Text(version) = run(state, Command::AppVersion)? else {
        return Err("Could not read the application version.".into());
    };
    let grace = setting(
        state,
        keys::GRACE,
        &focuser_app::DEFAULT_GRACE_PERIOD_SECS.to_string(),
    )?;
    let sound_file = setting(state, sound::FILE, "")?;
    view.set_settings_values(SettingsValues {
        ready: true,
        version: format!(
            "Focuser {}",
            version
                .strip_suffix(".0")
                .filter(|_| !version.contains(['-', '+']))
                .unwrap_or(&version)
        )
        .into(),
        startup_available: startup.is_some(),
        startup: startup.unwrap_or_default(),
        startup_locked,
        startup_recovery: recovery.into(),
        close_browsers: setting(state, keys::CLOSE, "true")? == "true",
        grace: grace.into(),
        spare_automation: setting(state, keys::SPARE, "false")? == "true",
        guard_extensions: setting(state, keys::GUARD, "true")? == "true",
        phase_sound: setting(state, sound::ENABLED, "false")? == "true",
        volume: setting(state, sound::VOLUME, &sound::DEFAULT_VOLUME.to_string())?.into(),
        sound_file: Path::new(&sound_file)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .into(),
        retention: retention.to_string().into(),
        locked,
        restore_locked,
    });
    view.set_settings_browsers(model(
        browser_status(state)?
            .into_iter()
            .map(|browser| {
                let (detail, action) = if browser.extension_connected && browser.incognito_allowed {
                    ("Extension connected", "")
                } else if browser.extension_connected {
                    (
                        "Extension needs private window access",
                        "Extension settings",
                    )
                } else if browser.running {
                    ("Running without the extension", "Install extension")
                } else {
                    ("Not running", "Install extension")
                };
                SettingsBrowser {
                    name: browser.display_name.into(),
                    detail: detail.into(),
                    action: action.into(),
                    connected: browser.extension_connected,
                    running: browser.running,
                    covered: browser.extension_connected && browser.incognito_allowed,
                }
            })
            .collect(),
    ));
    Ok(())
}

mod keys {
    pub use focuser_app::{
        SETTING_CLOSE_BROWSERS as CLOSE, SETTING_GRACE_PERIOD as GRACE,
        SETTING_GUARD_EXTENSIONS_PAGE as GUARD, SETTING_SPARE_AUTOMATION as SPARE,
    };
}

pub(super) fn save(state: &Backend, key: &str, value: &str) -> Result<(), String> {
    match key {
        "startup" => return state.call(Request::SetStartup(value == "true")),
        "retention" => {
            return run(
                state,
                Command::SetStatsRetention {
                    days: number(value, 1, 36_500)?,
                },
            )
            .map(drop);
        }
        keys::CLOSE | keys::SPARE | keys::GUARD | sound::ENABLED
            if matches!(value, "true" | "false") => {}
        keys::GRACE => {
            number(value, 5, 3600)?;
        }
        sound::VOLUME => {
            number(value, 0, 100)?;
        }
        _ => return Err("Unrecognized setting.".into()),
    }
    run(
        state,
        Command::SetSetting {
            key: key.into(),
            value: value.trim().into(),
        },
    )
    .map(drop)
}

pub(super) fn action(
    view: &WebsitesWindow,
    state: &Backend,
    action: &str,
) -> Result<&'static str, String> {
    match action {
        "preview-sound" => {
            let file = setting(state, sound::FILE, "")?;
            let volume = setting(state, sound::VOLUME, &sound::DEFAULT_VOLUME.to_string())?
                .parse()
                .unwrap_or(sound::DEFAULT_VOLUME);
            sound::preview_selected(&file, volume).map(|()| "")
        }
        "choose-sound" => {
            let Some(path) = Picker::Sound.pick(view)? else { return Ok(""); };
            let path = path.to_str().ok_or("This audio filename cannot be saved.")?;
            set_sound_file(state, path)
        }
        "builtin-sound" => set_sound_file(state, ""),
        "reset" => run(state, Command::ResetSettings).map(|_| "Preferences reset."),
        "delete" => run(state, Command::DeleteAllData).map(|_| "Focuser data deleted."),
        "import" => {
            let Some(path) = Picker::Import.pick(view)? else { return Ok(""); };
            let mut bytes = Vec::new();
            fs::File::open(path).and_then(|file| {
                file.take(focuser_app::MAX_CONFIGURATION_BYTES as u64 + 1).read_to_end(&mut bytes)
            }).map_err(|error| format!("Could not read the configuration file: {error}"))?;
            let json = String::from_utf8(bytes).map_err(|_| "The configuration file must be UTF-8.")?;
            run(state, Command::ImportConfiguration { json })?;
            Ok("Configuration restored. Your previous configuration is in the Backups folder.")
        }
        "export" => {
            let Some(path) = Picker::Export.pick(view)? else { return Ok(""); };
            let CommandResult::Text(json) = run(state, Command::ExportConfiguration)? else {
                return Err("Could not export the configuration.".into());
            };
            // A failed write leaves any previous export in place.
            let temporary = path.with_extension(format!("{}.tmp", focuser_common::types::new_id()));
            let result = fs::write(&temporary, json).and_then(|()| fs::rename(&temporary, &path));
            if let Err(error) = result {
                let _ = fs::remove_file(temporary);
                return Err(format!("Could not save the configuration file: {error}"));
            }
            Ok("Configuration exported.")
        }
        "backups" => {
            let dirs = directories::ProjectDirs::from("com", "focuser", "Focuser")
                .ok_or("Could not locate the Focuser data folder.")?;
            let path = dirs.data_dir().join("backups");
            if !path.is_dir() {
                return Ok("Recovery files will appear after your first import.");
            }
            open(path.to_str().ok_or("Could not open the Backups folder.")?).map(|()| "")
        }
        "repository" => open("https://github.com/Enderitos/Focuser-edited").map(|()| ""),
        "updates" => open("https://github.com/aadeshrao123/Focuser/releases").map(|()| ""),
        "rust" => open("https://www.rust-lang.org/").map(|()| ""),
        "slint" => open("https://slint.dev/").map(|()| ""),
        "focuser-license" => open("https://github.com/Enderitos/Focuser-edited/blob/native-win32-website-management/LICENSE").map(|()| ""),
        "rust-licenses" => open("https://www.rust-lang.org/policies/licenses").map(|()| ""),
        "slint-licenses" => open("https://github.com/slint-ui/slint/tree/v1.19.1/LICENSES").map(|()| ""),
        "inter-license" => open("https://github.com/Enderitos/Focuser-edited/blob/native-win32-website-management/crates/focuser-ui/native-ui/Inter-OFL.txt").map(|()| ""),
        "lucide-license" => open("https://github.com/Enderitos/Focuser-edited/blob/native-win32-website-management/crates/focuser-ui/native-ui/Lucide-LICENSE.txt").map(|()| ""),
        _ => Err("Unrecognized Settings action.".into()),
    }
}

pub(super) fn browser_action(state: &Backend, index: i32) -> Result<(), String> {
    let browsers = browser_status(state)?;
    let browser = browsers.get(index as usize).ok_or("Unknown browser.")?;
    if browser.extension_connected && browser.incognito_allowed {
        return Ok(());
    }
    let url = if browser.extension_connected {
        crate::extension_settings_url(&browser.display_name)
    } else {
        &browser.store_url
    };
    native::open_extension_url(&browser.launch_name, url)
}

pub(super) fn feedback(view: &WebsitesWindow, result: Result<&str, String>) {
    view.set_settings_failed(result.is_err());
    view.set_settings_notice(
        result
            .map(str::to_owned)
            .unwrap_or_else(|error| error)
            .into(),
    );
}

fn open(target: &str) -> Result<(), String> {
    focuser_common::windows_shell::open_as_interactive_user(target, "")
        .map_err(|error| error.to_string())
}

fn browser_status(state: &Backend) -> Result<Vec<BrowserStatus>, String> {
    match run(state, Command::GetBrowserStatus)? {
        CommandResult::BrowserStatus(browsers) => Ok(browsers),
        _ => Err("Could not read browser extension status.".into()),
    }
}

fn set_sound_file(state: &Backend, value: &str) -> Result<&'static str, String> {
    run(
        state,
        Command::SetSetting {
            key: sound::FILE.into(),
            value: value.into(),
        },
    )?;
    Ok("Focus chime saved.")
}

fn number(value: &str, min: u32, max: u32) -> Result<u32, String> {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("Enter a whole number between {min} and {max}."))
}

fn setting(state: &Backend, key: &str, default: &str) -> Result<String, String> {
    match run(
        state,
        Command::GetSetting {
            key: key.into(),
            default: Some(default.into()),
        },
    )? {
        CommandResult::Setting(Some(value)) => Ok(value),
        _ => Err(format!("Could not read {key}.")),
    }
}

fn run(state: &Backend, command: Command) -> Result<CommandResult, String> {
    execute(state, command).map_err(|error| error.to_string())
}
