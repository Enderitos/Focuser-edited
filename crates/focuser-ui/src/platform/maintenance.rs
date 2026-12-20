//! One-shot upgrade shutdown. The tray message only locates a pipe. Windows
//! supplies the pipe peer identities before either side accepts a request.
use std::{
    io::{self, Read},
    os::windows::io::AsRawHandle,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, ServerOptions},
    runtime::Builder,
    sync::oneshot,
    time::timeout,
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, WPARAM},
        System::{
            Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::WindowsAndMessaging::{
            FindWindowW, GetPropW, GetWindowThreadProcessId, PostMessageW, RemovePropW, SetPropW,
            WM_APP,
        },
    },
    core::{PCWSTR, w},
};

use super::{instance, startup_recovery};
use crate::{AppState, machine_install};

pub(super) const SHUTDOWN: u32 = WM_APP + 10;
const READY: u8 = 1;
const ACCEPTED: u8 = 2;
const REFUSED: u8 = 3;
const CONFIRM: u8 = 4;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const CAPABILITY: PCWSTR = w!("FocuserUpgradeShutdown");

pub(super) fn advertise(window: HWND) -> Result<()> {
    // SAFETY: The tray thread owns window and the property is a scalar marker.
    unsafe { SetPropW(window, CAPABILITY, HANDLE(1 as _)) }?;
    Ok(())
}

pub(super) fn unadvertise(window: HWND) {
    // SAFETY: The tray thread is destroying its own window.
    let _ = unsafe { RemovePropW(window, CAPABILITY) };
}

fn pipe_name(setup_pid: u32) -> String {
    format!(r"\\.\pipe\Focuser.Upgrade.{setup_pid}")
}

fn require_peer(pid: u32) -> Result<instance::Process> {
    // SAFETY: Query access only. Process owns the returned handle.
    let process =
        instance::Process(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
    ensure!(
        instance::session(pid)? == instance::session(std::process::id())?
            && crate::windows_process_is_elevated(process.0)?
            && focuser_common::windows_shell::is_current_process_user(process.0)?,
        "Upgrade shutdown requires the same administrator account and desktop session"
    );
    Ok(process)
}

pub(crate) fn request_shutdown(resident_pid: u32) -> Result<()> {
    startup_recovery::verify_setup_enrollment(resident_pid)?;
    let resident = require_peer(resident_pid)?;
    ensure!(resident.image()? == machine_install::machine_ui_path()?);
    // SAFETY: These calls inspect a borrowed window and its scalar properties.
    let window = unsafe { FindWindowW(w!("FocuserNativeTray"), None) }.context(
        "Focuser's tray is unavailable. Wait for it to finish starting and retry setup.",
    )?;
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
    ensure!(
        owner == resident_pid,
        "The Focuser tray owner could not be verified."
    );
    if unsafe { GetPropW(window, CAPABILITY) }.is_invalid() {
        bail!("Installed Focuser does not support automatic upgrade shutdown.");
    }

    let setup_pid = std::process::id();
    // PowerShell owns the writing end of stdin. If its transaction ends or
    // setup is interrupted, withdraw the request even while Slint is closing.
    let (cancel, cancelled) = oneshot::channel();
    std::thread::Builder::new()
        .name("focuser-setup-cancellation".into())
        .spawn(move || {
            let _ = io::stdin().read(&mut [0]);
            let _ = cancel.send(());
        })?;
    Builder::new_current_thread().enable_all().build()?.block_on(async {
        let mut pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(pipe_name(setup_pid))?;
        // SAFETY: The message carries a scalar PID. It grants no authority.
        unsafe { PostMessageW(window, SHUTDOWN, WPARAM(setup_pid as usize), LPARAM(0)) }?;
        let exchange = async {
            pipe.connect().await?;
            let mut client = 0;
            // SAFETY: The pipe handle and the out parameter remain live.
            unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut client) }?;
            ensure!(client == resident_pid, "The upgrade pipe client was not the verified resident.");
            startup_recovery::verify_setup_enrollment(client)?;
            let mut reply = pipe.read_u8().await?;
            if reply == READY {
                pipe.write_u8(CONFIRM).await?;
                reply = pipe.read_u8().await?;
            }
            match reply {
                ACCEPTED => Ok(()),
                REFUSED => {
                    let length = pipe.read_u32().await? as usize;
                    ensure!((1..=8192).contains(&length), "Invalid Focuser shutdown response.");
                    let mut reason = vec![0; length];
                    pipe.read_exact(&mut reason).await?;
                    bail!("{}", String::from_utf8(reason)?)
                }
                _ => bail!("Focuser returned an unrecognized shutdown response."),
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => bail!("Setup ended before Focuser completed the shutdown request."),
            result = timeout(Duration::from_secs(20), exchange) => result
                .context("Focuser did not answer the upgrade request. Close any open Focuser menus or dialogs and retry setup.")?,
        }
    })
}

