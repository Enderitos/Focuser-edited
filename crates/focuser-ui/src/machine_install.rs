//! Installer-only maintenance. Never load the webview, user database, or
//! desktop plugins for these commands.

use std::{os::windows::process::CommandExt, process::Command};

#[cfg(not(feature = "desktop"))]
#[path = "uninstall_data.rs"]
mod uninstall_data;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(feature = "desktop")]
pub(crate) fn run(operation: &str) -> Result<(), String> {
    let (operation, staged) = match operation {
        "--prepare-machine-install" => ("Prepare", true),
        "--retire-startup-task" => ("Retire", false),
        "--register-machine-startup" => ("Register", false),
        _ => return Err("Unknown machine installer operation".into()),
    };
    if !crate::elevation_status().map_err(|err| err.to_string())? {
        return Err("Machine installer maintenance requires administrator privileges".into());
    }
    require_machine_binary(staged).map_err(|err| err.to_string())?;
    focuser_common::windows_shell::verify_interactive_user().map_err(|err| err.to_string())?;
    let system = focuser_common::windows_paths::system_directory().map_err(|e| e.to_string())?;
    // The operation is fixed and the PID comes from this process. No user-supplied path, shell
    // fragment, or task action reaches this invocation.
    let script = format!(
        "& {{ {} }} '{operation}' {}",
        include_str!("../nsis/machine-startup.ps1"),
        std::process::id()
    );
    let mut command = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    let result = command
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(&system)
        .env("PATH", &system)
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|err| err.to_string())?;
    let diagnostics = String::from_utf8_lossy(&result.stdout);
    if !diagnostics.trim().is_empty() {
        println!("{}", diagnostics.trim());
    }
    if !result.status.success() {
        return Err(format!(
            "Windows setup helper exited with {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(not(feature = "desktop"))]
pub(crate) fn native_setup_entry() -> Option<anyhow::Result<()>> {
    let image = match std::env::current_exe() {
        Ok(image) => image,
        Err(error) => return Some(Err(error.into())),
    };
    match focuser_common::windows_paths::is_native_setup_image(&image) {
        Ok(false) => return None,
        Ok(true) => {}
        Err(error) => return Some(Err(error.into())),
    }
    Some(run_native_setup(&image))
}

#[cfg(not(feature = "desktop"))]
fn run_native_setup(image: &std::path::Path) -> anyhow::Result<()> {
    use std::{io::Write, process::Stdio};

    use anyhow::{Context, bail, ensure};

    ensure!(
        is_setup_helper(image)?,
        "Focuser setup payload is not installed"
    );
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next();
    if matches!(
        command.as_deref(),
        Some("--native-user-shortcuts" | "--native-user-remove-data")
    ) {
        ensure!(
            !crate::elevation_status()?,
            "Focuser account maintenance must run unelevated"
        );
        focuser_common::windows_shell::verify_interactive_user()?;
        if command.as_deref() == Some("--native-user-remove-data") {
            ensure!(
                !machine_ui_path()?.try_exists()?,
                "Focuser is still installed"
            );
            return uninstall_data::remove();
        }
        return run_shortcuts(arguments.next().as_deref());
    }
    ensure!(
        crate::elevation_status()?,
        "Focuser setup requires administrator privileges"
    );
    focuser_common::windows_shell::verify_interactive_user()?;

    let operation = match command.as_deref() {
        Some("--native-setup-install") => "Install",
        Some("--native-setup-uninstall") => "Uninstall",
        Some("--native-setup-open") => "Open",
        Some("--native-setup-clean-user") => {
            ensure!(
                !machine_ui_path()?.try_exists()?,
                "Focuser is still installed"
            );
            let action = match arguments.next().as_deref() {
                Some("shortcuts") => "--native-user-shortcuts remove",
                Some("data") => "--native-user-remove-data",
                _ => bail!("Unknown Focuser account cleanup option"),
            };
            return crate::platform::slint_launch::run_setup_user_child(image, action);
        }
        Some("--native-setup-activate") => {
            let allow_cold_start = match arguments.next().as_deref() {
                Some("resident") => false,
                Some("desktop") => true,
                _ => bail!("Unknown setup activation mode"),
            };
            return crate::platform::instance::open_from_setup(allow_cold_start);
        }
        Some("--native-setup-shortcuts") => {
            use std::os::windows::fs::OpenOptionsExt;

            let action = arguments.next();
            let action = shortcut_action(action.as_deref())?;
            let workspace = image
                .parent()
                .and_then(std::path::Path::parent)
                .context("Missing Focuser setup workspace")?;
            // Setup already created this lock. Keep replacement and uninstall from
            // racing the shortcut change while the unelevated child is running.
            let _lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(workspace.join("operation.lock"))
                .context("Another Focuser setup operation may be in progress")?;
            ensure!(
                machine_ui_path()?.try_exists()? == (action != "remove"),
                "The installation changed before shortcuts could be updated"
            );
            return crate::platform::slint_launch::run_setup_user_child(
                image,
                &format!("--native-user-shortcuts {action}"),
            );
        }
        Some("--native-setup-enrolled") => {
            let pid = arguments.next().context("missing resident PID")?.parse()?;
            return crate::platform::startup_recovery::verify_setup_enrollment(pid);
        }
        Some("--native-setup-shutdown" | "--native-setup-upgrade-shutdown") => {
            let pid = arguments.next().context("missing resident PID")?.parse()?;
            let transaction = arguments.next();
            ensure!(
                transaction.is_some()
                    == (command.as_deref() == Some("--native-setup-upgrade-shutdown"))
                    && arguments.next().is_none(),
                "Invalid setup shutdown arguments"
            );
            return crate::platform::maintenance::request_shutdown(pid, transaction.as_deref());
        }
        Some("--native-setup-authorized-exit") => {
            return crate::platform::startup_recovery::verify_setup_exit();
        }
        Some("--native-setup-upgrade-exit") => {
            let transaction = arguments.next().context("Missing upgrade transaction")?;
            return crate::platform::startup_recovery::verify_upgrade_exit(&transaction);
        }
        Some("--native-setup-ready") => {
            let pid = arguments.next().map(|arg| arg.parse()).transpose()?;
            return crate::platform::startup_recovery::verify_setup_resident(pid);
        }
        Some("--native-setup-remove-hosts") => {
            ensure!(
                !machine_ui_path()?.try_exists()?,
                "Focuser is still installed"
            );
            return crate::blocker::remove_hosts_blocks().map_err(anyhow::Error::msg);
        }
        _ => bail!("Unknown native setup operation"),
    };
    let digest = arguments
        .next()
        .context("Missing setup build identity digest")?;
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Invalid setup build identity digest"
    );
    let remove_data = match (operation, arguments.next().as_deref()) {
        ("Uninstall", Some("1")) => "$true",
        ("Uninstall", Some("0") | None) | ("Install" | "Open", None) => "$false",
        _ => bail!("Invalid application-data removal option"),
    };
    ensure!(arguments.next().is_none(), "Unexpected native setup option");

    // Send fixed source through stdin. A command-line script would exceed the
    // Windows length limit. Setup never loads script code from the stage.
    let script = format!(
        "try {{ & {{\n{}\n{}\nInvoke-NativeSetup '{operation}' '{digest}' {remove_data}\n}} 'Register' {} -NativeRecovery -DefineOnly }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 1 }}\nexit 0",
        include_str!("../nsis/machine-startup.ps1"),
        include_str!("../nsis/native-upgrade.ps1"),
        std::process::id(),
    );
    let system = focuser_common::windows_paths::system_directory()?;
    let mut child = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(&system)
        .env("PATH", &system)
        .env_remove("PSModulePath")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "& ([ScriptBlock]::Create([Console]::In.ReadToEnd()))",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    let sent = child
        .stdin
        .take()
        .context("missing setup script pipe")?
        .write_all(script.as_bytes());
    let status = child.wait()?;
    sent?;
    ensure!(
        status.success(),
        "Native setup failed ({status}). See details above."
    );
    Ok(())
}

#[cfg(not(feature = "desktop"))]
fn shortcut_action(argument: Option<&str>) -> anyhow::Result<&'static str> {
    match argument {
        Some("0") => Ok("0"),
        Some("1") => Ok("1"),
        Some("remove") => Ok("remove"),
        _ => anyhow::bail!("Unknown setup shortcut option"),
    }
}

#[cfg(not(feature = "desktop"))]
fn run_shortcuts(argument: Option<&str>) -> anyhow::Result<()> {
    let action = shortcut_action(argument)?;
    let system = focuser_common::windows_paths::system_directory()?;
    let script = format!(
        "& {{ {}\n}} '{action}'",
        include_str!("../nsis/native-shortcuts.ps1")
    );
    let status = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(&system)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()?;
    anyhow::ensure!(status.success(), "Focuser shortcut setup failed");
    Ok(())
}

#[cfg(not(feature = "desktop"))]
pub(crate) fn is_setup_helper(image: &std::path::Path) -> std::io::Result<bool> {
    let workspace =
        focuser_common::windows_paths::program_files(false)?.join("Focuser Machine Setup");
    Ok(image
        .file_name()
        .is_some_and(|name| name == "focuser-setup.exe")
        && image.parent().is_some_and(|stage| {
            stage
                .extension()
                .is_some_and(|extension| extension == "tmp")
                && stage.parent() == Some(workspace.as_path())
        }))
}

pub(crate) fn machine_ui_path() -> std::io::Result<std::path::PathBuf> {
    Ok(focuser_common::windows_paths::program_files(false)?
        .join("Focuser Machine")
        .join("focuser-ui.exe"))
}

pub(crate) fn require_machine_binary(allow_staged_copy: bool) -> std::io::Result<()> {
    verify_machine_binary_path(&std::env::current_exe()?, allow_staged_copy)
}

fn verify_machine_binary_path(
    running: &std::path::Path,
    allow_staged_copy: bool,
) -> std::io::Result<()> {
    let installed = machine_ui_path()?;
    if running == installed
        || (allow_staged_copy && running == installed.with_file_name("focuser-migration.exe"))
    {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "Elevated Windows maintenance requires the protected machine installation",
    ))
}

