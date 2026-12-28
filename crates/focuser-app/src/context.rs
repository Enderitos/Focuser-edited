//! Shared runtime state every command executes against.
//!
//! Moved out of `focuser-ui`'s `AppState` so the GUI, the CLI, and the service
//! all drive the same engine through the same handle instead of each opening
//! their own `BlockEngine`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use focuser_common::error::{FocuserError, Result};
use focuser_common::types::EntityId;
use focuser_core::intentional_override::{OverrideReply, OverrideRequest, SiteGrant};

const RECENT_BLOCK_WINDOW: Duration = Duration::from_secs(60);
const MAX_RECENT_BLOCKS: usize = 8;

#[derive(Default)]
struct RecentWebsiteBlocks {
    hosts: Vec<(String, Instant)>,
    open_request: Option<(Instant, Vec<(String, Instant)>)>,
}

use focuser_core::BlockEngine;
use focuser_core::allowance::AllowanceTracker;

/// Events raised by background loops that a frontend should react to
/// (e.g. an OS notification on Pomodoro phase change).
#[derive(Debug, Clone)]
pub enum PomodoroEvent {
    PhaseAdvanced { to: String, cycle: u32 },
    TamperDetected,
}

/// The system-level side effect commands need: pushing the current set of
/// blocked domains into the OS hosts file after a mutation.
///
/// Abstracted as a trait so `focuser-app` does not depend on any particular
/// frontend. The GUI wires in its `blocker::apply_hosts_blocks`, the service
/// wires in its platform blocker, and tests use [`NoopSync`] — which is what
/// makes command behaviour testable without touching a real hosts file.
pub trait SystemSync: Send + Sync {
    fn sync_hosts(&self, domains: &[String]);

    /// Browsers currently running, by `BrowserType` debug name.
    ///
    /// Process enumeration is per-OS and lives in the frontend crates, so the
    /// default is "nothing detected" — which is the honest answer for a headless
    /// context rather than a guess.
    fn running_browsers(&self) -> Vec<String> {
        Vec::new()
    }

    /// Browsers that have reported in from the extension recently.
    fn connected_browsers(&self) -> Vec<String> {
        Vec::new()
    }

    /// Browsers that have reported in *and* granted the extension "Allow in
    /// Incognito" — a subset of [`Self::connected_browsers`].
    ///
    /// A browser can be connected without being in this set: the extension
    /// is installed and checking in, but a private window in that browser
    /// has nothing blocking it, because Chrome hides incognito windows from
    /// an extension that lacks the permission. That gap is what this exists
    /// to surface.
    fn safely_connected_browsers(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether the OS hosts file can actually be written right now.
    ///
    /// Writing it needs administrator or root. When it fails there is no error
    /// anywhere the user can see, so this is what lets the UI say so. Defaults
    /// to `true` because a headless context has nothing better to report and
    /// should not invent a warning.
    fn hosts_writable(&self) -> bool {
        true
    }
}

/// Does nothing. For tests and for headless contexts with no hosts access.
pub struct NoopSync;

impl SystemSync for NoopSync {
    fn sync_hosts(&self, _domains: &[String]) {}
}

/// Everything a command needs in order to run.
pub struct AppContext {
    pub engine: Mutex<BlockEngine>,
    pub allowance_tracker: AllowanceTracker,
    pomodoro_events: Mutex<Vec<PomodoroEvent>>,
    recent_website_blocks: Mutex<RecentWebsiteBlocks>,
    pub(crate) pending_unlock: Mutex<Option<crate::execute::mindful::Authorization>>,
    system: Arc<dyn SystemSync>,
}

impl AppContext {
    /// Build a context with a real system-sync implementation.
    pub fn new(engine: BlockEngine, system: Arc<dyn SystemSync>) -> Self {
        Self {
            engine: Mutex::new(engine),
            allowance_tracker: AllowanceTracker::new(),
            pomodoro_events: Mutex::new(Vec::new()),
            recent_website_blocks: Mutex::default(),
            pending_unlock: Mutex::default(),
            system,
        }
    }

    /// Build a context that performs no system-level side effects.
    pub fn new_headless(engine: BlockEngine) -> Self {
        Self::new(engine, Arc::new(NoopSync))
    }

    /// Re-derive the blocked-domain set from the engine and push it to the OS.
    ///
    /// Call after any mutation that can change which domains are blocked.
    pub fn sync_hosts(&self, engine: &BlockEngine) {
        self.system.sync_hosts(&engine.collect_blocked_domains());
    }

