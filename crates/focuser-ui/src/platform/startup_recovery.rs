//! Monitor the enrolled desktop and recover unexpected exits through the protected startup task.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND,
            HANDLE, RPC_E_CHANGED_MODE, SCHED_S_TASK_TERMINATED, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_STATISTICS, TokenStatistics},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Registry::*,
            RemoteDesktop::ProcessIdToSessionId,
            SystemInformation::GetTickCount64,
            TaskScheduler::*,
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
            },
        },
    },
    core::{BSTR, HSTRING, Interface, PCWSTR, VARIANT, w},
};

const STARTUP: &str = "Focuser";
const RECOVERY: &str = "Focuser Recovery";
const MAX_ATTEMPTS: u8 = 3;
const RETRY_INTERVAL_MS: u64 = 60_000;
pub(crate) const APPLICATION_EXIT_ERROR: i32 = 37;
const STATE_KEY: PCWSTR = w!("RecoverySession");
const CONFIG_KEY: PCWSTR = w!("SOFTWARE\\FocuserMachine\\Startup");

const HEALTH_MISSES: u8 = 2;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Enrollment {
    pid: u32,
    created: u64,
    session: u32,
    image: PathBuf,
    scheduled_run: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct UpgradeExit {
    transaction: String,
    coordinator: Enrollment,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct RecoveryState {
    logon: u64,
    enrolled: Option<Enrollment>,
    authorized_exit: bool,
    upgrade_exit: Option<UpgradeExit>,
    attempts: u8,
    missed_probes: u8,
    last_request_utc: Option<i64>,
    last_request_tick: Option<u64>,
    clock_anchor: Option<focuser_common::blocking_time::Anchor>,
    pending_clock_recovery: bool,
}

impl RecoveryState {
    fn has_upgrade_exit(&self, transaction: &str) -> bool {
        self.enrolled.is_some()
            && !self.authorized_exit
            && self
                .upgrade_exit
                .as_ref()
                .is_some_and(|exit| exit.transaction == transaction)
    }

    fn upgrade_in_progress(&self) -> bool {
        self.upgrade_exit
            .as_ref()
            .is_some_and(|exit| matches!(exit.coordinator.open_process(), Ok(Some(_))))
    }

    fn enroll(&mut self, enrollment: Enrollment) {
        self.enrolled = Some(enrollment);
        self.authorized_exit = false;
        self.upgrade_exit = None;
        self.missed_probes = 0;
        self.pending_clock_recovery = false;
    }

    fn recovery_clock(
        &self,
        enrollment: &Enrollment,
    ) -> Option<focuser_common::blocking_time::Anchor> {
        self.clock_anchor.filter(|_| {
            enrollment.scheduled_run.is_some()
                && !self.authorized_exit
                && self.pending_clock_recovery
                && self.enrolled.as_ref().is_some_and(|previous| {
                    previous.session == enrollment.session && previous.image == enrollment.image
                })
        })
    }

    fn authorize_exit(&mut self, pid: u32) -> bool {
        if !self
            .enrolled
            .as_ref()
            .is_some_and(|instance| instance.pid == pid)
        {
            return false;
        }
        self.clear();
        true
    }

    fn clear(&mut self) {
        self.enrolled = None;
        self.authorized_exit = true;
        self.upgrade_exit = None;
        self.missed_probes = 0;
        self.clock_anchor = None;
        self.pending_clock_recovery = false;
    }

    fn record_health(&mut self, responsive: bool) -> bool {
        let misses = if responsive {
            0
        } else {
            self.missed_probes.saturating_add(1).min(HEALTH_MISSES)
        };
        let changed = self.missed_probes != misses;
        self.missed_probes = misses;
        changed
    }

    /// Commit the attempt before RunEx, which can accept a request even if the
    /// caller subsequently loses the RPC reply.
    fn reserve_exit(&mut self, exited: &Enrollment, tick_ms: u64) -> bool {
        if self.authorized_exit
            || self.enrolled.as_ref() != Some(exited)
            || self.attempts >= MAX_ATTEMPTS
            || self
                .last_request_tick
                .is_some_and(|last| tick_ms.saturating_sub(last) < RETRY_INTERVAL_MS)
        {
            return false;
        }
        // Keep the departed identity until a replacement enrolls. A failed
        // or delayed RunEx must not consume the only evidence of the exit.
        self.missed_probes = 0;
        self.attempts += 1;
        self.last_request_tick = Some(tick_ms);
        self.pending_clock_recovery = true;
        true
    }
}

impl Enrollment {
    fn verified_current(expected_image: &Path, scheduled_run: Option<u64>) -> Result<Self> {
        let pid = std::process::id();
        let session = current_session()?;
        // SAFETY: The successfully opened process handle belongs to this guard.
        let process = super::instance::Process(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
        }?);
        let image = process.image()?;
        ensure!(
            image == expected_image,
            "Focuser enrollment requires the protected image"
        );
        Ok(Self {
            pid,
            created: process.creation_time()?,
            session,
            image,
            scheduled_run,
        })
    }

    fn open_process(&self) -> Result<Option<super::instance::Process>> {
        let Some(process) = self.open_live_process()? else {
            return Ok(None);
        };
        let image = process.image()?;
        ensure!(
            image == self.image,
            "PID {} image mismatch (expected {}, found {})",
            self.pid,
            self.image.display(),
            image.display()
        );
        Ok(Some(process))
    }

    fn open_live_process(&self) -> Result<Option<super::instance::Process>> {
        ensure!(self.pid != 0);
        // SAFETY: Request only identity inspection and a nonblocking wait.
        let process = match unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                self.pid,
            )
        } {
            Ok(handle) => super::instance::Process(handle),
            Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // An unrelated process may have reused this PID. A different
        // creation time proves the original instance is gone.
        if process.creation_time()? != self.created {
            return Ok(None);
        }
        // SAFETY: The handle pins the specific process, even after its exit.
        match unsafe { WaitForSingleObject(process.0, 0) } {
            WAIT_OBJECT_0 => Ok(None),
            WAIT_TIMEOUT => {
                let session = super::instance::session(self.pid)?;
                ensure!(
                    session == self.session,
                    "PID {} session mismatch (expected {}, found {session})",
                    self.pid,
                    self.session
                );
                Ok(Some(process))
            }
            _ => Err(windows::core::Error::from_win32().into()),
        }
    }
}

