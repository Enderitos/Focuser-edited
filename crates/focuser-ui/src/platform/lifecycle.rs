//! Windows notifications and interrupt-time samples for existing workers.
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::Thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::{HANDLE, HWND, WPARAM},
    System::{
        Power::{
            HPOWERNOTIFY, RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification,
        },
        RemoteDesktop::{
            NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
            WTSUnRegisterSessionNotification,
        },
        WindowsProgramming::{QueryInterruptTimePrecise, QueryUnbiasedInterruptTimePrecise},
    },
    UI::WindowsAndMessaging::*,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Change {
    Suspend,
    Resume,
    Session,
    Clock,
}

pub(super) fn change(message: u32, parameter: WPARAM) -> Option<Change> {
    let event = parameter.0 as u32;
    match (message, event) {
        (WM_POWERBROADCAST, PBT_APMSUSPEND) => Some(Change::Suspend),
        (
            WM_POWERBROADCAST,
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL,
        ) => Some(Change::Resume),
        (
            WM_WTSSESSION_CHANGE,
            WTS_SESSION_LOCK
            | WTS_SESSION_UNLOCK
            | WTS_CONSOLE_CONNECT
            | WTS_CONSOLE_DISCONNECT
            | WTS_REMOTE_CONNECT
            | WTS_REMOTE_DISCONNECT,
        ) => Some(Change::Session),
        (WM_TIMECHANGE, _) => Some(Change::Clock),
        _ => None,
    }
}

pub(super) struct Notifications {
    window: HWND,
    power: Option<HPOWERNOTIFY>,
    session: bool,
}

