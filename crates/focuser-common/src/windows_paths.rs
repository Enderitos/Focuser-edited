//! Trusted Windows system paths for operations that may run elevated.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

/// Resolve the OS system directory without consulting environment variables,
/// the working directory, or the executable search path.
pub fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 260];
    loop {
        // SAFETY: Win32 receives a writable slice and its length. On success
        // the returned length excludes the terminator.
        let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < buffer.len() {
            let path = PathBuf::from(OsString::from_wide(&buffer[..len]));
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Windows returned a relative system directory",
                ));
            }
            return Ok(path);
        }
        if len >= 32_768 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows system directory is too long",
            ));
        }
        buffer.resize(len + 1, 0);
    }
}

/// Resolve the application directory without trusting ProgramFiles environment
/// variables inherited from the user.
pub fn program_files(x86: bool) -> io::Result<PathBuf> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramFilesX64, FOLDERID_ProgramFilesX86, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };

    let id = if x86 {
        &FOLDERID_ProgramFilesX86
    } else {
        &FOLDERID_ProgramFilesX64
    };
    // SAFETY: the folder ID is constant. Windows allocates a NUL-terminated
    // path for the current token; copy it before releasing the allocation.
    let path = unsafe {
        let value = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE::default())
            .map_err(io::Error::other)?;
        let path = PathBuf::from(OsString::from_wide(value.as_wide()));
        CoTaskMemFree(Some(value.0.cast()));
        path
    };
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows returned a relative Program Files directory",
        ));
    }
    Ok(path)
}

/// Staged native binaries are never application entry points. The installer
/// uses a separate maintenance entry point that does not load the database.
pub fn is_native_setup_image(image: &std::path::Path) -> io::Result<bool> {
    let workspace = program_files(false)?.join("Focuser Machine Setup");
    let contains = |image: &std::path::Path, workspace: &std::path::Path| {
        image.ancestors().any(|path| {
            path.to_string_lossy()
                .eq_ignore_ascii_case(&workspace.to_string_lossy())
        })
    };
    if contains(image, &workspace) {
        return Ok(true);
    }
    // Recognize aliases such as DOS short paths. There is no stage before
    // the installer has created this directory.
    match workspace.canonicalize() {
        Ok(workspace) => Ok(contains(&image.canonicalize()?, &workspace)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Machine-only WebView2 runtime for a desktop that has elevated privileges.
pub fn machine_webview_runtime() -> io::Result<PathBuf> {
    use winreg::{
        RegKey,
        enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY},
    };
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
        KEY_READ | KEY_WOW64_32KEY,
    )?;
    let version: String = key.get_value("pv")?;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 4
        || parts.iter().any(|part| {
            part.parse::<u32>().is_err() || !part.bytes().all(|byte| byte.is_ascii_digit())
        })
        || version == "0.0.0.0"
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid machine WebView2 version",
        ));
    }
    let path = program_files(true)?
        .join(r"Microsoft\EdgeWebView\Application")
        .join(version);
    if !path.join("msedgewebview2.exe").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The machine WebView2 runtime is unavailable",
        ));
    }
    Ok(path)
}