fn status_responds(pid: u32, server: SocketAddrV4) -> bool {
    fn probe(pid: u32, server: SocketAddrV4) -> Result<bool> {
        let timeout = Duration::from_millis(750);
        let mut stream = TcpStream::connect_timeout(&server.into(), timeout)?;
        let SocketAddr::V4(client) = stream.local_addr()? else {
            return Ok(false);
        };
        // The TCP handshake can finish before the receiving process accepts.
        // Wait briefly for Windows to expose the connected socket's owner.
        if socket_owner(server, client)? != Some(pid) {
            return Ok(false);
        }
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.write_all(b"GET /api/status HTTP/1.0\r\n\r\n")?;
        let mut status = [0; 13];
        stream.read_exact(&mut status)?;
        Ok(&status == b"HTTP/1.1 200 ")
    }
    probe(pid, server).unwrap_or(false)
}

fn socket_owner(server: SocketAddrV4, client: SocketAddrV4) -> std::io::Result<Option<u32>> {
    for _ in 0..10 {
        if let Some(owner) = super::instance::connection_owner(server, client)? {
            return Ok(Some(owner));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(None)
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: This handle is owned by the guard.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    fn open(parent: HKEY, path: PCWSTR, writable: bool) -> Result<Option<Self>> {
        let mut key = HKEY::default();
        let access = if writable {
            KEY_READ | KEY_WRITE
        } else {
            KEY_READ
        };
        // SAFETY: The registry API fills the output handle on success.
        let result = unsafe { RegOpenKeyExW(parent, path, 0, access | KEY_WOW64_64KEY, &mut key) };
        if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(None);
        }
        result.ok()?;
        Ok(Some(Self(key)))
    }

    fn session(&self) -> Result<Self> {
        let mut key = HKEY::default();
        // SAFETY: The parent is the installer-owned machine registry key.
        // A volatile key prevents a reused logon ID from inheriting stale state after reboot.
        unsafe {
            RegCreateKeyExW(
                self.0,
                STATE_KEY,
                0,
                None,
                REG_OPTION_VOLATILE,
                KEY_READ | KEY_WRITE,
                None,
                &mut key,
                None,
            )
        }
        .ok()?;
        Ok(Self(key))
    }

    fn string(&self, name: PCWSTR) -> Result<String> {
        let mut data = [0u16; 512];
        let mut size = std::mem::size_of_val(&data) as u32;
        // SAFETY: The byte count describes the writable UTF-16 buffer.
        unsafe {
            RegGetValueW(
                self.0,
                None,
                name,
                RRF_RT_REG_SZ,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut size),
            )
        }
        .ok()?;
        Ok(String::from_utf16(&data[..size as usize / 2 - 1])?)
    }

    fn state(&self, logon: u64) -> Result<RecoveryState> {
        let value = HSTRING::from(format!("{logon:016X}"));
        let mut data = [0u8; 8192];
        let mut size = data.len() as u32;
        // SAFETY: The output buffer and length are valid for the call.
        let result = unsafe {
            RegGetValueW(
                self.0,
                None,
                &value,
                RRF_RT_REG_BINARY,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if result != ERROR_FILE_NOT_FOUND {
            result.ok()?;
            let state: RecoveryState = serde_json::from_slice(&data[..size as usize])?;
            if state.logon == logon {
                return Ok(state);
            }
        }
        Ok(RecoveryState {
            logon,
            ..RecoveryState::default()
        })
    }

    fn save(&self, state: &RecoveryState) -> Result<()> {
        let value = HSTRING::from(format!("{:016X}", state.logon));
        let data = serde_json::to_vec(state)?;
        // SAFETY: The key is live, and the registry copies the given bytes.
        unsafe { RegSetValueExW(self.0, &value, 0, REG_BINARY, Some(&data)) }.ok()?;
        Ok(())
    }
}

fn logon_id() -> Result<u64> {
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: This guard owns the token handle.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    let mut token = HANDLE::default();
    let mut stats = TOKEN_STATISTICS::default();
    let mut size = 0;
    // SAFETY: TOKEN_STATISTICS is the fixed-size output for TokenStatistics.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let token = Token(token);
        GetTokenInformation(
            token.0,
            TokenStatistics,
            Some((&mut stats as *mut TOKEN_STATISTICS).cast()),
            std::mem::size_of_val(&stats) as u32,
            &mut size,
        )?;
    }
    Ok(((stats.AuthenticationId.HighPart as u32 as u64) << 32)
        | stats.AuthenticationId.LowPart as u64)
}

fn state_lock_file() -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(crate::machine_install::machine_ui_path()?.with_file_name("recovery.lock"))?)
}

fn try_lock_state(lock: &File) -> Result<bool> {
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

struct Scheduler {
    folder: ITaskFolder,
    _apartment: ComApartment,
}

struct ComApartment(bool);
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balanced on the thread that initialized COM.
            unsafe { CoUninitialize() };
        }
    }
}

impl Scheduler {
    fn connect() -> Result<Self> {
        // SAFETY: COM interfaces remain on this thread and drop before the apartment.
        unsafe {
            let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if init != RPC_E_CHANGED_MODE {
                init.ok()?;
            }
            let apartment = ComApartment(init.is_ok());
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let local = VARIANT::default();
            service.Connect(&local, &local, &local, &local)?;
            Ok(Self {
                folder: service.GetFolder(&BSTR::from("\\"))?,
                _apartment: apartment,
            })
        }
    }

