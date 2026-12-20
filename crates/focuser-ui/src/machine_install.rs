//! Installer-only maintenance. Never load the webview, user database, or
//! desktop plugins for these commands.

use std::{os::windows::process::CommandExt, process::Command};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
    let recovery = if cfg!(feature = "desktop") {
        ""
    } else {
        " -NativeRecovery"
    };
    let script = format!(
        "& {{ {} }} '{operation}' {}{recovery}",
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
    #[cfg(not(feature = "desktop"))]
    if operation == "Register"
        && let Err(error) = crate::platform::startup_recovery::start_after_install()
    {
        // Registration has already committed. Keep the installation valid if
        // the scheduler cannot immediately start the desktop.
        eprintln!("The protected startup task was registered but could not be started: {error:#}");
    }
    Ok(())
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
