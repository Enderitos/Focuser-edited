//! One-shot upgrade shutdown. The tray message only locates a pipe. Windows
//! supplies the pipe peer identities before either side accepts a request.
use std::{
    fs,
    io::{self, Read},
    os::windows::io::AsRawHandle,
    path::Path,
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
pub(super) const UPGRADE_SHUTDOWN: u32 = WM_APP + 11;
const READY: u8 = 1;
const ACCEPTED: u8 = 2;
const REFUSED: u8 = 3;
const CONFIRM: u8 = 4;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const CAPABILITY: PCWSTR = w!("FocuserUpgradeShutdown");
const PROTECTED_CAPABILITY: PCWSTR = w!("FocuserProtectedUpgrade");

pub(super) fn advertise(window: HWND) -> Result<()> {
    // SAFETY: The tray thread owns window and the property is a scalar marker.
    unsafe { SetPropW(window, CAPABILITY, HANDLE(1 as _)) }?;
    unsafe { SetPropW(window, PROTECTED_CAPABILITY, HANDLE(1 as _)) }?;
    Ok(())
}

pub(super) fn unadvertise(window: HWND) {
    // SAFETY: The tray thread is destroying its own window.
    let _ = unsafe { RemovePropW(window, CAPABILITY) };
    let _ = unsafe { RemovePropW(window, PROTECTED_CAPABILITY) };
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

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug, PartialEq, Eq)]
struct VerifiedUpgrade<'a> {
    transaction: &'a str,
    coordinator: (u32, u64),
    coordinator_case_changed: bool,
}

fn validate_ticket(
    ticket: &str,
    transaction: &str,
    caller: (u32, u64),
    resident: u32,
    prior_marker: &str,
    next_marker: &str,
) -> Result<(u32, u64)> {
    ensure!(
        valid_id(transaction)
            && valid_id(prior_marker)
            && transaction == next_marker
            && transaction != prior_marker,
        "The upgrade transaction does not match the installed and staged builds."
    );
    let (pid, created) = caller;
    let (binding, coordinator) = ticket
        .split_once('|')
        .context("Missing upgrade coordinator")?;
    ensure!(
        binding == format!("{transaction}:{pid}:{created}:{resident}:{prior_marker}"),
        "No active in-place upgrade is authorized for this process."
    );
    let (pid, created) = coordinator
        .split_once(':')
        .context("Invalid upgrade coordinator")?;
    Ok((pid.parse()?, created.parse()?))
}

fn verify_upgrade<'a>(
    transaction: &'a str,
    caller: (u32, u64),
    resident: u32,
    image: &Path,
) -> Result<VerifiedUpgrade<'a>> {
    let stage = image.parent().context("Missing upgrade stage")?;
    let ticket = startup_recovery::upgrade_ticket()?;
    let prior =
        fs::read_to_string(machine_install::machine_ui_path()?.with_file_name("install-instance"))?;
    let next = fs::read_to_string(stage.join("payload").join("install-instance"))?;
    let coordinator = validate_ticket(&ticket, transaction, caller, resident, &prior, &next)?;
    let _peer = require_peer(coordinator.0).context("PowerShell coordinator peer check failed")?;
    Ok(VerifiedUpgrade {
        transaction,
        coordinator,
        coordinator_case_changed: startup_recovery::verify_upgrade_coordinator(coordinator)?,
    })
}

fn upgrade_shutdown_message(protected: bool, source: &str, case_changed: bool) -> Result<u32> {
    // These residents repeat the old case-sensitive PowerShell check.
    // Their ordinary shutdown clears recovery enrollment.
    let incompatible = case_changed
        && matches!(
            source,
            "72e4af81ed95905d27cf8d8e8f12882b24565bb3" | "751e331c40fc78ff531e04cbf29fa79700ba184f"
        );
    ensure!(
        protected && !incompatible,
        "This installed Focuser cannot automatically shut down for this upgrade with watchdog recovery. Wait for protection to end or unlock it through Focuser, use Quit from the tray, then rerun setup."
    );
    Ok(UPGRADE_SHUTDOWN)
}

fn installed_source() -> Result<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BuildIdentity {
        source_sha: String,
    }
    let path = machine_install::machine_ui_path()?.with_file_name("build-identity.json");
    Ok(serde_json::from_slice::<BuildIdentity>(&fs::read(path)?)?.source_sha)
}