    fn task(&self, name: &str) -> Result<Option<IRegisteredTask>> {
        // SAFETY: The scheduler is connected and confined to this COM apartment.
        match unsafe { self.folder.GetTask(&BSTR::from(name)) } {
            Ok(task) => Ok(Some(task)),
            Err(error)
                if [
                    ERROR_FILE_NOT_FOUND.to_hresult(),
                    ERROR_PATH_NOT_FOUND.to_hresult(),
                ]
                .contains(&error.code()) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn verified_task(
        &self,
        config: &Key,
        name: &str,
        acl: PCWSTR,
        argument: &str,
    ) -> Result<Option<IRegisteredTask>> {
        let Some(task) = self.task(name)? else {
            return Ok(None);
        };
        let image = crate::machine_install::machine_ui_path()?;
        // SAFETY: All COM calls stay in the current apartment. BSTR outputs
        // are initialized, and their storage remains live across each call.
        unsafe {
            if task.GetSecurityDescriptor(5)?.to_string() != config.string(acl)? {
                return Ok(None);
            }
            let definition = task.Definition()?;
            let principal = definition.Principal()?;
            let mut user = BSTR::new();
            let mut logon = TASK_LOGON_TYPE::default();
            let mut level = TASK_RUNLEVEL_TYPE::default();
            principal.UserId(&mut user)?;
            principal.LogonType(&mut logon)?;
            principal.RunLevel(&mut level)?;
            let mut instances = TASK_INSTANCES_POLICY::default();
            definition.Settings()?.MultipleInstances(&mut instances)?;
            if user.to_string() != config.string(w!("RecoveryPrincipal"))?
                || logon != TASK_LOGON_INTERACTIVE_TOKEN
                || level != TASK_RUNLEVEL_HIGHEST
                || instances != TASK_INSTANCES_IGNORE_NEW
            {
                return Ok(None);
            }
            let actions = definition.Actions()?;
            let mut count = 0;
            actions.Count(&mut count)?;
            if count != 1 {
                return Ok(None);
            }
            let action: IExecAction = actions.get_Item(1)?.cast()?;
            let (mut path, mut args, mut directory) = (BSTR::new(), BSTR::new(), BSTR::new());
            action.Path(&mut path)?;
            action.Arguments(&mut args)?;
            action.WorkingDirectory(&mut directory)?;
            if Path::new(&path.to_string()) != image
                || args.to_string() != argument
                || Some(Path::new(&directory.to_string())) != image.parent()
            {
                return Ok(None);
            }
        }
        Ok(Some(task))
    }
}

pub(crate) fn native_startup_task_status() -> Result<Option<bool>> {
    let scheduler = Scheduler::connect()?;
    let Some(task) = scheduler.task(STARTUP)? else {
        return Ok(None);
    };
    // SAFETY: The task belongs to the connected COM apartment.
    Ok(Some(unsafe { task.Enabled()? }.as_bool()))
}

/// Consult only the machine-owned task definitions. An administrator can
/// disable either task to pause recovery, including at install time.
fn enabled_startup_task(scheduler: &Scheduler) -> Result<Option<IRegisteredTask>> {
    let Some(config) = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)? else {
        return Ok(None);
    };
    let Some(startup) =
        scheduler.verified_task(&config, STARTUP, w!("RecoveryStartupAcl"), "--autostart")?
    else {
        return Ok(None);
    };
    let Some(recovery) = scheduler.verified_task(
        &config,
        RECOVERY,
        w!("RecoveryCheckAcl"),
        "--recovery-check",
    )?
    else {
        return Ok(None);
    };
    // SAFETY: Both tasks belong to the connected COM apartment.
    if !unsafe { startup.Enabled()? }.as_bool() || !unsafe { recovery.Enabled()? }.as_bool() {
        return Ok(None);
    }
    Ok(Some(startup))
}

fn setup_recovery_state() -> Result<RecoveryState> {
    let config = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)?
        .context("Missing recovery configuration")?;
    let key = Key::open(config.0, STATE_KEY, false)?.context("Missing recovery session")?;
    key.state(logon_id()?)
}

fn setup_enrollment() -> Result<Enrollment> {
    let state = setup_recovery_state()?;
    ensure!(
        !state.authorized_exit && state.upgrade_exit.is_none(),
        "Focuser already authorized shutdown"
    );
    let enrollment = state
        .enrolled
        .context("Missing active resident enrollment")?;
    ensure!(
        enrollment.session == current_session()?,
        "Focuser is running in another session"
    );
    let process = enrollment
        .open_process()
        .context("Resident identity verification failed")?
        .context("The enrolled resident exited or its PID was reused")?;
    ensure!(
        process.image()? == crate::machine_install::machine_ui_path()?,
        "Resident image is not the protected installation"
    );
    ensure!(
        crate::windows_process_is_elevated(process.0)?,
        "Resident is not elevated"
    );
    Ok(enrollment)
}

pub(crate) fn verify_setup_enrollment(pid: u32) -> Result<()> {
    ensure!(
        setup_enrollment()?.pid == pid,
        "Unexpected Focuser resident PID"
    );
    Ok(())
}

pub(crate) fn verify_setup_exit() -> Result<()> {
    let state = setup_recovery_state()?;
    ensure!(
        state.authorized_exit && state.enrolled.is_none(),
        "Use the resident's lock-aware tray Quit"
    );
    Ok(())
}

pub(crate) fn verify_upgrade_exit(transaction: &str) -> Result<()> {
    let state = setup_recovery_state()?;
    ensure!(
        state.has_upgrade_exit(transaction),
        "Focuser did not authorize this upgrade shutdown."
    );
    Ok(())
}

pub(crate) fn upgrade_ticket() -> Result<String> {
    Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)?
        .context("Missing recovery configuration")?
        .string(w!("UpgradeAuthorization"))
        .context("No active in-place upgrade authorization")
}

pub(crate) fn verify_setup_resident(expected_pid: Option<u32>) -> Result<()> {
    let enrollment = setup_enrollment()?;
    let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, crate::api::API_PORT);
    ensure!(
        expected_pid.is_none_or(|pid| pid == enrollment.pid)
            && status_responds(enrollment.pid, endpoint),
        "The enrolled Focuser resident is not ready"
    );
    Ok(())
}

pub(super) const CONSENT_ARG: &str = "--recovery-consent";

pub(super) fn direct_launch_needs_consent() -> Result<bool> {
    if std::env::current_exe()? != crate::machine_install::machine_ui_path()? {
        return Ok(false);
    }
    let scheduler = Scheduler::connect()?;
    Ok(enabled_startup_task(&scheduler)?.is_some())
}

