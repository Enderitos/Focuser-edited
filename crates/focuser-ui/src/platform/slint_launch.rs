//! Start Focuser child processes at the interactive user's privilege level.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsStr, c_void},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::null_mut,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Security::{
            EqualSid, GetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_DUPLICATE, TOKEN_QUERY,
            TOKEN_USER, TokenUser,
        },
        System::{
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{
                CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
                DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
                GetExitCodeProcess, InitializeProcThreadAttributeList,
                LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess, OpenProcessToken,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, PROCESS_CREATE_PROCESS, PROCESS_INFORMATION,
                PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, STARTUPINFOEXW, STARTUPINFOW,
                TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId},
    },
    core::{PCWSTR, PWSTR},
};

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: only owned handles returned by Win32 are wrapped.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct WindowJob(Handle);

impl WindowJob {
    pub(super) fn new() -> Result<Self> {
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation:
                windows::Win32::System::JobObjects::JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
            ..Default::default()
        };
        // SAFETY: the unnamed job owns no other processes, and limits has the specified layout.
        let job = Handle(
            unsafe { CreateJobObjectW(None, PCWSTR::null()) }
                .context("Could not create the window process job")?,
        );
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )
            .context("Could not configure the window process job")?;
        }
        Ok(Self(job))
    }

    pub(super) fn assign(&self, process: HANDLE) -> Result<()> {
        // SAFETY: The caller retains the live process handle during assignment.
        unsafe { AssignProcessToJobObject(self.0.0, process) }
            .context("Could not assign the window process to its job")
    }
}

pub(super) struct Child {
    pub(super) pid: u32,
    process: Handle,
    job: Option<WindowJob>,
    terminate_on_drop: bool,
}

impl Child {
    #[cfg(feature = "native-slint")]
    pub(super) fn exited(&self) -> bool {
        // SAFETY: the child retains the process handle.
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_OBJECT_0 }
    }

    #[cfg(feature = "native-slint")]
    pub(super) fn exit_within(&self, timeout: std::time::Duration) -> Result<Option<u32>> {
        use windows::Win32::Foundation::WAIT_TIMEOUT;

        // SAFETY: The launcher owns the process handle. This bounded wait
        // runs on its dedicated worker after the window channel closes.
        unsafe {
            match WaitForSingleObject(self.process.0, timeout.as_millis() as u32) {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    GetExitCodeProcess(self.process.0, &mut code)?;
                    Ok(Some(code))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(windows::core::Error::from_win32().into()),
            }
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if !self.terminate_on_drop {
            return;
        }
        // Closing the private job also terminates a hung or suspended UI.
        drop(self.job.take());
        // SAFETY: the process handle stays valid until after the wait.
        unsafe {
            if WaitForSingleObject(self.process.0, 0) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(self.process.0, 1);
                let _ = WaitForSingleObject(self.process.0, u32::MAX);
            }
        }
    }
}

fn token(process: HANDLE, access: TOKEN_ACCESS_MASK) -> Result<Handle> {
    let mut token = HANDLE::default();
    // SAFETY: process is live, and the out parameter owns the returned handle.
    unsafe { OpenProcessToken(process, access, &mut token)? };
    Ok(Handle(token))
}