    /// Push an explicit domain set, bypassing the engine.
    ///
    /// Only used to write an empty set, which is how "unblock everything" is
    /// expressed — the sync replaces Focuser's hosts section wholesale, so an
    /// empty list clears it.
    /// Whether the hosts file is writable. See [`SystemSync::hosts_writable`].
    pub fn hosts_writable(&self) -> bool {
        self.system.hosts_writable()
    }

    pub fn sync_hosts_with(&self, domains: &[String]) {
        self.system.sync_hosts(domains);
    }

    pub fn running_browsers(&self) -> Vec<String> {
        self.system.running_browsers()
    }

    pub fn connected_browsers(&self) -> Vec<String> {
        self.system.connected_browsers()
    }

    pub fn safely_connected_browsers(&self) -> Vec<String> {
        self.system.safely_connected_browsers()
    }

    /// Domains currently exempt from blocking because an allowance still has
    /// time left today.
    ///
    /// **Empty when no browser extension is connected.** Browser time is
    /// measured by the extension and nothing else — the desktop watcher only
    /// sees processes, not tabs. Granting the exemption anyway would turn
    /// "thirty minutes a day" into "unlimited", because the clock would never
    /// start. Refusing it is the safe direction: the site stays blocked and the
    /// UI says why.
    pub fn allowance_exempt_domains(&self, engine: &BlockEngine) -> Vec<String> {
        if self.connected_browsers().is_empty() {
            return Vec::new();
        }
        self.allowance_tracker.active_allowance_domains(engine)
    }

    /// A statistics report is a hint only. Store a bounded set of hostnames
    /// in memory, separately from stats deduplication.
    pub fn note_website_block(&self, domain: &str) {
        if domain.len() > 253
            || !domain
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        {
            return;
        }
        let host = focuser_common::host::canonical_host(domain);
        if host.is_empty() {
            return;
        }
        if let Ok(mut recent) = self.recent_website_blocks.lock() {
            let now = Instant::now();
            recent
                .hosts
                .retain(|(old, at)| old != &host && now.duration_since(*at) < RECENT_BLOCK_WINDOW);
            recent.hosts.insert(0, (host, now));
            recent.hosts.truncate(MAX_RECENT_BLOCKS);
        }
    }

    /// Only an explicit open request can ask the UI to offer an override.
    pub fn request_website_override_offer(&self) {
        if let Ok(mut recent) = self.recent_website_blocks.lock() {
            let now = Instant::now();
            let hosts = recent
                .hosts
                .iter()
                .filter(|(_, at)| now.duration_since(*at) < RECENT_BLOCK_WINDOW)
                .cloned()
                .collect();
            recent.open_request = Some((now, hosts));
        }
    }

    pub fn take_website_override_offer(&self) -> Result<Option<Vec<String>>> {
        let hosts = {
            let mut recent = self
                .recent_website_blocks
                .lock()
                .map_err(|err| FocuserError::Ipc(err.to_string()))?;
            match recent.open_request.take() {
                Some((opened_at, hosts)) if opened_at.elapsed() < RECENT_BLOCK_WINDOW => hosts,
                _ => return Ok(None),
            }
        };
        self.eligible_override_sites(hosts)
    }

    pub fn recent_website_override_sites(&self) -> Result<Option<Vec<String>>> {
        let hosts = self
            .recent_website_blocks
            .lock()
            .map_err(|err| FocuserError::Ipc(err.to_string()))?
            .hosts
            .clone();
        self.eligible_override_sites(hosts)
    }

    fn eligible_override_sites(
        &self,
        hosts: Vec<(String, Instant)>,
    ) -> Result<Option<Vec<String>>> {
        let mut engine = self
            .engine
            .lock()
            .map_err(|err| FocuserError::Ipc(err.to_string()))?;
        engine.refresh()?;
        if !engine.block_lists().iter().any(|list| {
            list.is_effectively_active()
                && list
                    .intentional_override
                    .as_ref()
                    .is_some_and(|config| config.enabled)
                && list.websites.iter().any(|rule| rule.enabled)
        }) {
            return Ok(None);
        }
        let mut eligible = Vec::new();
        let allowances = self.allowance_exempt_domains(&engine);
        for (host, reported_at) in hosts {
            if reported_at.elapsed() >= RECENT_BLOCK_WINDOW {
                continue;
            }
            let request = OverrideRequest::question(format!("https://{host}/"));
            if matches!(
                engine.intentional_override(request, &allowances)?,
                OverrideReply::Question { .. }
            ) {
                eligible.push(host);
            }
        }
        Ok(Some(eligible))
    }