fn protection_check(state: &AppState, allowed: impl FnOnce() -> Result<()>) -> Result<()> {
    let engine = state.engine.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => anyhow::anyhow!("Focuser is busy. Wait for the current operation to finish, then retry setup."),
        std::sync::TryLockError::Poisoned(_) => anyhow::anyhow!("Focuser could not read its protection state. Keep it running and save the setup details for support."),
    })?;
    if let Some(reason) = crate::quit_protection_reason(&engine) {
        bail!(
            "{reason}. Wait for the protection to end or unlock it from Focuser using its authorized controls, then retry setup."
        );
    }
    // Hold the engine across authorization so a new protection cannot be
    // applied between the final check and the recovery marker.
    allowed()
}

pub(super) fn receive_shutdown(
    setup_pid: usize,
    state: &AppState,
    close_ui: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let setup_pid = u32::try_from(setup_pid)?;
    let caller = require_peer(setup_pid)?;
    ensure!(machine_install::is_setup_helper(&caller.image()?)?);
    machine_install::require_machine_binary(false)?;
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut pipe = ClientOptions::new()
                // SECURITY_IDENTIFICATION prevents the server impersonating the tray.
                .security_qos_flags(0x0001_0000)
                .open(pipe_name(setup_pid))?;
            let mut server = 0;
            // SAFETY: The pipe handle and the out parameter remain live.
            unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut server) }?;
            ensure!(server == setup_pid, "Upgrade pipe server identity changed.");
            let decision = async {
                protection_check(state, || Ok(()))?;
                close_ui()?;
                // If setup stopped or was interrupted while the child was closing,
                // it cannot confirm this request and the resident stays running.
                timeout(IO_TIMEOUT, async {
                    pipe.write_u8(READY).await?;
                    if pipe.read_u8().await? != CONFIRM {
                        return Err(io::Error::other("Setup did not confirm shutdown."));
                    }
                    Ok(())
                })
                .await??;
                protection_check(state, startup_recovery::record_setup_exit)
            }
            .await;
            match decision {
                Ok(()) => {
                    // Once the authorized exit is durable, finish shutting down
                    // even if the installer disconnects while receiving the reply.
                    let _ = timeout(IO_TIMEOUT, pipe.write_u8(ACCEPTED)).await;
                    Ok(true)
                }
                Err(error) => {
                    let reason: String = format!("{error:#}").chars().take(2048).collect();
                    let _ = timeout(IO_TIMEOUT, async {
                        pipe.write_u8(REFUSED).await?;
                        pipe.write_u32(reason.len() as u32).await?;
                        pipe.write_all(reason.as_bytes()).await
                    })
                    .await;
                    Ok(false)
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::{BlockList, Protection};
    use focuser_core::{BlockEngine, Database};

    #[test]
    fn shutdown_uses_current_protection_before_authorizing_exit() -> Result<()> {
        for protected in [false, true] {
            let db = Database::open_in_memory()?;
            let mut list = BlockList::new("Deep Work");
            list.enabled = true;
            let now = chrono::Utc::now();
            list.protection = Some(Protection {
                prevent_service_stop: protected,
                prevent_uninstall: false,
                prevent_modification: false,
                started_at: now,
                expires_at: Some(now + chrono::Duration::minutes(30)),
            });
            db.create_block_list(&list)?;
            let state = AppState::new_headless(BlockEngine::new(db)?);
            let mut authorized = false;
            let result = protection_check(&state, || {
                authorized = true;
                Ok(())
            });
            assert_eq!(authorized, !protected);
            if protected {
                let reason = result.unwrap_err().to_string();
                assert!(reason.contains("Deep Work") && reason.contains("retry setup"));
            } else {
                result?;
            }
        }
        Ok(())
    }
}