fn with_user_sid<T>(
    token: &Handle,
    read: impl FnOnce(windows::Win32::Security::PSID) -> Result<T>,
) -> Result<T> {
    // SAFETY: the aligned buffer fits TOKEN_USER and the maximum SID. Both
    // remain live while the callback accesses the returned SID pointer.
    let mut storage = [0usize; 32];
    let mut written = 0;
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(storage.as_mut_ptr().cast()),
            size_of_val(&storage) as u32,
            &mut written,
        )?;
        read((*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn current_token() -> Result<Handle> {
    // SAFETY: the current process pseudo-handle is always available here.
    token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)
}

fn verify_user(process_token: &Handle) -> Result<()> {
    let current = current_token()?;
    with_user_sid(process_token, |source_sid| {
        with_user_sid(&current, |current_sid| {
            // SAFETY: both SID buffers outlive the comparison.
            unsafe { EqualSid(source_sid, current_sid) }
                .context("The UI process belongs to another user")
        })
    })
}

fn desktop_shell() -> Result<(Handle, Handle)> {
    let mut pid = 0;
    // SAFETY: the shell window handle is borrowed.
    let window = unsafe { GetShellWindow() };
    ensure!(
        !window.0.is_null(),
        "GetShellWindow found no interactive shell"
    );
    // SAFETY: the window handle is borrowed and pid is writable.
    if unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) } == 0 {
        return Err(windows::core::Error::from_win32())
            .context("Could not query the shell window owner");
    }
    ensure!(
        super::instance::session(pid).context("Could not query the shell session")?
            == super::instance::session(std::process::id())
                .context("Could not query the resident session")?,
        "The interactive shell is in another session"
    );
    // SAFETY: this handle is used to inspect the shell and inherit its token.
    let shell = Handle(
        unsafe {
            OpenProcess(
                PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        }
        .context("Could not open the interactive shell process")?,
    );
    let source = token(shell.0, TOKEN_QUERY | TOKEN_DUPLICATE)
        .context("Could not open the interactive shell token")?;
    verify_user(&source).context("Could not verify the interactive shell user")?;
    ensure!(
        !crate::windows_process_is_elevated(shell.0)
            .context("Could not query interactive shell elevation")?,
        "The interactive shell is elevated"
    );
    Ok((shell, source))
}

struct Environment(*mut c_void);

impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: this block was allocated by CreateEnvironmentBlock.
        let _ = unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the attribute list was initialized and its backing storage is still live.
        unsafe { DeleteProcThreadAttributeList(self.0) };
    }
}

fn spawn_from_desktop(
    program: PCWSTR,
    command: PWSTR,
    directory: PCWSTR,
    info: &mut PROCESS_INFORMATION,
) -> Result<()> {
    let (shell, source) =
        desktop_shell().context("Could not verify the unelevated desktop shell")?;
    let mut environment = null_mut();
    // SAFETY: Windows queries the live shell token and returns an owned Unicode block.
    unsafe { CreateEnvironmentBlock(&mut environment, source.0, false) }
        .context("Could not create the desktop user's environment")?;
    let environment = Environment(environment);

    let mut size = 0;
    // SAFETY: a null list asks Windows for the required size.
    let sizing = unsafe {
        InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), 1, 0, &mut size)
    };
    if size == 0 {
        sizing.context("Could not size the desktop launch attributes")?;
        anyhow::bail!("The desktop launch attribute list has zero size");
    }
    let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
    // SAFETY: the backing store is aligned and contains at least size writable bytes.
    unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) }
        .context("Could not initialize the desktop launch attribute list")?;
    let _attributes = Attributes(list);
    // Inherit the verified shell's primary token through CreateProcessW. This
    // needs neither a secondary logon nor a change to the task's privileges.
    // SAFETY: the shell handle, strings, environment and attributes stay live
    // for process creation. Windows writes the new handles to info.
    unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            Some((&shell.0 as *const HANDLE).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )
        .context("Could not set the interactive shell as the creation parent")?;
        let mut desktop = wide(r"winsta0\default");
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                ..Default::default()
            },
            lpAttributeList: list,
        };
        CreateProcessW(
            program,
            command,
            None,
            None,
            false,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            Some(environment.0),
            directory,
            &startup.StartupInfo,
            info,
        )
        .context("Could not create the window process from the interactive desktop")
    }
}