/// Call during single-threaded startup, before Tauri or the browser runtime
/// creates a thread. User runtime overrides are inappropriate for an elevated
/// desktop, which must use the machine-installed WebView2.
#[cfg(feature = "desktop")]
pub(crate) fn configure_elevated_webview() -> std::io::Result<()> {
    require_machine_binary(false)?;
    let runtime = focuser_common::windows_paths::machine_webview_runtime()?;
    // SAFETY: called from single-threaded startup before the GUI, Tokio, or
    // any background workers are initialized.
    unsafe {
        std::env::set_var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", runtime);
        std::env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--no-default-browser-check",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_only_accepts_the_expected_machine_paths() {
        let root = focuser_common::windows_paths::program_files(false).unwrap();
        let installed = root.join(r"Focuser Machine\focuser-ui.exe");
        let staged = root.join(r"Focuser Machine\focuser-migration.exe");

        assert_eq!(machine_ui_path().unwrap(), installed);
        assert!(verify_machine_binary_path(&installed, false).is_ok());
        assert!(verify_machine_binary_path(&installed, true).is_ok());
        assert!(verify_machine_binary_path(&staged, true).is_ok());
        assert_eq!(
            verify_machine_binary_path(&staged, false)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );

        for name in ["focuser-ui.exe", "focuser-migration.exe"] {
            let other = root.join("Other directory").join(name);
            assert_eq!(
                verify_machine_binary_path(&other, true).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
    }
}
