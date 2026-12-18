//! Standalone test fixture for the Windows startup task integration test.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{env, fs::OpenOptions, io::Write, process};

fn main() -> std::io::Result<()> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("probe mode");
    let log = args.next().expect("probe log path");
    {
        let mut file = OpenOptions::new().create(true).append(true).open(log)?;
        writeln!(file, "{}", process::id())?;
    }
    match mode.to_str() {
        Some("clean") => Ok(()),
        Some("nonzero") => process::exit(37),
        Some("abort") => process::abort(),
        _ => panic!("unknown probe mode"),
    }
}