#[cfg(feature = "native-slint")]
pub(super) fn server(name: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
    };

    struct LocalAllocation(HLOCAL);

    impl Drop for LocalAllocation {
        fn drop(&mut self) {
            // SAFETY: Win32 allocated this SID string or descriptor with LocalAlloc.
            let _ = unsafe { LocalFree(self.0) };
        }
    }

    let sid = with_user_sid(&current_token()?, |sid| {
        let mut string = PWSTR::null();
        // SAFETY: the input SID is valid and Windows owns the new string until LocalFree.
        unsafe {
            ConvertSidToStringSidW(sid, &mut string)?;
            let _string = LocalAllocation(HLOCAL(string.0.cast()));
            Ok(string.to_string()?)
        }
    })?;
    // The unelevated child needs write access even when the owner is elevated.
    // Both endpoints still authenticate the peer PID before exchanging data.
    let sddl = wide(format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{sid})S:(ML;;NW;;;ME)"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the SDDL string is terminated and descriptor is a valid out pointer.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1,
            &mut descriptor,
            None,
        )?;
    }
    let _descriptor = LocalAllocation(HLOCAL(descriptor.0));
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    // SAFETY: attributes and its descriptor live through the synchronous creation call.
    Ok(unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                name,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )?
    })
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

pub(crate) fn run_setup_user_child(exe: &Path, arguments: &str) -> Result<()> {
    let child = spawn(exe, arguments, true)?;
    let mut code = 0;
    // SAFETY: The child keeps the process handle live through the wait and exit check.
    unsafe {
        ensure!(
            WaitForSingleObject(child.process.0, 15_000) == WAIT_OBJECT_0,
            "Timed out updating this Windows account"
        );
        GetExitCodeProcess(child.process.0, &mut code)?;
    }
    ensure!(
        code == 0,
        "Focuser account maintenance failed (exit {code})"
    );
    Ok(())
}

pub(super) fn spawn(exe: &Path, arguments: &str, elevated: bool) -> Result<Child> {
    spawn_inner(exe, arguments, elevated, true)
}

pub(super) fn start_installed_from_desktop(exe: &Path) -> Result<()> {
    spawn_inner(exe, "", true, false)?;
    Ok(())
}

fn spawn_inner(exe: &Path, arguments: &str, elevated: bool, managed: bool) -> Result<Child> {
    let program = wide(exe);
    let mut command = Vec::from([b'"' as u16]);
    command.extend(exe.as_os_str().encode_wide());
    command.extend(wide(format!("\" {arguments}")));
    let directory = wide(
        exe.parent()
            .context("The Focuser executable has no parent directory")?,
    );
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    let job = managed.then(WindowJob::new).transpose()?;

    // Start suspended so UI code cannot run before verifying its token and
    // assigning the private job.
    let program = PCWSTR(program.as_ptr());
    let command = PWSTR(command.as_mut_ptr());
    let directory = PCWSTR(directory.as_ptr());
    if elevated {
        spawn_from_desktop(program, command, directory, &mut info)?;
    } else {
        // SAFETY: the command line and paths live through process creation.
        unsafe {
            CreateProcessW(
                program,
                command,
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                directory,
                &startup,
                &mut info,
            )
        }
        .context("Could not create the window process for the direct launch")?;
    }
    let mut child = Child {
        pid: info.dwProcessId,
        process: Handle(info.hProcess),
        job,
        terminate_on_drop: true,
    };
    let thread = Handle(info.hThread);
    ensure!(
        !crate::windows_process_is_elevated(child.process.0)
            .context("Could not query the suspended child's elevation")?,
        "The window process has an elevated token"
    );
    ensure!(
        super::instance::session(child.pid)
            .context("Could not query the suspended child's session")?
            == super::instance::session(std::process::id())
                .context("Could not query the resident session")?,
        "The window process is in another session"
    );
    verify_user(
        &token(child.process.0, TOKEN_QUERY)
            .context("Could not open the suspended child's token")?,
    )
    .context("Could not verify the suspended child's user")?;
    if let Some(job) = &child.job {
        job.assign(child.process.0)?;
    }
    // SAFETY: the handle belongs to the newly created initial thread.
    unsafe {
        if ResumeThread(thread.0) == u32::MAX {
            return Err(windows::core::Error::from_win32())
                .context("Could not resume the Focuser window process");
        }
    }
    child.terminate_on_drop = managed;
    Ok(child)
}