impl Notifications {
    /// The caller drops the registrations on the window thread before destruction.
    pub(super) fn register(window: HWND) -> Self {
        // SAFETY: Both registrations target this live window on its owning thread.
        let power = unsafe {
            RegisterSuspendResumeNotification(HANDLE(window.0), DEVICE_NOTIFY_WINDOW_HANDLE)
        }
        .inspect_err(
            |error| tracing::warn!(%error, "Could not subscribe to Windows power notifications"),
        )
        .ok();
        let session = unsafe { WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) }
            .inspect_err(|error| tracing::warn!(%error, "Could not subscribe to Windows session notifications"))
            .is_ok();
        Self {
            window,
            power,
            session,
        }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        // SAFETY: Release only this window's successful registrations.
        unsafe {
            if self.session {
                let _ = WTSUnRegisterSessionNotification(self.window);
            }
            if let Some(power) = self.power {
                let _ = UnregisterSuspendResumeNotification(power);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Sample {
    boot: Duration,
    awake: Duration,
}

impl Sample {
    pub(crate) fn now() -> Self {
        // SAFETY: Both queries take no input and return time in 100 ns units.
        let (boot, awake) = unsafe {
            (
                QueryInterruptTimePrecise(),
                QueryUnbiasedInterruptTimePrecise(),
            )
        };
        Self {
            boot: Duration::from_nanos(boot * 100),
            awake: Duration::from_nanos(awake * 100),
        }
    }

    pub(crate) fn awake_time(self) -> Duration {
        self.awake
    }

    pub(crate) fn elapsed_since(self, prior: Self) -> Duration {
        self.boot.saturating_sub(prior.boot)
    }

    pub(crate) fn slept_since(self, prior: Self) -> bool {
        self.elapsed_since(prior)
            .saturating_sub(self.awake.saturating_sub(prior.awake))
            >= Duration::from_millis(100)
    }
}

struct BrowserUsageClock {
    previous: Sample,
    uninterrupted_since: Duration,
}

impl BrowserUsageClock {
    fn new(now: Sample) -> Self {
        Self {
            previous: now,
            uninterrupted_since: now.awake_time(),
        }
    }

    fn credit(&mut self, now: Sample, requested: u32) -> u32 {
        if now.slept_since(self.previous) {
            self.uninterrupted_since = now.awake_time();
        }
        self.previous = now;
        now.awake_time()
            .saturating_sub(self.uninterrupted_since)
            .as_secs()
            .min(u64::from(requested)) as u32
    }
}

static BROWSER_USAGE: Mutex<Option<BrowserUsageClock>> = Mutex::new(None);

pub(super) fn begin_browser_usage() {
    *BROWSER_USAGE.lock().unwrap() = Some(BrowserUsageClock::new(Sample::now()));
}

pub(crate) fn browser_usage_credit(requested: u32) -> u32 {
    BROWSER_USAGE
        .lock()
        .unwrap()
        .as_mut()
        .map_or(requested, |clock| clock.credit(Sample::now(), requested))
}

// One pending wake is sufficient. Reconciliation always reads the current
// authoritative state on the worker that already owns enforcement.
#[derive(Default)]
struct Wake {
    pending: AtomicBool,
    worker: Mutex<Option<Thread>>,
}

impl Wake {
    fn request(&self) {
        if !self.pending.swap(true, Ordering::AcqRel)
            && let Ok(worker) = self.worker.lock()
            && let Some(worker) = &*worker
        {
            worker.unpark();
        }
    }

    fn take(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }
}

static RECONCILE: Wake = Wake {
    pending: AtomicBool::new(false),
    worker: Mutex::new(None),
};

pub(super) fn set_worker(worker: Option<Thread>) {
    if let Ok(mut slot) = RECONCILE.worker.lock() {
        *slot = worker;
        if RECONCILE.pending.load(Ordering::Acquire)
            && let Some(worker) = &*slot
        {
            worker.unpark();
        }
    }
}

pub(super) fn request_reconcile() {
    RECONCILE.request();
}

pub(crate) fn take_reconcile_request() -> bool {
    RECONCILE.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_transitions_coalesce_and_can_repeat() {
        let wake = Wake::default();
        for _ in 0..4 {
            assert_eq!(
                change(WM_POWERBROADCAST, WPARAM(PBT_APMSUSPEND as _)),
                Some(Change::Suspend)
            );
            for event in [PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND] {
                assert_eq!(
                    change(WM_POWERBROADCAST, WPARAM(event as _)),
                    Some(Change::Resume)
                );
                wake.request();
            }
            assert!(wake.take());
            assert!(!wake.take());
        }
        assert_eq!(
            change(WM_WTSSESSION_CHANGE, WPARAM(WTS_SESSION_LOCK as _)),
            Some(Change::Session)
        );
        assert_eq!(
            change(WM_WTSSESSION_CHANGE, WPARAM(WTS_SESSION_UNLOCK as _)),
            Some(Change::Session)
        );
        assert_eq!(change(WM_TIMECHANGE, WPARAM(0)), Some(Change::Clock));
        assert_eq!(
            change(WM_POWERBROADCAST, WPARAM(PBT_APMPOWERSTATUSCHANGE as _)),
            None
        );
    }

    #[test]
    fn samples_distinguish_sleep_from_a_delayed_callback_without_notifications() {
        let sample = |boot, awake| Sample {
            boot: Duration::from_secs(boot),
            awake: Duration::from_secs(awake),
        };
        assert!(sample(3_605, 6).slept_since(sample(5, 5)));
        assert!(!sample(3_605, 3_605).slept_since(sample(5, 5)));
        assert!(!sample(3_606, 7).slept_since(sample(3_605, 6)));
    }

    #[test]
    fn browser_ticks_do_not_backfill_shutdown_or_hibernation() {
        let sample = |boot, awake| Sample {
            boot: Duration::from_secs(boot),
            awake: Duration::from_secs(awake),
        };
        let mut credit = BrowserUsageClock::new(sample(20, 20));
        assert_eq!(credit.credit(sample(22, 22), 60), 2);
        assert_eq!(credit.credit(sample(3_623, 23), 60), 0);
        assert_eq!(credit.credit(sample(3_628, 28), 60), 5);
        assert_eq!(credit.credit(sample(3_633, 33), 3), 3);
        assert_eq!(credit.credit(sample(7_233, 33), 0), 0);
        assert_eq!(credit.credit(sample(7_234, 34), 60), 1);
    }
}
