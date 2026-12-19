//! Standalone test fixture for the Windows startup task integration test.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, fs::OpenOptions, io::Write, process};

fn main() -> std::io::Result<()> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("probe mode");
    let log = args.next().expect("probe log path");
    let first_run = !std::path::Path::new(&log).exists();
    {
        let mut file = OpenOptions::new().create(true).append(true).open(log)?;
        writeln!(
            file,
            "{} {} {}",
            process::id(),
            session()?,
            creation_time()?
        )?;
    }
    match mode.to_str() {
        Some("clean") => Ok(()),
        Some("nonzero") => process::exit(37),
        Some("abort") => process::abort(),
        Some("end-task") => {
            if first_run {
                // The harness terminates only this test fixture. Still
                // self-exit if the harness is interrupted.
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
            Ok(())
        }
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

#[cfg(windows)]
fn creation_time() -> std::io::Result<u64> {
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(
            handle: isize,
            created: *mut FileTime,
            exited: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let [mut created, mut exited, mut kernel, mut user] =
        std::array::from_fn(|_| FileTime { low: 0, high: 0 });
    // SAFETY: Each output has its own FILETIME and the pseudo-handle addresses this process.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok((u64::from(created.high) << 32) | u64::from(created.low))
}

#[cfg(not(windows))]
fn creation_time() -> std::io::Result<u64> {
    Ok(0)
}
