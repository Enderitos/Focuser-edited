//! Delegate application launches to the existing interactive shell.

use std::ffi::c_void;
use std::io;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation,
    TokenUser,
};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IServiceProvider,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};
use windows::core::{BSTR, Interface, VARIANT};

struct ComApartment;
impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful initialization on this thread.
        unsafe { CoUninitialize() }
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: only successfully opened, owned handles are wrapped.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "The same-user unelevated Windows desktop shell is unavailable",
    )
}

fn token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut handle = HANDLE::default();
    // SAFETY: process is a live handle or the current-process pseudo-handle.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut handle) }.map_err(io::Error::other)?;
    Ok(OwnedHandle(handle))
}

fn verify_shell(window: HWND) -> io::Result<()> {
    let mut shell_pid = 0;
    let mut desktop_pid = 0;
    // SAFETY: only read window ownership; both PID out-pointers are valid.
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut desktop_pid));
        GetWindowThreadProcessId(GetShellWindow(), Some(&mut shell_pid));
    }
    if shell_pid == 0 || shell_pid != desktop_pid {
        return Err(denied());
    }
    // SAFETY: the process is opened for token inspection only. The
    // comparison below checks both identity and elevation before use.
    let process = OwnedHandle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, shell_pid) }
            .map_err(io::Error::other)?,
    );
    let shell = token(process.0)?;
    // SAFETY: the pseudo-handle remains valid for the running process.
    let current = token(unsafe { GetCurrentProcess() })?;

    let mut elevation = TOKEN_ELEVATION::default();
    let mut written = 0;
    // SAFETY: the API receives a correctly sized TOKEN_ELEVATION buffer.
    unsafe {
        GetTokenInformation(
            shell.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut written,
        )
    }
    .map_err(io::Error::other)?;
    if elevation.TokenIsElevated != 0 {
        return Err(denied());
    }

    if same_token_user(&shell, &current)? {
        Ok(())
    } else {
        Err(denied())
    }
}

/// Compare a live process token with the current Windows account.
pub fn is_current_process_user(process: HANDLE) -> io::Result<bool> {
    let other = token(process)?;
    // SAFETY: The pseudo-handle represents this process.
    let current = token(unsafe { GetCurrentProcess() })?;
    same_token_user(&other, &current)
}

fn same_token_user(other: &OwnedHandle, current: &OwnedHandle) -> io::Result<bool> {
    // A pointer-aligned buffer accommodates TOKEN_USER and the maximum SID.
    // Both buffers remain in place until EqualSid has finished.
    let mut other_user = [0usize; 32];
    let mut current_user = [0usize; 32];
    let mut written = 0;
    for (token, data) in [(other.0, &mut other_user), (current.0, &mut current_user)] {
        // SAFETY: supplied memory is writable, aligned, and sized in bytes.
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(data.as_mut_ptr().cast()),
                size_of_val(data) as u32,
                &mut written,
            )
        }
        .map_err(io::Error::other)?;
    }
    // SAFETY: GetTokenInformation initialized these TOKEN_USER values and
    // keeps their SID pointers inside the two still-live buffers.
    match unsafe {
        EqualSid(
            (*other_user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*current_user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
    } {
        Ok(()) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Ensure a machine maintenance operation was started by the account
/// associated with this interactive desktop.
pub fn verify_interactive_user() -> io::Result<()> {
    // SAFETY: GetShellWindow returns a borrowed window handle.
    verify_shell(unsafe { GetShellWindow() })
}

/// Call on a thread that can enter a COM single-threaded apartment. There is
/// intentionally no direct process launch fallback.
pub fn open_as_interactive_user(executable: &str, argument: &str) -> io::Result<()> {
    // SAFETY: COM initialization and teardown are balanced by the guard.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(io::Error::other)?;
    let _com = ComApartment;
    let shell = || -> windows::core::Result<_> {
        // SAFETY: all calls run in this COM apartment; the desktop window
        // handle is verified before using the existing shell dispatch.
        unsafe {
            let windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
            let mut hwnd = 0;
            let desktop = windows.FindWindowSW(
                &VARIANT::from(0i32),
                &VARIANT::default(),
                SWC_DESKTOP,
                &mut hwnd,
                SWFO_NEEDDISPATCH,
            )?;
            let provider: IServiceProvider = desktop.cast()?;
            let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser)?;
            let view = browser.QueryActiveShellView()?;
            let background: IShellFolderViewDual = view.GetItemObject(SVGIO_BACKGROUND)?;
            let dispatch: IShellDispatch2 = background.Application()?.cast()?;
            Ok((dispatch, HWND(hwnd as isize as *mut c_void)))
        }
    };
    let (dispatch, hwnd) = shell().map_err(io::Error::other)?;
    verify_shell(hwnd)?;
    // SAFETY: this automation object belongs to the verified interactive
    // shell. The BSTR and VARIANT values remain live through the call.
    unsafe {
        dispatch.ShellExecute(
            &BSTR::from(executable),
            &VARIANT::from(argument),
            &VARIANT::default(),
            &VARIANT::from("open"),
            &VARIANT::from(SW_SHOWNORMAL.0),
        )
    }
    .map_err(io::Error::other)
}
