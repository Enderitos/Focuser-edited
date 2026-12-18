//! Standalone test fixture for the Windows startup task integration test.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, fs::OpenOptions, io::Write, process};

fn main() -> std::io::Result<()> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("probe mode");
    let log = args.next().expect("probe log path");
    {
        let mut file = OpenOptions::new().create(true).append(true).open(log)?;
        writeln!(file, "{} {}", process::id(), session()?)?;
    }
    match mode.to_str() {
        Some("clean") => Ok(()),
        Some("nonzero") => process::exit(37),
        Some("abort") => process::abort(),
        _ => panic!("unknown probe mode"),
    }
}

#[cfg(windows)]
fn session() -> std::io::Result<u32> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    }
    let mut session = 0;
    // SAFETY: The output pointer refers to writable storage for one DWORD.
    if unsafe { ProcessIdToSessionId(process::id(), &mut session) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(session)
}

#[cfg(not(windows))]
fn session() -> std::io::Result<u32> {
    Ok(0)
}
