//! Opt-in startup markers on the shared Windows monotonic clock.
use std::sync::OnceLock;
use windows::{
    Win32::System::{
        Diagnostics::Debug::OutputDebugStringA,
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
    },
    core::PCSTR,
};

#[derive(Clone, Copy, Default)]
pub(super) struct Timing(Option<i64>);

impl Timing {
    pub(super) fn enabled() -> Self {
        static FREQUENCY: OnceLock<Option<i64>> = OnceLock::new();
        Self(*FREQUENCY.get_or_init(|| {
            if std::env::var_os("FOCUSER_SLINT_STARTUP_TIMING").as_deref()
                != Some(std::ffi::OsStr::new("1"))
            {
                return None;
            }
            let mut hz = 0;
            // SAFETY: Windows writes the frequency to this live output argument.
            unsafe { QueryPerformanceFrequency(&mut hz) }.ok()?;
            (hz > 0).then_some(hz)
        }))
    }

    pub(super) fn is_enabled(self) -> bool {
        self.0.is_some()
    }

    pub(super) fn mark(self, phase: &'static str) {
        self.emit(phase, None);
    }

    pub(super) fn child_spawned(self, pid: u32) {
        self.emit("child_spawn_returned", Some(pid));
    }

    fn emit(self, phase: &'static str, child: Option<u32>) {
        let Some(hz) = self.0 else { return };
        let mut ticks = 0;
        // SAFETY: Windows writes the counter to this live output argument.
        if unsafe { QueryPerformanceCounter(&mut ticks) }.is_err() {
            return;
        }
        let micros = i128::from(ticks) * 1_000_000 / i128::from(hz);
        // This record contains only a fixed phase name, the clock, and PIDs.
        let mut line = format!(
            "FocuserStartup qpc_us={micros} pid={} phase={phase}",
            std::process::id()
        );
        if let Some(pid) = child {
            use std::fmt::Write;
            let _ = write!(line, " child_pid={pid}");
        }
        line.push_str("\n\0");
        // SAFETY: The record is NUL-terminated and lives through this call.
        unsafe { OutputDebugStringA(PCSTR(line.as_ptr())) };
    }
}
