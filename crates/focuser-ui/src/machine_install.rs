//! Installer-only maintenance. Never load the webview, user database, or
//! desktop plugins for these commands.

use std::process::Command;

pub(crate) fn run(operation: &str) -> Result<(), String> {
    let operation = match operation {
        "--retire-startup-task" => "Retire",
        "--register-machine-startup" => "Register",
        _ => return Err("Unknown machine installer operation".into()),
    };
    if !crate::elevation_status().map_err(|err| err.to_string())? {
        return Err("Machine installer maintenance requires administrator privileges".into());
    }
    require_machine_binary(operation == "Retire").map_err(|err| err.to_string())?;
    focuser_common::windows_shell::verify_interactive_user().map_err(|err| err.to_string())?;
    let system = focuser_common::windows_paths::system_directory().map_err(|e| e.to_string())?;
    // All parameters are fixed at build time. No user-supplied path, shell
    // fragment, or task action reaches this invocation.
    let script = format!(
        "& {{ {} }} '{operation}'",
        include_str!("../nsis/machine-startup.ps1")
    );
    let mut command = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    let result = command
        .current_dir(&system)
        .env("PATH", &system)
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|err| err.to_string())?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).trim().to_owned());
    }
    Ok(())
}

pub(crate) fn require_machine_binary(allow_staged_copy: bool) -> std::io::Result<()> {
    let install = focuser_common::windows_paths::program_files(false)?.join("Focuser Machine");
    let running = std::env::current_exe()?;
    if running == install.join("focuser-ui.exe")
        || (allow_staged_copy && running == install.join("focuser-migration.exe"))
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