    pub fn website_override(&self, request: OverrideRequest) -> Result<OverrideReply> {
        let mut engine = self
            .engine
            .lock()
            .map_err(|err| FocuserError::Ipc(err.to_string()))?;
        engine.refresh()?;
        let allowances = self.allowance_exempt_domains(&engine);
        engine.intentional_override(request, &allowances)
    }

    pub fn cancel_website_overrides<'a>(
        &self,
        grants: impl IntoIterator<Item = (EntityId, &'a SiteGrant)>,
    ) -> Result<()> {
        let engine = self
            .engine
            .lock()
            .map_err(|err| FocuserError::Ipc(err.to_string()))?;
        engine.cancel_website_overrides(grants, focuser_common::blocking_time::local_now())
    }

    pub fn push_pomodoro_event(&self, event: PomodoroEvent) {
        if let Ok(mut buf) = self.pomodoro_events.lock() {
            buf.push(event);
        }
    }

    pub fn drain_pomodoro_events(&self) -> Vec<PomodoroEvent> {
        self.pomodoro_events
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_core::Database;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ctx() -> AppContext {
        let db = Database::open_in_memory().unwrap();
        AppContext::new_headless(BlockEngine::new(db).unwrap())
    }

    #[test]
    fn website_offer_filters_stale_ambiguous_and_ineligible_reports() {
        use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
        let ctx = ctx();
        let mut list = BlockList::new("Focus");
        for host in ["one.test", "two.test", "stale.test", "later.test"] {
            list.websites.push(WebsiteRule::domain(host));
        }
        list.websites
            .push(WebsiteRule::wildcard("path.test/watch*"));
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why?".into(),
            answer_hash: IntentionalOverride::hash_answer("work").unwrap(),
        });
        ctx.engine
            .lock()
            .unwrap()
            .db()
            .create_block_list(&list)
            .unwrap();
        for host in ["one.test", "www.two.test", "elsewhere.test", "path.test"] {
            ctx.note_website_block(host);
        }
        ctx.recent_website_blocks
            .lock()
            .unwrap()
            .hosts
            .push(("stale.test".into(), Instant::now() - RECENT_BLOCK_WINDOW));
        assert!(ctx.take_website_override_offer().unwrap().is_none());
        ctx.request_website_override_offer();
        ctx.note_website_block("one.test");
        ctx.note_website_block("later.test");
        assert_eq!(
            ctx.take_website_override_offer().unwrap().unwrap(),
            ["two.test", "one.test"]
        );
        assert!(ctx.take_website_override_offer().unwrap().is_none());

        ctx.request_website_override_offer();
        {
            let mut recent = ctx.recent_website_blocks.lock().unwrap();
            let (_, hosts) = recent.open_request.as_mut().unwrap();
            hosts
                .iter_mut()
                .find(|(host, _)| host == "later.test")
                .unwrap()
                .1 = Instant::now() - RECENT_BLOCK_WINDOW;
        }
        assert_eq!(
            ctx.take_website_override_offer().unwrap().unwrap(),
            ["one.test", "two.test"]
        );
    }

    #[test]
    fn drain_returns_pushed_events_then_empties() {
        let ctx = ctx();
        ctx.push_pomodoro_event(PomodoroEvent::TamperDetected);
        ctx.push_pomodoro_event(PomodoroEvent::PhaseAdvanced {
            to: "work".into(),
            cycle: 2,
        });

        assert_eq!(ctx.drain_pomodoro_events().len(), 2);
        assert!(
            ctx.drain_pomodoro_events().is_empty(),
            "drain must consume the buffer"
        );
    }

    #[derive(Default)]
    struct CountingSync(AtomicUsize);

    impl SystemSync for CountingSync {
        fn sync_hosts(&self, _domains: &[String]) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn sync_hosts_delegates_to_the_injected_impl() {
        let counter = Arc::new(CountingSync::default());
        let db = Database::open_in_memory().unwrap();
        let engine = BlockEngine::new(db).unwrap();
        let ctx = AppContext::new(engine, counter.clone());

        {
            let eng = ctx.engine.lock().unwrap();
            ctx.sync_hosts(&eng);
        }

        assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    }
}
