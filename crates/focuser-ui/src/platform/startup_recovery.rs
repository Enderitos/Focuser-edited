//! Demand-start the protected startup task after a recorded Focuser run fails.

use std::{
    fs::{File, OpenOptions},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE, RPC_E_CHANGED_MODE,
        },
        Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_STATISTICS, TokenStatistics},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Registry::*,
            RemoteDesktop::ProcessIdToSessionId,
            TaskScheduler::*,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
    core::{BSTR, HSTRING, Interface, PCWSTR, VARIANT, w},
};

const STARTUP: &str = "Focuser";
const RECOVERY: &str = "Focuser Recovery";
const MAX_ATTEMPTS: u8 = 3;
pub(crate) const APPLICATION_EXIT_ERROR: i32 = 37;
const STATE_KEY: PCWSTR = w!("RecoverySession");
const CONFIG_KEY: PCWSTR = w!("SOFTWARE\\FocuserMachine\\Startup");

#[derive(Default, Deserialize, Serialize)]
struct RecoveryState {
    logon: u64,
    armed_run: Option<u64>,
    authorized_exit: bool,
    attempts: u8,
    last_failure: Option<u32>,
    last_request_utc: Option<i64>,
}

impl RecoveryState {
    /// Consume the evidence before asking Windows to launch. An RPC error
    /// can occur after the scheduler has already accepted the request.
    fn reserve(&mut self, run: u64, result: u32) -> bool {
        if self.authorized_exit
            || self.armed_run != Some(run)
            || self.attempts >= MAX_ATTEMPTS
            || !application_failure(result)
        {
            return false;
        }
        self.armed_run = None;
        self.attempts += 1;
        self.last_failure = Some(result);
        true
    }
}

fn application_failure(result: u32) -> bool {
    // Accept Focuser's explicit failure exit and common native exceptions.
    // A generic external termination code or scheduler result is ambiguous.
    result == APPLICATION_EXIT_ERROR as u32
        || result == (0x80070000 | APPLICATION_EXIT_ERROR as u32)
        || matches!(
            result,
            0xC0000005 // access violation
            | 0xC000001D // illegal instruction
            | 0xC0000094 // integer divide by zero
            | 0xC00000FD // stack overflow
            | 0xC0000374 // heap corruption
            | 0xC0000409 // fast fail / Rust abort
            | 0xC0000602 // fail-fast exception
        )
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
        let mut data = [0u8; 512];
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
    // SAFETY: These task properties are read in the connected apartment.
    let armed_run = if scheduled && unsafe { task.State()? == TASK_STATE_RUNNING } {
        let time = unsafe { task.LastRunTime()? };
        (time.is_finite() && time > 0.0).then(|| time.to_bits())
    } else {
        None
    };
    let lock = state_lock_file()?;
    lock.lock()?;
    let key = config.session()?;
    let mut state = key.state(logon_id()?)?;
    state.armed_run = armed_run;
    state.authorized_exit = false;
    key.save(&state)
}

pub(super) fn note_start(scheduled: bool) {
    if let Err(error) = mark_start(scheduled) {
        tracing::warn!(%error, "Could not record Focuser startup for recovery");
    }
}

fn mark_exit() -> Result<()> {
    if !crate::elevation_status()? {
        return Ok(());
    }
    let Some(config) = Key::open(HKEY_LOCAL_MACHINE, CONFIG_KEY, false)? else {
        return Ok(());
    };
    let Some(key) = Key::open(config.0, STATE_KEY, true)? else {
        return Ok(());
    };
    let lock = state_lock_file()?;
    lock.lock()?;
    let mut state = key.state(logon_id()?)?;
    state.authorized_exit = true;
    state.armed_run = None;
    key.save(&state)
}

pub(super) fn note_exit() {
    if let Err(error) = mark_exit() {
        tracing::warn!(%error, "Could not record authorized Focuser exit");
    }
}