pub(super) fn request_direct_launch_consent() -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Foundation::ERROR_CANCELLED,
        UI::{
            Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };

    // ShellExecuteEx can use COM shell extensions. Balance initialization on
    // this thread and use an absolute, machine-owned path with one fixed option.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if init != RPC_E_CHANGED_MODE {
        init.ok()?;
    }
    let _apartment = ComApartment(init.is_ok());
    crate::machine_install::require_machine_binary(false)?;
    let installed = crate::machine_install::machine_ui_path()?;
    let wide = |value: &std::ffi::OsStr| value.encode_wide().chain([0]).collect::<Vec<_>>();
    let image = wide(installed.as_os_str());
    let directory = wide(
        installed
            .parent()
            .context("missing Focuser installation directory")?
            .as_os_str(),
    );
    let argument = wide(CONSENT_ARG.as_ref());
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(image.as_ptr()),
        lpParameters: PCWSTR(argument.as_ptr()),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: All strings and the request live through the synchronous call.
    match unsafe { ShellExecuteExW(&mut request) } {
        Ok(()) => Ok(()),
        Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        Err(error) => Err(error).context("Could not request administrator consent for Focuser"),
    }
}

fn mark_start(scheduled: bool) -> Result<()> {
    let Some(config) = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, true)? else {
        return Ok(());
    };
    let scheduler = Scheduler::connect()?;
    let Some(task) =
        scheduler.verified_task(&config, STARTUP, w!("RecoveryStartupAcl"), "--autostart")?
    else {
        return Ok(());
    };
    // Registration alone never arms recovery. The first actual protected
    // desktop start (manual or scheduled) records its own identity.
    config.string(w!("RecoveryCheckAcl"))?;
    // SAFETY: These task properties are read in the connected apartment.
    let scheduled_run = if scheduled && unsafe { task.State()? == TASK_STATE_RUNNING } {
        let time = unsafe { task.LastRunTime()? };
        (time.is_finite() && time > 0.0).then(|| time.to_bits())
    } else {
        None
    };
    let enrollment =
        Enrollment::verified_current(&crate::machine_install::machine_ui_path()?, scheduled_run)?;
    ensure!(
        enrollment.session != 0,
        "Focuser enrollment requires an interactive session"
    );
    let lock = state_lock_file()?;
    lock.lock()?;
    let key = config.session()?;
    let mut state = key.state(logon_id()?)?;
    // This volatile, machine-owned state lasts for the current Windows boot.
    // A recovered resident keeps the elapsed UTC timeline of the departed one.
    if let Some(anchor) = state.recovery_clock(&enrollment) {
        focuser_common::blocking_time::adopt_native_anchor(anchor);
    }
    focuser_common::blocking_time::anchor_native_resident();
    state.clock_anchor = focuser_common::blocking_time::native_anchor();
    state.enroll(enrollment);
    key.save(&state)
}

pub(super) fn note_start(scheduled: bool) {
    if let Err(error) = mark_start(scheduled) {
        tracing::warn!(%error, "Could not record Focuser startup for recovery");
    }
}

fn mark_exit(maintenance: bool) -> Result<()> {
    if !crate::elevation_status()? {
        ensure!(
            !maintenance,
            "Upgrade shutdown requires the elevated resident."
        );
        return Ok(());
    }
    let Some(config) = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)? else {
        ensure!(
            !maintenance,
            "Focuser recovery configuration is missing. Retry after verifying the protected installation."
        );
        return Ok(());
    };
    let Some(key) = Key::open(config.0, STATE_KEY, true)? else {
        ensure!(
            !maintenance,
            "Focuser recovery session is missing. Retry after restarting Focuser."
        );
        return Ok(());
    };
    let lock = state_lock_file()?;
    if maintenance {
        ensure!(
            try_lock_state(&lock)?,
            "The Focuser recovery check is busy. Retry setup in a few seconds."
        );
    } else {
        lock.lock()?;
    }
    let mut state = key.state(logon_id()?)?;
    if state.authorize_exit(std::process::id()) {
        key.save(&state)?;
    } else if !maintenance && let Some(previous) = state.enrolled.as_ref() {
        // An elevated replacement can still authorize Quit if its enrollment
        // write failed. It must prove the older identity is gone first.
        ensure!(
            previous.session == current_session()?
                && previous.image == crate::machine_install::machine_ui_path()?
                && previous.open_process()?.is_none(),
            "The previous Focuser recovery identity could not be retired."
        );
        state.clear();
        key.save(&state)?;
    } else {
        ensure!(
            !maintenance,
            "Focuser is not enrolled for protected recovery. Retry after restarting Focuser."
        );
    }
    Ok(())
}

pub(super) fn note_exit() -> Result<()> {
    mark_exit(false)
}

pub(super) fn record_setup_exit() -> Result<()> {
    mark_exit(true)
}

fn verify_coordinator_image(expected: &Path, image: &Path) -> Result<()> {
    // GetSystemDirectoryW can spell System32 differently from the process
    // image. Require the same full path and the same OS-resolved target even
    // on a volume with case-sensitive directories.
    ensure!(
        expected == image
            || (expected.as_os_str().eq_ignore_ascii_case(image.as_os_str())
                && expected.canonicalize()? == image.canonicalize()?),
        "PowerShell coordinator image mismatch (expected {}, found {})",
        expected.display(),
        image.display()
    );
    Ok(())
}

fn upgrade_coordinator((pid, created): (u32, u64)) -> Result<(Enrollment, bool)> {
    let mut coordinator = Enrollment {
        pid,
        created,
        session: current_session()?,
        image: focuser_common::windows_paths::system_directory()?
            .join(r"WindowsPowerShell\v1.0\powershell.exe"),
        scheduled_run: None,
    };
    let process = coordinator
        .open_live_process()
        .context("PowerShell coordinator identity verification failed")?
        .context("The upgrade coordinator exited or its PID was reused")?;
    let image = process
        .image()
        .context("Could not query PowerShell coordinator image")?;
    verify_coordinator_image(&coordinator.image, &image).with_context(|| {
        format!("PowerShell coordinator image verification failed for PID {pid}")
    })?;
    let case_changed = coordinator.image != image;
    // Pin the exact observed spelling for subsequent watchdog checks.
    coordinator.image = image;
    Ok((coordinator, case_changed))
}

pub(super) fn verify_upgrade_coordinator(coordinator: (u32, u64)) -> Result<bool> {
    upgrade_coordinator(coordinator).map(|(_, case_changed)| case_changed)
}