pub(crate) fn request_shutdown(resident_pid: u32, transaction: Option<&str>) -> Result<()> {
    let setup_pid = std::process::id();
    let verify_request = || {
        let process = require_peer(setup_pid)?;
        verify_upgrade(
            transaction.context("Missing upgrade transaction")?,
            (setup_pid, process.creation_time()?),
            resident_pid,
            &process.image()?,
        )
    };
    let upgrade = if transaction.is_some() {
        // The transaction coordinator releases this helper only after binding
        // the ticket to its actual process and the preflighted payload.
        let mut ready = [0];
        io::stdin().read_exact(&mut ready)?;
        ensure!(ready == [b'\n'], "Missing upgrade authorization");
        Some(verify_request()?)
    } else {
        None
    };
    startup_recovery::verify_setup_enrollment(resident_pid)?;
    let resident = require_peer(resident_pid).context("Resident peer check failed")?;
    ensure!(
        resident.image()? == machine_install::machine_ui_path()?,
        "Resident image changed after preflight"
    );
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
    let lock_aware = !unsafe { GetPropW(window, CAPABILITY) }.is_invalid();
    let message = if let Some(request) = &upgrade {
        upgrade_shutdown_message(
            lock_aware && !unsafe { GetPropW(window, PROTECTED_CAPABILITY) }.is_invalid(),
            &installed_source()?,
            request.coordinator_case_changed,
        )?
    } else {
        ensure!(
            lock_aware,
            "Installed Focuser does not support automatic upgrade shutdown."
        );
        SHUTDOWN
    };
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
        unsafe { PostMessageW(window, message, WPARAM(setup_pid as usize), LPARAM(0)) }?;
        let exchange = async {
            pipe.connect().await?;
            let mut client = 0;
            // SAFETY: The pipe handle and the out parameter remain live.
            unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut client) }?;
            ensure!(client == resident_pid, "The upgrade pipe client was not the verified resident.");
            startup_recovery::verify_setup_enrollment(client)?;
            if let Some(request) = &upgrade {
                pipe.write_all(request.transaction.as_bytes()).await?;
            }
            let mut reply = pipe.read_u8().await?;
            if reply == READY {
                if let Some(request) = &upgrade {
                    ensure!(&verify_request()? == request, "Upgrade coordinator changed before confirmation");
                    startup_recovery::verify_setup_enrollment(client)?;
                }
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

pub(super) fn protection_check(
    state: &AppState,
    allowed: impl FnOnce() -> Result<()>,
) -> Result<()> {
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

fn authorize_exit(
    state: &AppState,
    upgrade: Option<VerifiedUpgrade<'_>>,
    record_exit: impl FnOnce(Option<VerifiedUpgrade<'_>>) -> Result<()>,
) -> Result<()> {
    if upgrade.is_some() {
        record_exit(upgrade)
    } else {
        protection_check(state, || record_exit(None))
    }
}

pub(super) fn receive_shutdown(
    setup_pid: usize,
    protected_upgrade: bool,
    state: &AppState,
    close_ui: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let setup_pid = u32::try_from(setup_pid)?;
    let caller = require_peer(setup_pid)?;
    let image = caller.image()?;
    ensure!(machine_install::is_setup_helper(&image)?);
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
                let mut id = [0; 32];
                let transaction = if protected_upgrade {
                    timeout(IO_TIMEOUT, pipe.read_exact(&mut id)).await??;
                    let transaction = std::str::from_utf8(&id)?;
                    verify_upgrade(
                        transaction,
                        (setup_pid, caller.creation_time()?),
                        std::process::id(),
                        &image,
                    )?;
                    Some(transaction)
                } else {
                    protection_check(state, || Ok(()))?;
                    None
                };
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
                let upgrade = transaction
                    .map(|transaction| {
                        verify_upgrade(
                            transaction,
                            (setup_pid, caller.creation_time()?),
                            std::process::id(),
                            &image,
                        )
                    })
                    .transpose()?;
                authorize_exit(state, upgrade, |id| match id {
                    Some(upgrade) => startup_recovery::record_upgrade_exit(
                        upgrade.transaction,
                        upgrade.coordinator,
                    ),
                    None => startup_recovery::record_setup_exit(),
                })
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
    use chrono::Datelike;
    use focuser_common::{
        allowance::SharedAllowanceConfig,
        types::{BlockList, IntentionalOverride, Lock, Protection, Schedule, TimeSlot, new_id},
    };
    use focuser_core::{BlockEngine, Database};

    const PRIOR: &str = "11111111111111111111111111111111";
    const NEXT: &str = "22222222222222222222222222222222";

    #[test]
    fn automatic_upgrade_requires_a_recoverable_shutdown() -> Result<()> {
        for source in [
            "72e4af81ed95905d27cf8d8e8f12882b24565bb3",
            "751e331c40fc78ff531e04cbf29fa79700ba184f",
        ] {
            let error = upgrade_shutdown_message(true, source, true).unwrap_err();
            assert!(error.to_string().contains("Quit from the tray"));
            assert_eq!(
                upgrade_shutdown_message(true, source, false)?,
                UPGRADE_SHUTDOWN
            );
        }
        let compatible = "a".repeat(40);
        assert_eq!(
            upgrade_shutdown_message(true, &compatible, true)?,
            UPGRADE_SHUTDOWN
        );
        assert!(upgrade_shutdown_message(false, &compatible, false).is_err());
        Ok(())
    }

    #[test]
    fn upgrade_ticket_requires_the_live_process_and_both_installations() {
        let ticket = format!("{NEXT}:123:456:789:{PRIOR}|321:654");
        assert!(validate_ticket(&ticket, NEXT, (123, 456), 789, PRIOR, NEXT).is_ok());
        for result in [
            validate_ticket("", NEXT, (123, 456), 789, PRIOR, NEXT),
            validate_ticket(&ticket, NEXT, (124, 456), 789, PRIOR, NEXT),
            validate_ticket(&ticket, NEXT, (123, 457), 789, PRIOR, NEXT),
            validate_ticket(&ticket, NEXT, (123, 456), 790, PRIOR, NEXT),
            validate_ticket(&ticket, NEXT, (123, 456), 789, PRIOR, PRIOR),
            validate_ticket(&ticket, NEXT, (123, 456), 789, NEXT, NEXT),
        ] {
            assert!(result.is_err());
        }
    }

    #[test]
    fn verified_upgrade_preserves_the_active_protection_and_settings() -> Result<()> {
        let db = Database::open_in_memory()?;
        let mut list = BlockList::new("Deep Work");
        let now = chrono::Utc::now();
        let password = Lock::password("test password")?;
        let Lock::Password { hash } = &password else {
            unreachable!()
        };
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why now?".into(),
            answer_hash: hash.clone(),
        });
        list.lock = Some(password);
        list.protection = Some(Protection {
            prevent_service_stop: true,
            prevent_uninstall: true,
            prevent_modification: true,
            started_at: now,
            expires_at: Some(now + chrono::Duration::minutes(30)),
        });
        list.schedule = Some(Schedule {
            id: new_id(),
            name: "Today".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                chrono::Local::now().weekday(),
                chrono::NaiveTime::MIN,
                chrono::NaiveTime::MIN,
            )],
        });
        list.shared_allowance = Some(SharedAllowanceConfig { minutes: 10 });
        db.create_block_list(&list)?;
        let state = std::sync::Arc::new(AppState::new_headless(BlockEngine::new(db)?));
        assert!(protection_check(&state, || Ok(())).is_err());
        assert!(
            authorize_exit(&state, None, |_| panic!("Ordinary shutdown was authorized")).is_err()
        );
        let ticket = format!("{NEXT}:123:456:789:{PRIOR}|321:654");
        let upgrade = VerifiedUpgrade {
            transaction: NEXT,
            coordinator: validate_ticket(&ticket, NEXT, (123, 456), 789, PRIOR, NEXT)?,
            coordinator_case_changed: true,
        };
        let mut exit = None;
        authorize_exit(&state, Some(upgrade), |upgrade| {
            exit = upgrade.map(|upgrade| upgrade.transaction.to_owned());
            Ok(())
        })?;
        assert_eq!(exit.as_deref(), Some(NEXT));
        let stored = state.engine.lock().unwrap().db().get_block_list(list.id)?;
        assert_eq!(serde_json::to_value(stored)?, serde_json::to_value(list)?);
        assert!(protection_check(&state, || Ok(())).is_err());
        Ok(())
    }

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
