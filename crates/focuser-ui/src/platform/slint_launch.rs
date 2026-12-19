//! Start the window process at the interactive user's privilege level.
use anyhow::{Context, Result, ensure};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            DuplicateTokenEx, EqualSid, GetTokenInformation, PSECURITY_DESCRIPTOR,
            SECURITY_ATTRIBUTES, SecurityImpersonation, TOKEN_ACCESS_MASK, TOKEN_ASSIGN_PRIMARY,
            TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation,
            TokenPrimary, TokenUser,
        },
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{
                CREATE_PROCESS_LOGON_FLAGS, CREATE_SUSPENDED, CreateProcessW,
                CreateProcessWithTokenW, GetCurrentProcess, OpenProcess, OpenProcessToken,
                PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, STARTUPINFOW,
                TerminateProcess, WaitForSingleObject,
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

struct LocalAllocation(HLOCAL);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: Win32 allocated this SID string or security descriptor with LocalAlloc.
        let _ = unsafe { LocalFree(self.0) };
    }
}

pub(super) struct Child {
    pub(super) pid: u32,
    process: Handle,
    job: Option<Handle>,
}

impl Drop for Child {
    fn drop(&mut self) {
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

fn desktop_token() -> Result<Handle> {
    let mut pid = 0;
    // SAFETY: the window handle is borrowed and pid is writable.
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid)) };
    ensure!(pid != 0, "The interactive Windows shell is unavailable");
    // SAFETY: the shell process is opened only to inspect and duplicate its token.
    let shell = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
    let source = token(shell.0, TOKEN_QUERY | TOKEN_DUPLICATE)?;
    let current = current_token()?;
    with_user_sid(&source, |source_sid| {
        with_user_sid(&current, |current_sid| {
            // SAFETY: both SID buffers outlive the comparison.
            unsafe { EqualSid(source_sid, current_sid) }
                .context("The shell belongs to another user")
        })
    })?;

    let mut elevation = TOKEN_ELEVATION::default();
    let mut written = 0;
    let mut primary = HANDLE::default();
    // SAFETY: out parameters and token buffers are valid for the calls.
    unsafe {
        GetTokenInformation(
            source.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of_val(&elevation) as u32,
            &mut written,
        )?;
        ensure!(
            elevation.TokenIsElevated == 0,
            "The interactive shell is elevated"
        );
        DuplicateTokenEx(
            source.0,
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        )?;
    }
    Ok(Handle(primary))
}

pub(super) fn server(name: &str) -> Result<NamedPipeServer> {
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

pub(super) fn spawn(exe: &Path, arguments: &str, elevated: bool) -> Result<Child> {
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
    let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        BasicLimitInformation:
            windows::Win32::System::JobObjects::JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            },
        ..Default::default()
    };
    // SAFETY: the unnamed job owns no other processes, and limits has the specified layout.
    let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR::null())? });
    unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        )?;
    }

    // SAFETY: the mutable command line and terminated paths live through process creation.
    // Start suspended so arbitrary UI code cannot run before it is in our private job.
    unsafe {
        if elevated {
            let desktop = desktop_token()?;
            CreateProcessWithTokenW(
                desktop.0,
                CREATE_PROCESS_LOGON_FLAGS(0),
                PCWSTR(program.as_ptr()),
                PWSTR(command.as_mut_ptr()),
                CREATE_SUSPENDED,
                None,
                PCWSTR(directory.as_ptr()),
                &startup,
                &mut info,
            )?;
        } else {
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                PWSTR(command.as_mut_ptr()),
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                PCWSTR(directory.as_ptr()),
                &startup,
                &mut info,
            )?;
        }
    }
    let child = Child {
        pid: info.dwProcessId,
        process: Handle(info.hProcess),
        job: Some(job),
    };
    let thread = Handle(info.hThread);
    // SAFETY: handles belong to the newly created suspended process and its initial thread.
    unsafe {
        AssignProcessToJobObject(child.job.as_ref().unwrap().0, child.process.0)?;
        ensure!(
            ResumeThread(thread.0) != u32::MAX,
            "Could not resume the Focuser window process"
        );
    }
    Ok(child)
}
