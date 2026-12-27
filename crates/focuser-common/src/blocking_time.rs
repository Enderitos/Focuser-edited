//! Enforcement time. The native Windows resident anchors UTC at startup and
//! advances it with a system counter that includes sleep and hibernation.
use chrono::{DateTime, Local, Utc};

#[cfg(any(windows, test))]
#[cfg_attr(windows, derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy)]
pub struct Anchor {
    utc: DateTime<Utc>,
    ticks_ms: u64,
}

#[cfg(any(windows, test))]
impl Anchor {
    fn at(&self, ticks_ms: u64) -> DateTime<Utc> {
        self.utc + chrono::TimeDelta::milliseconds(ticks_ms.saturating_sub(self.ticks_ms) as i64)
    }
}

#[cfg(windows)]
mod windows_clock {
    use super::{Anchor, DateTime, Utc};
    use std::sync::OnceLock;
    use windows::Win32::System::SystemInformation::GetTickCount64;

    static ANCHOR: OnceLock<Anchor> = OnceLock::new();

    fn ticks_ms() -> u64 {
        // SAFETY: This parameterless query reads boot-relative interrupt time.
        unsafe { GetTickCount64() }
    }

    pub(super) fn anchor() {
        ANCHOR.get_or_init(|| Anchor {
            utc: Utc::now(),
            ticks_ms: ticks_ms(),
        });
    }

    pub(super) fn utc() -> Option<DateTime<Utc>> {
        ANCHOR.get().map(|anchor| anchor.at(ticks_ms()))
    }

    pub(super) fn get() -> Option<Anchor> {
        ANCHOR.get().copied()
    }

    pub(super) fn adopt(anchor: Anchor) {
        let _ = ANCHOR.set(anchor);
    }
}

/// Call once in the native resident before serving commands or browser rules.
#[cfg(windows)]
pub fn anchor_native_resident() {
    windows_clock::anchor();
}

/// Share time with the authenticated UI child on the same Windows boot.
#[cfg(windows)]
pub fn native_anchor() -> Option<Anchor> {
    windows_clock::get()
}

#[cfg(windows)]
pub fn adopt_native_anchor(anchor: Anchor) {
    windows_clock::adopt(anchor);
}

pub fn is_anchored() -> bool {
    #[cfg(windows)]
    return native_anchor().is_some();
    #[cfg(not(windows))]
    false
}

pub fn utc_now() -> DateTime<Utc> {
    #[cfg(windows)]
    if let Some(now) = windows_clock::utc() {
        return now;
    }
    Utc::now()
}

pub fn local_now() -> DateTime<Local> {
    utc_now().with_timezone(&Local)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeDelta, TimeZone, Timelike};

    #[test]
    fn elapsed_time_includes_sleep_without_following_utc_clock_edits() {
        let before = Utc.with_ymd_and_hms(2026, 12, 27, 10, 0, 0).unwrap();
        let anchor = Anchor {
            utc: before,
            ticks_ms: 1_000,
        };
        let after = anchor.at(3_601_000);
        assert_eq!(after, before + TimeDelta::hours(1));
        for wall_jump in [-12, 12] {
            let reported_wall = after + TimeDelta::hours(wall_jump);
            assert_ne!(anchor.at(3_601_000), reported_wall);
        }
        // A civil timezone change reprojects the same instant.
        let east = FixedOffset::east_opt(7200).unwrap();
        let west = FixedOffset::west_opt(3600).unwrap();
        assert_eq!(after.with_timezone(&east).hour(), 13);
        assert_eq!(after.with_timezone(&west).hour(), 10);
    }
}