fn failure_result(task: &IRegisteredTask, expected_run: u64) -> Result<Option<u32>> {
    // SAFETY: The task is called on the thread that connected to the scheduler.
    unsafe {
        if task.State()? != TASK_STATE_READY
            || task.GetInstances(0)?.Count()? != 0
            || task.LastRunTime()?.to_bits() != expected_run
        {
            return Ok(None);
        }
        let result = task.LastTaskResult()? as u32;
        if task.State()? != TASK_STATE_READY || task.LastRunTime()?.to_bits() != expected_run {
            return Ok(None);
        }
        Ok(Some(result))
    }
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
    let Some(run) = state.armed_run else {
        return Ok(());
    };
    if state.authorized_exit || state.attempts >= MAX_ATTEMPTS {
        return Ok(());
    }

    let scheduler = Scheduler::connect()?;
    let Some(startup) =
        scheduler.verified_task(&config, STARTUP, w!("RecoveryStartupAcl"), "--autostart")?
    else {
        return Ok(());
    };
    let Some(result) = failure_result(&startup, run)? else {
        return Ok(());
    };
    if !application_failure(result) {
        return Ok(());
    }

    let Some(recovery) = scheduler.verified_task(
        &config,
        RECOVERY,
        w!("RecoveryCheckAcl"),
        "--recovery-check",
    )?
    else {
        return Ok(());
    };
    // SAFETY: The task properties are queried in the connected apartment.
    if !unsafe { recovery.Enabled()? }.as_bool() || !unsafe { startup.Enabled()? }.as_bool() {
        return Ok(());
    }
    if failure_result(&startup, run)? != Some(result) {
        return Ok(());
    }
    let session = current_session()?;
    ensure!(
        session != 0,
        "Focuser recovery requires an interactive session"
    );
    let lock = state_lock_file()?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    // An independently opened desktop may already own the API. The regular
    // startup single-instance guard also covers a concurrent manual launch.
    if TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, crate::api::API_PORT)),
        Duration::from_millis(150),
    )
    .is_ok()
    {
        return Ok(());
    }
    let mut state = key.state(logon)?;
    if !state.reserve(run, result) {
        return Ok(());
    }
    state.last_request_utc = Some(chrono::Utc::now().timestamp());
    key.save(&state)?;
    drop(lock);
    request_start(&startup, session).context("could not request Focuser startup")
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
        let mut text = "Waiting for a scheduled start".to_owned();
        let mut last_request = None;
        if let Some(key) = Key::open(config.0, STATE_KEY, false)? {
            let state = key.state(logon_id()?)?;
            if state.authorized_exit {
                text = "Paused after Quit".into();
            } else if state.attempts >= MAX_ATTEMPTS {
                text = "Retry limit reached for this sign-in".into();
            } else if state.armed_run.is_some() || state.attempts > 0 {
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
            if let Some(result) = state.last_failure
                && let Some(request) = last_request.as_mut()
            {
                request.push_str(&format!(" (failure 0x{result:08X})"));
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
        let scheduler = Scheduler::connect()?;
        for (mode, expected) in [
            ("nonzero", Some(APPLICATION_EXIT_ERROR as u32)),
            ("abort", Some(0xC0000409)),
            ("clean", Some(0)),
            ("absent", None),
        ] {
            let task = scheduler
                .task(&format!("{prefix}-{mode}"))?
                .context("missing recovery fixture")?;
            // SAFETY: This is a task on the local fixture scheduler connection.
            let run = unsafe { task.LastRunTime()? }.to_bits();
            let mut state = RecoveryState {
                armed_run: expected.map(|_| run),
                ..RecoveryState::default()
            };
            if let Some(expected) = expected {
                let observed = failure_result(&task, run)?.context("fixture has not stopped")?;
                assert_eq!(observed, expected);
                assert_eq!(state.reserve(run, observed), expected != 0);
                if expected != 0 {
                    request_start(&task, session)?;
                    assert!(!state.reserve(run, observed));
                }
            } else {
                assert!(!state.reserve(run, APPLICATION_EXIT_ERROR as u32));
            }
        }
        Ok(())
    }

    #[test]
    fn recovery_requires_a_matching_run_and_an_application_failure() {
        let mut state = RecoveryState {
            armed_run: Some(1),
            ..RecoveryState::default()
        };
        for result in [0, 1, 0x41301, 0x41306, 0x80070002, 0xC000013A] {
            assert!(!state.reserve(1, result));
        }
        assert!(!state.reserve(2, 37));
        assert!(state.reserve(1, 37));
        assert!(!state.reserve(1, 37));
        assert!(!RecoveryState::default().reserve(1, 37));
    }

    #[test]
    fn authorized_exit_and_retry_limit_prevent_a_restart() {
        let mut state = RecoveryState {
            armed_run: Some(1),
            authorized_exit: true,
            ..RecoveryState::default()
        };
        assert!(!state.reserve(1, 0xC0000409));
        state.authorized_exit = false;
        for run in 1..=u64::from(MAX_ATTEMPTS) {
            state.armed_run = Some(run);
            assert!(state.reserve(run, 0xC0000409));
        }
        state.armed_run = Some(10);
        assert!(!state.reserve(10, 0xC0000409));
    }
}