pub(super) fn record_upgrade_exit(transaction: &str, coordinator: (u32, u64)) -> Result<()> {
    let enrollment = setup_enrollment()?;
    ensure!(enrollment.pid == std::process::id(), "Unexpected resident");
    let config = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)?
        .context("Missing recovery configuration")?;
    let key = Key::open(config.0, STATE_KEY, true)?.context("Missing recovery session")?;
    let lock = state_lock_file()?;
    ensure!(
        try_lock_state(&lock)?,
        "The Focuser recovery check is busy. Retry setup."
    );
    let mut state = key.state(logon_id()?)?;
    ensure!(state.enrolled.as_ref() == Some(&enrollment) && state.upgrade_exit.is_none());
    // Keep the enrollment so the watchdog can recover a departed resident
    // if setup disappears before it suspends the tasks.
    state.upgrade_exit = Some(UpgradeExit {
        transaction: transaction.to_owned(),
        coordinator: upgrade_coordinator(coordinator)?.0,
    });
    key.save(&state)
}

fn current_session() -> Result<u32> {
    let mut session = 0;
    // SAFETY: The output points to storage for the Windows session ID.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }?;
    Ok(session)
}

fn request_start(task: &IRegisteredTask, session: u32) -> Result<()> {
    ensure!(
        session != 0,
        "Focuser recovery requires an interactive session"
    );
    // SAFETY: The task belongs to the connected apartment. RunEx constrains
    // the verified action to the interactive Windows session.
    unsafe {
        task.RunEx(
            &VARIANT::default(),
            TASK_RUN_USE_SESSION_ID.0,
            i32::try_from(session)?,
            None::<&BSTR>,
        )?;
    }
    Ok(())
}

pub(crate) fn run_one_shot(elevated: bool) -> Result<()> {
    // Task Scheduler bypasses ExecutionTimeLimit for on-demand runs. Bound
    // the process even if a COM call stalls and the task was started manually.
    check_with_deadline(Duration::from_secs(10), move || check(elevated))
}

fn check_with_deadline(
    timeout: Duration,
    check: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    let (result, done) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("recovery-check".into())
        .spawn(move || {
            let _ = result.send(check());
        })?;
    done.recv_timeout(timeout)
        .context("waiting for the one-shot recovery check")?
}

fn check(elevated: bool) -> Result<()> {
    ensure!(
        elevated,
        "Focuser recovery requires administrator privileges"
    );
    crate::machine_install::require_machine_binary(false)?;
    let Some(config) = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)? else {
        return Ok(());
    };
    let Some(key) = Key::open(config.0, STATE_KEY, true)? else {
        return Ok(());
    };
    let logon = logon_id()?;
    let state = key.state(logon)?;
    let Some(instance) = state.enrolled.as_ref() else {
        return Ok(());
    };
    if state.authorized_exit
        || instance.session != current_session()?
        || instance.image != crate::machine_install::machine_ui_path()?
    {
        return Ok(());
    }
    if state.upgrade_in_progress() {
        return Ok(());
    }

    let server = SocketAddrV4::new(Ipv4Addr::LOCALHOST, crate::api::API_PORT);
    if let Some(_process) = instance.open_process()? {
        let responsive = status_responds(instance.pid, server);
        let lock = state_lock_file()?;
        if !try_lock_state(&lock)? {
            return Ok(());
        }
        let mut latest = key.state(logon)?;
        if latest.enrolled.as_ref() == Some(instance) && latest.record_health(responsive) {
            key.save(&latest)?;
        }
        return Ok(());
    }
    if state.attempts >= MAX_ATTEMPTS {
        return Ok(());
    }

    let scheduler = Scheduler::connect()?;
    let Some(startup) =
        scheduler.verified_task(&config, STARTUP, w!("RecoveryStartupAcl"), "--autostart")?
    else {
        return Ok(());
    };
    let Some(recovery) = scheduler.verified_task(
        &config,
        RECOVERY,
        w!("RecoveryCheckAcl"),
        "--recovery-check",
    )?
    else {
        return Ok(());
    };
    // SAFETY: Task properties are read on the connected COM thread. A
    // documented scheduler Stop for this specific run is intentional.
    let stopped_by_scheduler = unsafe {
        state.upgrade_exit.is_none()
            && instance.scheduled_run == Some(startup.LastRunTime()?.to_bits())
            && startup.LastTaskResult()? == SCHED_S_TASK_TERMINATED.0
    };
    let lock = state_lock_file()?;
    if !try_lock_state(&lock)? {
        return Ok(());
    }
    let mut latest = key.state(logon)?;
    if latest.enrolled.as_ref() != Some(instance) || latest.upgrade_in_progress() {
        return Ok(());
    }
    if stopped_by_scheduler {
        latest.clear();
        return key.save(&latest);
    }
    // A replacement may be opening independently. Never start alongside a
    // listener, even if it fails the health check or belongs to another PID.
    if let Ok(stream) = TcpStream::connect_timeout(&server.into(), Duration::from_millis(150)) {
        // An ordinary unelevated desktop cannot enroll itself. If it took
        // over from the recorded process, don't keep a stale restart pending
        // for after that replacement later quits.
        if verified_replacement(&stream, server, instance).unwrap_or(false) {
            latest.enrolled = None;
            latest.upgrade_exit = None;
            latest.missed_probes = 0;
            key.save(&latest)?;
        }
        return Ok(());
    }
    // Check again under the recovery lock, near the request. A queued or
    // disabled task cannot consume another attempt.
    if !unsafe { recovery.Enabled()? }.as_bool()
        || !unsafe { startup.Enabled()? }.as_bool()
        || unsafe { startup.State()? } != TASK_STATE_READY
        || unsafe { startup.GetInstances(0)?.Count()? } != 0
    {
        return Ok(());
    }
    // SAFETY: This parameterless query uses a boot-relative Windows counter.
    if !latest.reserve_exit(instance, unsafe { GetTickCount64() }) {
        return Ok(());
    }
    latest.last_request_utc = Some(chrono::Utc::now().timestamp());
    key.save(&latest)?;
    drop(lock);
    request_start(&startup, instance.session).context("could not request Focuser startup")
}

fn verified_replacement(
    stream: &TcpStream,
    server: SocketAddrV4,
    original: &Enrollment,
) -> Result<bool> {
    let SocketAddr::V4(client) = stream.local_addr()? else {
        return Ok(false);
    };
    let Some(pid) = socket_owner(server, client)? else {
        return Ok(false);
    };
    // SAFETY: The guard owns the query-only handle returned on success.
    let replacement = super::instance::Process(unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
    }?);
    Ok(replacement.creation_time()? > original.created
        && replacement.image()? == original.image
        && super::instance::session(pid)? == original.session
        && focuser_common::windows_shell::is_current_process_user(replacement.0)?
        && super::instance::connection_owner(server, client)? == Some(pid))
}

#[cfg(feature = "native-slint")]
pub(super) fn summary() -> String {
    use windows::Win32::{
        Foundation::{SCHED_S_TASK_HAS_NOT_RUN, SYSTEMTIME},
        System::Variant::VariantTimeToSystemTime,
    };

    fn read() -> Result<String> {
        let scheduler = Scheduler::connect()?;
        if scheduler.task(RECOVERY)?.is_none() {
            return Ok("Recovery task is not installed.".into());
        }
        let config = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)?
            .context("recovery configuration is missing")?;
        let recovery = scheduler
            .verified_task(
                &config,
                RECOVERY,
                w!("RecoveryCheckAcl"),
                "--recovery-check",
            )?
            .context("recovery task verification failed")?;
        let startup = scheduler
            .verified_task(&config, STARTUP, w!("RecoveryStartupAcl"), "--autostart")?
            .context("startup task verification failed")?;
        // SAFETY: Task properties are read in the connected apartment.
        if !unsafe { startup.Enabled()? }.as_bool() || !unsafe { recovery.Enabled()? }.as_bool() {
            return Ok("Paused · Startup or recovery is disabled.".into());
        }
        if !crate::elevation_status()? {
            return Ok("Open Focuser as administrator to enroll this desktop in recovery.".into());
        }
        let mut text = "Waiting for an elevated desktop launch".to_owned();
        let mut last_request = None;
        if let Some(key) = Key::open(config.0, STATE_KEY, false)? {
            let state = key.state(logon_id()?)?;
            if state.authorized_exit {
                text = "Paused after authorized stop".into();
            } else if state.missed_probes >= HEALTH_MISSES {
                text = "Focuser did not respond to consecutive checks".into();
            } else if state.attempts >= MAX_ATTEMPTS {
                text = "Retry limit reached for this sign-in".into();
            } else if state.enrolled.is_some() || state.attempts > 0 {
                text = "Checks every minute".into();
            }
            text.push_str(&format!(" · {}/{MAX_ATTEMPTS} attempts", state.attempts));
            if let Some(time) = state
                .last_request_utc
                .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
            {
                let local = time.with_timezone(&chrono::Local);
                last_request = Some(format!("Last request {}", local.format("%m-%d %H:%M")));
            }
        }
        let mut last_check = None;
        // SAFETY: The scheduler returns a COM DATE and the conversion writes
        // one SYSTEMTIME to the provided output.
        unsafe {
            if recovery.LastTaskResult()? != SCHED_S_TASK_HAS_NOT_RUN.0 {
                let mut date = SYSTEMTIME::default();
                let time = recovery.LastRunTime()?;
                if time > 0.0 && VariantTimeToSystemTime(time, &mut date) != 0 {
                    last_check = Some(format!(
                        "Last check {:02}-{:02} {:02}:{:02}",
                        date.wMonth, date.wDay, date.wHour, date.wMinute
                    ));
                }
            }
        }
        for (index, detail) in last_check.into_iter().chain(last_request).enumerate() {
            text.push_str(if index == 0 { "\n" } else { " · " });
            text.push_str(&detail);
        }
        Ok(text)
    }
    read().unwrap_or_else(|error| {
        tracing::warn!(%error, "Could not read recovery status");
        "Recovery status is unavailable.".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_check_returns_on_completion_or_a_stall() {
        check_with_deadline(Duration::from_secs(5), || Ok(())).unwrap();

        // Keep the worker waiting until the deadline returns to the caller.
        let (release, blocked) = std::sync::mpsc::channel();
        let error = check_with_deadline(Duration::from_millis(25), move || {
            let _ = blocked.recv();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::sync::mpsc::RecvTimeoutError>(),
            Some(&std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        let _ = release.send(());
    }

    #[test]
    #[ignore = "requires the disposable Task Scheduler probes from machine-startup.test.ps1"]
    fn scheduled_probe_recovery() -> Result<()> {
        let prefix = std::env::var("FOCUSER_CI_RECOVERY_TASK_PREFIX")?;
        let id = prefix
            .strip_prefix("Focuser-RecoveryTest-")
            .context("expected the isolated fixture prefix")?;
        ensure!(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let session = std::env::var("FOCUSER_CI_RECOVERY_SESSION_ID")?.parse()?;
        let directory = std::env::temp_dir().join(&prefix);
        let scheduler = Scheduler::connect()?;
        for mode in ["nonzero", "abort", "end-task", "clean", "absent", "install"] {
            let task = scheduler
                .task(&format!("{prefix}-{mode}"))?
                .context("missing recovery fixture")?;
            let marker = directory.join(format!("{mode}.log"));
            if matches!(mode, "absent" | "install") {
                assert!(!marker.exists());
                if mode == "install" {
                    // The installer requests the same verified task action
                    // before any logon trigger or recovery enrollment exists.
                    request_start(&task, session)?;
                }
                continue;
            }
            let text = std::fs::read_to_string(marker)?;
            let mut fields = text.split_whitespace();
            let enrollment = Enrollment {
                pid: fields.next().context("fixture PID")?.parse()?,
                session: fields.next().context("fixture session")?.parse()?,
                created: fields.next().context("fixture creation time")?.parse()?,
                image: directory.join("startup-recovery-probe.exe"),
                scheduled_run: None,
            };
            ensure!(enrollment.session == session);
            let mut state = RecoveryState::default();
            state.enroll(enrollment.clone());
            if mode == "clean" {
                assert!(state.authorize_exit(enrollment.pid));
            }
            // There is no exit-code filter, even for Task Manager-style termination.
            assert!(enrollment.open_process()?.is_none());
            if mode == "end-task" {
                assert_ne!(unsafe { task.LastTaskResult()? }, SCHED_S_TASK_TERMINATED.0);
            }
            assert_eq!(state.reserve_exit(&enrollment, 0), mode != "clean");
            if mode != "clean" {
                request_start(&task, session)?;
                assert!(!state.reserve_exit(&enrollment, 0));
            }
        }
        Ok(())
    }

    #[cfg(feature = "native-slint")]
    #[test]
    fn ending_the_window_and_ending_the_resident_have_distinct_recovery_outcomes() -> Result<()> {
        use std::{io::BufRead, net::TcpListener, process::Command};

        for end_resident in [false, true] {
            let rendezvous = TcpListener::bind("127.0.0.1:0")?;
            rendezvous.set_nonblocking(true)?;
            let mut resident = Command::new(std::env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    "platform::startup_recovery::tests::resident_with_window_fixture",
                    "--skip",
                    &rendezvous.local_addr()?.to_string(),
                ])
                .spawn()?;
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut connection = loop {
                match rendezvous.accept() {
                    Ok((connection, _)) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        ensure!(
                            std::time::Instant::now() < deadline,
                            "resident fixture did not start"
                        );
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => return Err(error.into()),
                }
            };
            // Winsock inherits the listener's nonblocking mode on accept.
            connection.set_nonblocking(false)?;
            connection.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut line = String::new();
            std::io::BufReader::new(&mut connection)
                .read_line(&mut line)
                .context("read resident fixture readiness")?;
            let (enrolled, ui_pid, api): (Enrollment, u32, SocketAddrV4) =
                serde_json::from_str(&line)?;
            assert_eq!(enrolled.pid, resident.id());
            assert_ne!(ui_pid, resident.id());
            assert!(enrolled.open_process()?.is_some());
            assert!(TcpStream::connect_timeout(&api.into(), Duration::from_secs(1)).is_ok());

            // Keep the fixture's exact child handle across the exit. No process
            // is discovered or terminated by executable name.
            let ui = super::super::instance::Process(unsafe {
                OpenProcess(PROCESS_SYNCHRONIZE, false, ui_pid)?
            });
            assert_eq!(unsafe { WaitForSingleObject(ui.0, 0) }, WAIT_TIMEOUT);
            if end_resident {
                resident.kill()?;
                resident.wait()?;
            } else {
                connection.write_all(b"c")?;
            }
            assert_eq!(unsafe { WaitForSingleObject(ui.0, 5000) }, WAIT_OBJECT_0);

            let mut state = RecoveryState::default();
            state.enroll(enrolled.clone());
            if end_resident {
                assert!(enrolled.open_process()?.is_none());
                assert!(TcpStream::connect_timeout(&api.into(), Duration::from_secs(1)).is_err());
                assert!(state.reserve_exit(&enrolled, 0));
            } else {
                assert!(enrolled.open_process()?.is_some());
                assert!(TcpStream::connect_timeout(&api.into(), Duration::from_secs(1)).is_ok());
                drop(connection);
                assert!(resident.wait()?.success());
            }
        }
        Ok(())
    }

    #[cfg(feature = "native-slint")]
    #[test]
    #[ignore = "launched by the isolated resident and window lifetime test"]
    fn resident_with_window_fixture() -> Result<()> {
        use std::{net::TcpListener, os::windows::io::AsRawHandle, process::Command};

        let image = std::env::current_exe()?;
        let callback: SocketAddrV4 = std::env::args()
            .last()
            .context("fixture address")?
            .parse()?;
        let mut connection = TcpStream::connect_timeout(&callback.into(), Duration::from_secs(5))?;
        connection.set_read_timeout(Some(Duration::from_secs(20)))?;
        let api = TcpListener::bind("127.0.0.1:0")?;
        let job = super::super::slint_launch::WindowJob::new()?;
        let mut window = Command::new(&image)
            .args([
                "--ignored",
                "--exact",
                "platform::startup_recovery::tests::window_lifetime_fixture",
            ])
            .spawn()?;
        job.assign(HANDLE(window.as_raw_handle()))?;
        let owner = Enrollment::verified_current(&image, None)?;
        serde_json::to_writer(&mut connection, &(owner, window.id(), api.local_addr()?))?;
        connection.write_all(b"\n")?;

        // In the child-only case, the resident closes just its own fixture.
        let mut close = [0];
        if connection.read(&mut close)? != 0 {
            assert_eq!(close, *b"c");
            window.kill()?;
            window.wait()?;
            let _ = connection.read(&mut close);
        }
        Ok(())
    }

    #[cfg(feature = "native-slint")]
    #[test]
    #[ignore = "represents the on-demand UI process in the recovery test"]
    fn window_lifetime_fixture() {
        std::thread::sleep(Duration::from_secs(25));
    }

    #[test]
    fn upgrade_pins_the_live_system_powershell_until_it_exits() -> Result<()> {
        use std::process::{Command, Stdio};

        let system = focuser_common::windows_paths::system_directory()?;
        let windows = system.parent().unwrap();
        let shell = r"WindowsPowerShell\v1.0\powershell.exe";
        let expected = windows.join("system32").join(shell);
        let observed = windows.join("System32").join(shell);
        assert_ne!(expected, observed); // The former enrollment comparison rejected this.
        verify_coordinator_image(&expected, &observed)?;
        for wrong in [windows.join("SysWOW64").join(shell), system.join("cmd.exe")] {
            assert!(verify_coordinator_image(&expected, &wrong).is_err());
        }

        let mut child = Command::new(system.join(shell))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$null = [Console]::ReadLine()",
            ])
            .stdin(Stdio::piped())
            .spawn()?;
        let pid = child.id();
        // SAFETY: Process owns the query handle for our child.
        let process = super::super::instance::Process(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?
        });
        let created = process.creation_time()?;
        let (coordinator, changed) = upgrade_coordinator((pid, created))?;
        assert_eq!(coordinator.image, process.image()?);
        assert_eq!(changed, coordinator.image != system.join(shell));
        assert!(upgrade_coordinator((pid, created + 1)).is_err());
        let mut state = RecoveryState::default();
        let resident = Enrollment::verified_current(&std::env::current_exe()?, None)?;
        let transaction = "1".repeat(32);
        state.enroll(resident.clone());
        state.upgrade_exit = Some(UpgradeExit {
            transaction: transaction.clone(),
            coordinator,
        });
        assert!(state.has_upgrade_exit(&transaction));
        assert!(!state.has_upgrade_exit(&"2".repeat(32)));
        assert!(state.upgrade_in_progress());
        drop(child.stdin.take());
        assert!(child.wait()?.success());
        assert!(!state.upgrade_in_progress());
        assert!(!state.authorized_exit);
        assert!(state.reserve_exit(&resident, 0));
        Ok(())
    }

    #[test]
    fn enrollment_verifies_identity_without_a_scheduled_start() -> Result<()> {
        let image = std::env::current_exe()?;
        let enrollment = Enrollment::verified_current(&image, None)?;
        assert_eq!(enrollment.pid, std::process::id());
        assert!(enrollment.open_process()?.is_some());
        assert!(Enrollment::verified_current(&image.with_file_name("other.exe"), None).is_err());
        let mut wrong = enrollment.clone();
        wrong.session = wrong.session.wrapping_add(1);
        let error = wrong.open_process().err().unwrap();
        assert!(error.to_string().contains("session mismatch"));
        wrong = enrollment.clone();
        wrong.image = image.with_file_name("other.exe");
        let error = wrong.open_process().err().unwrap();
        assert!(error.to_string().contains("image mismatch"));
        let reused = Enrollment {
            created: enrollment.created.wrapping_add(1),
            ..enrollment
        };
        assert!(reused.open_process()?.is_none());
        Ok(())
    }

    #[test]
    fn authorized_exit_and_retry_limit_prevent_a_restart() -> Result<()> {
        let mut enrollment = Enrollment::verified_current(&std::env::current_exe()?, None)?;
        let mut state = RecoveryState::default();
        assert!(!state.reserve_exit(&enrollment, 0));
        state.enroll(enrollment.clone());
        assert!(state.authorize_exit(enrollment.pid));
        assert!(state.authorized_exit);
        assert!(!state.has_upgrade_exit(&"1".repeat(32)));
        assert!(!state.reserve_exit(&enrollment, 0));
        for attempt in 0..MAX_ATTEMPTS {
            let tick = u64::from(attempt) * RETRY_INTERVAL_MS;
            enrollment.created += 1;
            state.enroll(enrollment.clone());
            let stale = Enrollment {
                created: enrollment.created - 1,
                ..enrollment.clone()
            };
            assert!(!state.reserve_exit(&stale, 0));
            assert!(state.reserve_exit(&enrollment, tick));
            assert!(!state.reserve_exit(&enrollment, tick));
        }
        state.enroll(enrollment.clone());
        assert!(!state.reserve_exit(&enrollment, RETRY_INTERVAL_MS * u64::from(MAX_ATTEMPTS)));
        Ok(())
    }

    #[test]
    fn elapsed_clock_is_restored_only_for_scheduled_recovery_of_the_same_session() -> Result<()> {
        let instance = Enrollment {
            pid: 10,
            created: 1,
            session: 2,
            image: "focuser-ui.exe".into(),
            scheduled_run: None,
        };
        let mut state = RecoveryState::default();
        state.enroll(instance.clone());
        state.clock_anchor = Some(serde_json::from_str(
            r#"{"utc":"2026-09-21T12:00:00Z","ticks_ms":50}"#,
        )?);
        let replacement = Enrollment {
            pid: 11,
            created: 2,
            scheduled_run: Some(100),
            ..instance.clone()
        };
        assert!(state.recovery_clock(&replacement).is_none());
        assert!(state.reserve_exit(&instance, 90));
        let mut persisted: RecoveryState = serde_json::from_slice(&serde_json::to_vec(&state)?)?;
        assert!(persisted.recovery_clock(&replacement).is_some());
        let wrong_session = Enrollment {
            session: 3,
            ..replacement.clone()
        };
        assert!(persisted.recovery_clock(&wrong_session).is_none());
        let manual = Enrollment {
            scheduled_run: None,
            ..replacement.clone()
        };
        assert!(persisted.recovery_clock(&manual).is_none());
        persisted.enroll(replacement.clone());
        assert!(persisted.recovery_clock(&replacement).is_none());
        assert!(state.authorize_exit(instance.pid));
        assert!(state.recovery_clock(&replacement).is_none());
        Ok(())
    }

    #[test]
    fn failed_or_delayed_task_requests_can_retry_without_losing_enrollment() -> Result<()> {
        let instance = Enrollment::verified_current(&std::env::current_exe()?, None)?;
        let mut state = RecoveryState::default();
        state.enroll(instance.clone());
        assert!(state.reserve_exit(&instance, 100));
        // The state is committed before calling Task Scheduler. Assume RunEx
        // failed or never launched a resident, then load the saved state again.
        let mut saved: RecoveryState = serde_json::from_slice(&serde_json::to_vec(&state)?)?;
        assert_eq!(saved.enrolled.as_ref(), Some(&instance));
        assert!(!saved.reserve_exit(&instance, RETRY_INTERVAL_MS + 99));
        assert!(saved.reserve_exit(&instance, RETRY_INTERVAL_MS + 100));
        assert!(saved.reserve_exit(&instance, 2 * RETRY_INTERVAL_MS + 100));
        assert!(!saved.reserve_exit(&instance, 3 * RETRY_INTERVAL_MS + 100));
        assert_eq!(saved.enrolled.as_ref(), Some(&instance));
        Ok(())
    }

    #[test]
    fn consecutive_http_failures_report_an_unresponsive_instance() -> Result<()> {
        use std::net::TcpListener;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let SocketAddr::V4(server) = listener.local_addr()? else {
            unreachable!()
        };
        let pid = std::process::id();
        let mut state = RecoveryState::default();
        let worker = std::thread::spawn(move || -> std::io::Result<()> {
            let mut stalled = Vec::new();
            for response in [false, false, true] {
                let (mut stream, _) = listener.accept()?;
                let mut request = [0; b"GET /api/status HTTP/1.0\r\n\r\n".len()];
                stream.read_exact(&mut request)?;
                if response {
                    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n")?;
                } else {
                    stalled.push(std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(850));
                        drop(stream);
                    }));
                }
            }
            for stream in stalled {
                stream.join().unwrap();
            }
            Ok(())
        });
        for misses in [1, HEALTH_MISSES, 0] {
            state.record_health(status_responds(pid, server));
            assert_eq!(state.missed_probes, misses);
            assert_eq!(state.attempts, 0);
        }
        worker.join().unwrap()?;
        Ok(())
    }
}
