//! Local HTTP API server for browser extension communication.
//!
//! Listens on 127.0.0.1:17549. The browser extension calls these endpoints
//! to get blocking rules, add/remove sites, and check domain status.
//!
//! Also tracks which browsers have a connected extension via the
//! `X-Focuser-Browser` header sent by the extension on each request.

use std::collections::HashMap;
use std::io::{self, BufReader, Read};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use focuser_common::extension::{BrowserType, ExtensionRuleSet};
use focuser_core::engine::ExtensionRuleInputs;
#[cfg(feature = "desktop")]
use tracing::error;
use tracing::{debug, info};

use crate::AppState;
use focuser_common::host::{any_host_matches, canonical_host};
use focuser_common::types::WebsiteMatchType;

/// Flag to request the main window to show itself.
pub static SHOW_WINDOW_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn request_show() {
    SHOW_WINDOW_REQUESTED.store(true, Ordering::Relaxed);
    #[cfg(all(windows, not(feature = "desktop")))]
    crate::platform::tray::notify();
}

/// Flag + browser name for showing "install extension" prompt.
pub static EXTENSION_PROMPT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Why a browser was closed, so the prompt tells the user the right fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedReason {
    /// No extension has ever checked in for this browser.
    NotInstalled,
    /// The extension is installed and checking in, but has not been granted
    /// "Allow in Incognito" — so a private window has no coverage at all.
    IncognitoNotAllowed,
}

/// What the prompt about a browser has to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserPrompt {
    /// The browser's display name.
    pub browser: String,
    pub reason: ClosedReason,
    /// Seconds until the browser is closed, while there is still time to fix
    /// it. `None` once it has been closed.
    pub closing_in_secs: Option<u64>,
}

/// The prompt waiting to be shown. One slot: the latest thing worth saying.
static BROWSER_PROMPT: Mutex<Option<BrowserPrompt>> = Mutex::new(None);

/// What one browser's extensions last said.
#[derive(Debug, Clone)]
struct BrowserHeartbeat {
    last_seen: Duration,
    /// Whether the extension may run in private windows, and when it said so,
    /// for each profile. A browser runs one copy of the extension per profile,
    /// and each copy makes up an id for itself and sends it along.
    ///
    /// One answer per browser is not enough: two profiles report in turn, the
    /// answer flips with every heartbeat, and the profile that leaves the gap
    /// is never held to it.
    ///
    /// Empty until an extension reports. One from before this never does, and
    /// stays trusted as it was, so an app update cannot close a browser whose
    /// store extension has not updated yet.
    private_windows: HashMap<String, (Duration, bool)>,
}

/// A browser has a handful of profiles. More ids than this is something else
/// talking to the port, and it does not get to grow the map without end.
const MAX_PROFILES: usize = 16;

impl BrowserHeartbeat {
    fn new(now: Duration) -> Self {
        Self {
            last_seen: now,
            private_windows: HashMap::new(),
        }
    }

    /// Note a check-in. `None` is a rules poll, which says nothing about
    /// private windows and keeps the last real answers.
    fn record(&mut self, report: Option<(&str, bool)>, now: Duration) {
        self.last_seen = now;
        let Some((profile, allowed)) = report else {
            return;
        };
        if let Some(last) = self.private_windows.get_mut(profile) {
            *last = (now, allowed);
            return;
        }
        if self.private_windows.len() >= MAX_PROFILES {
            let stalest = self
                .private_windows
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(id, _)| id.clone());
            if let Some(id) = stalest {
                self.private_windows.remove(&id);
            }
        }
        self.private_windows
            .insert(profile.to_string(), (now, allowed));
    }

    fn is_recent(&self, now: Duration, within: Duration) -> bool {
        now.saturating_sub(self.last_seen) < within
    }

    /// Only a profile that said, within `within`, that it cannot see private
    /// windows leaves a gap. One that has gone quiet drops out.
    fn covers_private_windows(&self, now: Duration, within: Duration) -> bool {
        !self
            .private_windows
            .values()
            .any(|(at, allowed)| !allowed && now.saturating_sub(*at) < within)
    }
}

/// `true` or `false` and nothing else. Unknown is not "no": a stray value must
/// not get a browser closed.
fn parse_flag(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Tracks last-seen time and incognito coverage for each browser's extension.
/// Updated when the extension sends an API request with the `X-Focuser-Browser` header,
/// or hits the dedicated `/api/heartbeat` endpoint.
static CONNECTED_BROWSERS: Mutex<Option<HashMap<BrowserType, BrowserHeartbeat>>> = Mutex::new(None);

/// Server-side dedup window for blocked reports.
/// Prevents double-counting from:
/// - Multi-tab: multiple tabs of the same site reporting nearly simultaneously
/// - Browser navigation events: onCommitted + onCompleted for the same URL
/// - Service worker restarts: extension's local dedup state lost
/// - Chrome retrying failed loads
static RECENT_REPORTS: Mutex<Option<RecentReports>> = Mutex::new(None);
const REPORT_WINDOW: Duration = Duration::from_secs(3);

#[derive(Default)]
struct RecentReports {
    last_cleanup: Option<Instant>,
    seen: HashMap<String, Instant>,
}

impl RecentReports {
    fn record(&mut self, key: &str, now: Instant) -> bool {
        // Expiry is checked on every lookup. Sweep unrelated keys only once
        // per window, including when the next report follows an idle spell.
        if self
            .last_cleanup
            .is_none_or(|at| now.duration_since(at) >= REPORT_WINDOW)
        {
            self.seen
                .retain(|_, at| now.duration_since(*at) < REPORT_WINDOW);
            self.last_cleanup = Some(now);
        }
        if let Some(last) = self.seen.get_mut(key) {
            if now.duration_since(*last) < REPORT_WINDOW {
                return false;
            }
            *last = now;
        } else {
            self.seen.insert(key.to_owned(), now);
        }
        true
    }
}

fn should_record_blocked(tracking_key: &str) -> bool {
    let now = Instant::now();
    RECENT_REPORTS
        .lock()
        .unwrap()
        .get_or_insert_with(RecentReports::default)
        .record(tracking_key, now)
}

/// Record that a browser's extension was seen (called from API request handler).
///
/// `incognito_allowed` is `None` for the frequent header-based ping, which
/// carries no such information — only the dedicated heartbeat endpoint
/// reports it, and a bare rules poll must not erase the last real answer.
fn record_extension_heartbeat(browser: BrowserType, private_windows: Option<(&str, bool)>) {
    debug!(?browser, "Extension heartbeat recorded");
    let mut guard = CONNECTED_BROWSERS.lock().unwrap();
    let now = connection_time();
    guard
        .get_or_insert_with(HashMap::new)
        .entry(browser)
        .or_insert_with(|| BrowserHeartbeat::new(now))
        .record(private_windows, now);
}

/// The browser an extension says it runs in.
fn browser_type_named(name: &str) -> Option<BrowserType> {
    use BrowserType::*;
    [
        ("chrome", Chrome),
        ("firefox", Firefox),
        ("edge", Edge),
        ("brave", Brave),
        ("opera", Opera),
    ]
    .into_iter()
    .find_map(|(key, browser)| key.eq_ignore_ascii_case(name).then_some(browser))
}

/// Check-ins age during sleep and hibernation, independently of wall time.
fn connection_time() -> Duration {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetTickCount64;
        // SAFETY: This parameterless Windows query reads boot-relative time.
        Duration::from_millis(unsafe { GetTickCount64() })
    }
    #[cfg(not(windows))]
    {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        START.get_or_init(Instant::now).elapsed()
    }
}

/// Get the set of browsers whose extension was seen within the timeout,
/// regardless of incognito coverage.
///
/// Used for "is the extension doing the blocking, or do we need the hosts
/// file" — the extension still enforces normal windows fine either way.
/// For "is it safe to leave this browser running", see
/// [`get_safely_connected_browsers`].
pub fn get_connected_browsers(timeout_secs: u64) -> std::collections::HashSet<BrowserType> {
    connected_browsers_matching(timeout_secs, |_, _, _| true)
}

/// Hosts fallback only needs to know whether any heartbeat is fresh.
pub(crate) fn any_connected_browser(timeout_secs: u64) -> bool {
    let guard = CONNECTED_BROWSERS.lock().unwrap();
    let now = connection_time();
    let cutoff = Duration::from_secs(timeout_secs);
    guard
        .as_ref()
        .is_some_and(|map| map.values().any(|hb| hb.is_recent(now, cutoff)))
}

/// Get the set of browsers whose extension was seen within the timeout and
/// has not reported that "Allow in Incognito" is off.
///
/// This is the set that matters for browser enforcement: a browser missing
/// from here is one where a private window could be open with nothing
/// blocking it, which is exactly what enforcement exists to catch. An
/// extension too old to report is given the benefit of the doubt.
pub fn get_safely_connected_browsers(timeout_secs: u64) -> std::collections::HashSet<BrowserType> {
    connected_browsers_matching(timeout_secs, BrowserHeartbeat::covers_private_windows)
}

/// Recheck immediately before closing using the same freshness cutoff.
pub fn is_safely_connected(browser: &BrowserType) -> bool {
    let guard = CONNECTED_BROWSERS.lock().unwrap();
    let now = connection_time();
    let cutoff = Duration::from_secs(crate::EXTENSION_SEEN_SECS);
    guard
        .as_ref()
        .and_then(|map| map.get(browser))
        .is_some_and(|hb| hb.is_recent(now, cutoff) && hb.covers_private_windows(now, cutoff))
}

/// The browser opened the address the extension left for its removal.
///
/// Forget the browser, so the hosts file and the grace period start now
/// instead of after two quiet minutes. Only an id the extension sent before
/// counts: any web page can open this address, and none knows that id.
///
/// ponytail: forgets the whole browser, so with two profiles the one that
/// still has the extension covers the browser again at its next check-in.
fn forget_removed_extension(browser_name: &str, profile: &str) {
    let Some(browser_type) = browser_type_named(browser_name) else {
        return;
    };
    let mut guard = CONNECTED_BROWSERS.lock().unwrap();
    let Some(map) = guard.as_mut() else {
        return;
    };
    let known = map
        .get(&browser_type)
        .is_some_and(|hb| !profile.is_empty() && hb.private_windows.contains_key(profile));
    if known {
        map.remove(&browser_type);
        info!(browser = browser_name, "Extension removed from the browser");
    }
}

fn connected_browsers_matching(
    timeout_secs: u64,
    predicate: impl Fn(&BrowserHeartbeat, Duration, Duration) -> bool,
) -> std::collections::HashSet<BrowserType> {
    let cutoff = Duration::from_secs(timeout_secs);
    let guard = CONNECTED_BROWSERS.lock().unwrap();
    let now = connection_time();

    match guard.as_ref() {
        Some(map) => map
            .iter()
            .filter(|(_, hb)| hb.is_recent(now, cutoff) && predicate(hb, now, cutoff))
            .map(|(bt, _)| bt.clone())
            .collect(),
        None => std::collections::HashSet::new(),
    }
}

/// Bring the window up with a prompt about a browser.
pub fn prompt_about_browser(prompt: BrowserPrompt) {
    if let Ok(mut guard) = BROWSER_PROMPT.lock() {
        *guard = Some(prompt);
    }
    EXTENSION_PROMPT_REQUESTED.store(true, Ordering::Relaxed);
    #[cfg(all(windows, not(feature = "desktop")))]
    crate::platform::tray::notify();
}

/// Take the waiting prompt (resets it).
pub fn take_browser_prompt() -> Option<BrowserPrompt> {
    BROWSER_PROMPT.lock().ok()?.take()
}

mod http_wire;

pub(crate) const API_PORT: u16 = 17549;

/// Start the API server. Runs forever — call from a spawned thread.
#[cfg(feature = "desktop")]
pub fn run_api_server(state: Arc<AppState>) {
    let listener = match TcpListener::bind(format!("127.0.0.1:{API_PORT}")) {
        Ok(l) => l,
        Err(e) => {
            error!(error = %e, port = API_PORT, "Cannot start extension API server");
            return;
        }
    };
    info!(port = API_PORT, "Extension API server listening");
    if let Err(error) = serve(listener, state) {
        error!(%error, port = API_PORT, "Extension API server stopped");
    }
}

/// Serve on an already-bound listener.
///
/// Split out so tests can bind an ephemeral port and drive the real endpoints
/// over real HTTP — the extension's half of the contract is otherwise only
/// exercised by installing the extension and watching.
const MAX_ACTIVE_REQUESTS: usize = 64;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

struct RequestSlot(Arc<AtomicUsize>);

impl RequestSlot {
    fn reserve(active: &Arc<AtomicUsize>) -> Option<Self> {
        // The listener reserves from its single accept thread. Requests only
        // release slots, so a rejected reservation cannot start a handler.
        if active.fetch_add(1, Ordering::Relaxed) >= MAX_ACTIVE_REQUESTS {
            active.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        Some(Self(Arc::clone(active)))
    }
}

impl Drop for RequestSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct RequestReader<'a> {
    stream: &'a std::net::TcpStream,
    deadline: Instant,
}

impl Read for RequestReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(bytes)
    }
}

pub fn serve(listener: TcpListener, state: Arc<AppState>) -> io::Result<()> {
    let port = listener.local_addr()?.port();
    let cache = Arc::new(RulesCache::default());
    let active = Arc::new(AtomicUsize::new(0));
    accept_connections(
        || {
            let (stream, _) = listener.accept()?;
            let Some(slot) = RequestSlot::reserve(&active) else {
                return Ok(());
            };
            let cache = Arc::clone(&cache);
            let state = Arc::clone(&state);
            let deadline = Instant::now() + REQUEST_TIMEOUT;
            std::thread::Builder::new().spawn(move || {
                let _slot = slot;
                handle_request(stream, &state, &cache, deadline, port);
            })?;
            Ok(())
        },
        || std::thread::sleep(std::time::Duration::from_millis(100)),
    )
}

fn accept_connections(
    mut accept: impl FnMut() -> io::Result<()>,
    mut pause: impl FnMut(),
) -> io::Result<()> {
    let mut consecutive_errors = 0;
    loop {
        match accept() {
            Ok(()) => consecutive_errors = 0,
            Err(error) => {
                consecutive_errors += 1;
                if consecutive_errors == 3 {
                    return Err(error);
                }
                debug!(%error, "Retrying the extension API listener");
                pause();
            }
        }
    }
}

fn handle_request(
    mut stream: std::net::TcpStream,
    state: &AppState,
    cache: &RulesCache,
    deadline: Instant,
    port: u16,
) {
    let mut reader = BufReader::new(RequestReader {
        stream: &stream,
        deadline,
    });
    let Some(head) = http_wire::read_head(&mut reader) else {
        return;
    };
    let (method, path) = head.method_and_path();
    let origin = head.origin.as_deref();
    let legacy_navigation =
        method == "GET" && (path == "/api/show" || path.starts_with("/api/extension-removed?"));
    if stream.set_write_timeout(Some(REQUEST_TIMEOUT)).is_err() {
        return;
    }
    use http_wire::FetchMode;
    if origin.is_some_and(|origin| !extension_origin(origin))
        || !head.accepts_port(port)
        || head.fetch_mode == Some(FetchMode::NoCors)
        || (!legacy_navigation && head.fetch_mode == Some(FetchMode::Navigate))
    {
        let _ = http_wire::write_response(
            &mut stream,
            "403 Forbidden",
            "",
            r#"{"error":"request origin not permitted"}"#,
        );
        return;
    }
    let Ok(body) = http_wire::read_body(&mut reader, head.content_length) else {
        return;
    };
    let rules_poll = method == "GET" && path == "/api/rules";
    let browser = if rules_poll {
        head.focuser_browser.as_deref().and_then(browser_type_named)
    } else {
        None
    };

    // Keep legacy show requests working. Only the extensions' JSON POST
    // can offer a suggestion. Ordinary webpages cannot trigger that offer.
    if method == "POST" && path == "/api/show" && head.json_request {
        state.request_website_override_offer();
    }
    let mut extra = String::new();
    let rules;
    let other;
    let (status, response_body) = if rules_poll {
        rules = api_rules(
            state,
            cache,
            browser.is_some(),
            focuser_common::blocking_time::local_now,
        );
        let tag = &rules.tag;
        extra = format!("ETag: {tag}\r\nCache-Control: no-cache\r\n");
        if head.if_none_match.as_deref() == Some(tag.as_str()) {
            ("304 Not Modified", "")
        } else {
            ("200 OK", rules.body.as_str())
        }
    } else if method == "POST" && path != "/api/show" && !head.json_request {
        ("415 Unsupported Media Type", r#"{"error":"expected JSON"}"#)
    } else {
        let status;
        (status, other) = route(method, path, &body, state);
        if status.starts_with("302") {
            extra = format!("Location: {other}\r\n");
            (status, "")
        } else {
            (status, other.as_str())
        }
    };
    if let Some(origin) = origin {
        use std::fmt::Write;

        let _ = write!(
            extra,
            "Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n"
        );
        if method == "OPTIONS" {
            extra.push_str(
                "Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
                 Access-Control-Allow-Headers: Content-Type, X-Focuser-Browser, If-None-Match\r\n",
            );
        }
    }
    if http_wire::write_response(&mut stream, status, &extra, response_body).is_ok()
        && let Some(browser) = browser
    {
        record_extension_heartbeat(browser, None);
    }
}

fn extension_origin(origin: &str) -> bool {
    // Chromium's store ID and the existing native messaging registration ID
    // are stable. Firefox sends a per-installation UUID as its origin.
    matches!(
        origin,
        "chrome-extension://jpnhbpbcmagoonmaleppldmcnaibkbmj"
            | "chrome-extension://kdkmjbjegdcjdlbciifigfkifookbppg"
    ) || origin
        .strip_prefix("moz-extension://")
        .is_some_and(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok())
}

/// A tag for a response body. The same body always gets the same tag.
fn content_tag(body: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

fn route(method: &str, path: &str, body: &str, state: &AppState) -> (&'static str, String) {
    // Handle CORS preflight
    if method == "OPTIONS" {
        return ("204 No Content", String::new());
    }

    match (method, path) {
        ("GET", "/api/status") => api_status(state),
        ("GET", "/api/lists") => api_lists(state),
        ("POST", "/api/add-site") => api_add_site(body, state),
        ("POST", "/api/remove-site") => api_remove_site(body, state),
        ("POST", "/api/toggle-list") => api_toggle_list(body, state),
        ("POST", "/api/blocked") => api_report_blocked(body, state),
        ("POST", "/api/allowance-tick") => api_allowance_tick(body, state),
        ("GET", "/api/allowance-blocked") => api_allowance_blocked(state),
        ("GET", "/api/pomodoro") => api_pomodoro_status(state),
        ("GET", "/api/allowances") => api_allowances_list(state),
        ("GET", "/api/show") => {
            #[cfg(all(windows, not(feature = "desktop")))]
            crate::platform::tray::request_websites();
            #[cfg(not(all(windows, not(feature = "desktop"))))]
            request_show();
            ("200 OK", r#"{"ok":true}"#.into())
        }
        ("POST", "/api/show") => {
            request_show();
            ("200 OK", r#"{"ok":true}"#.into())
        }
        ("GET", _) if path.starts_with("/api/site-status?") => {
            api_site_status(path.split_once('?').map(|(_, q)| q).unwrap_or(""), state)
        }
        ("GET", _) if path.starts_with("/api/check?") => api_check_domain(path, state),
        ("GET", _) if path.starts_with("/api/blocked-count?") => api_blocked_count(path, state),
        ("GET", _) if path.starts_with("/api/heartbeat?") => {
            // Dedicated heartbeat endpoint — browser identified via URL, not headers
            let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
            let browser = query_param(query, "browser").unwrap_or("");
            let allowed = query_param(query, "incognito_allowed").and_then(parse_flag);
            let profile = query_param(query, "profile").unwrap_or("");
            if let Some(browser) = browser_type_named(browser) {
                record_extension_heartbeat(browser, allowed.map(|allowed| (profile, allowed)));
            }
            ("200 OK", r#"{"ok":true}"#.into())
        }
        ("GET", _) if path.starts_with("/api/extension-removed?") => {
            let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
            let browser = query_param(query, "browser").unwrap_or("");
            forget_removed_extension(browser, query_param(query, "profile").unwrap_or(""));
            let store = match browser_type_named(browser) {
                Some(BrowserType::Firefox) => focuser_common::browser::FIREFOX_STORE_URL,
                _ => focuser_common::browser::CHROME_STORE_URL,
            };
            // The browser shows this in a new tab. Send it on to the store.
            ("302 Found", store.into())
        }
        _ => ("404 Not Found", r#"{"error":"not found"}"#.into()),
    }
}

fn api_status(state: &AppState) -> (&'static str, String) {
    let eng = state.engine.lock().unwrap();
    let lists = eng.block_lists();
    let active_count = lists.iter().filter(|l| l.enabled).count();
    let total_sites: usize = lists
        .iter()
        .filter(|l| l.enabled)
        .map(|l| l.websites.len())
        .sum();
    let total_apps: usize = lists
        .iter()
        .filter(|l| l.enabled)
        .map(|l| l.applications.len())
        .sum();
    let blocked_today = eng.db().get_total_blocked_today().unwrap_or(0);

    let json = serde_json::json!({
        "running": true,
        "active_lists": active_count,
        "blocked_sites": total_sites,
        "blocked_apps": total_apps,
        "blocked_today": blocked_today,
    });
    ("200 OK", json.to_string())
}

fn api_lists(state: &AppState) -> (&'static str, String) {
    let eng = state.engine.lock().unwrap();
    let lists: Vec<serde_json::Value> = eng
        .block_lists()
        .iter()
        .map(|l| {
            serde_json::json!({
                "id": l.id.to_string(),
                "name": l.name,
                "enabled": l.enabled,
                "website_count": l.websites.len(),
                "app_count": l.applications.len(),
            })
        })
        .collect();
    ("200 OK", serde_json::to_string(&lists).unwrap_or_default())
}

struct RulesResponse {
    body: String,
    tag: String,
}

// One entry per listener, shared across profiles. Neither the validator nor
// any other client-provided string is retained.
type RulesCache = Mutex<Option<(ExtensionRuleInputs, Arc<RulesResponse>)>>;

fn api_rules(
    state: &AppState,
    cache: &RulesCache,
    polling_browser: bool,
    clock: impl FnOnce() -> chrono::DateTime<chrono::Local>,
) -> Arc<RulesResponse> {
    let mut eng = state.engine.lock().unwrap();
    let result: focuser_common::error::Result<_> = (|| {
        eng.refresh()?;
        let mut inputs = eng.browser_rule_inputs_at(
            clock(),
            polling_browser || !state.connected_browsers().is_empty(),
        )?;
        // Only an effective lock needs the extensions-page setting.
        if inputs.locked {
            inputs.locked = guards_extensions_page(eng.db());
        }
        let mut entry = cache.lock().unwrap();
        if let Some((previous, response)) = &*entry
            && previous == &inputs
        {
            return Ok(Arc::clone(response));
        }
        let response = rules_response(&eng, inputs.browser_rules()?);
        *entry = Some((inputs, Arc::clone(&response)));
        Ok(response)
    })();
    result.unwrap_or_else(|error| {
        // Never replay a cached grant on a failed read.
        tracing::warn!(%error, "Could not load browser rule inputs");
        let allowed = state.allowance_exempt_domains(&eng);
        let spent = spent_domains(state, &eng);
        let mut rules = eng.compile_extension_rules_with_allowances(&allowed, &spent);
        rules.locked &= guards_extensions_page(eng.db());
        rules_response(&eng, rules)
    })
}

fn rules_response(eng: &focuser_core::BlockEngine, rules: ExtensionRuleSet) -> Arc<RulesResponse> {
    let mut domain_categories: HashMap<String, String> = HashMap::new();
    for list in eng.block_lists().iter().filter(|l| l.enabled) {
        let category = normalize_category(&list.name);
        for rule in &list.websites {
            if let focuser_common::types::WebsiteMatchType::Domain(ref d) = rule.match_type {
                domain_categories.insert(canonical_host(d), category.clone());
            }
        }
    }

    let mut response = serde_json::to_value(&rules).unwrap_or_default();
    if let Some(obj) = response.as_object_mut() {
        obj.insert(
            "domain_categories".to_string(),
            serde_json::to_value(&domain_categories).unwrap_or_default(),
        );
    }

    let body = response.to_string();
    Arc::new(RulesResponse {
        tag: content_tag(&body),
        body,
    })
}

fn guards_extensions_page(db: &focuser_core::db::Database) -> bool {
    db.get_setting_or_default(focuser_app::execute::SETTING_GUARD_EXTENSIONS_PAGE, "true")
        .map_or(true, |v| v != "false")
}

fn normalize_category(list_name: &str) -> String {
    let name = list_name.to_lowercase();
    for (keyword, category) in [
        ("porn", "adult"),
        ("adult", "adult"),
        ("nsfw", "adult"),
        ("xxx", "adult"),
        ("social", "social_media"),
        ("instagram", "social_media"),
        ("facebook", "social_media"),
        ("twitter", "social_media"),
        ("tiktok", "social_media"),
        ("video", "video"),
        ("stream", "video"),
        ("youtube", "video"),
        ("netflix", "video"),
        ("entertain", "video"),
        ("dating", "dating"),
        ("tinder", "dating"),
        ("bumble", "dating"),
        ("gaming", "gaming"),
        ("game", "gaming"),
        ("steam", "gaming"),
        ("news", "news"),
        ("reddit", "news"),
        ("forum", "news"),
        ("shop", "shopping"),
        ("amazon", "shopping"),
        ("ebay", "shopping"),
        ("gambling", "gambling"),
        ("betting", "gambling"),
        ("casino", "gambling"),
    ] {
        if name.contains(keyword) {
            return category.to_string();
        }
    }
    "default".to_string()
}

fn api_check_domain(path: &str, state: &AppState) -> (&'static str, String) {
    let domain = path
        .split("domain=")
        .nth(1)
        .unwrap_or("")
        .split('&')
        .next()
        .unwrap_or("");

    let eng = state.engine.lock().unwrap();
    let exemptions = state.allowance_exempt_domains(&eng);
    let blocked = if any_host_matches(&exemptions, domain) && !eng.scheduled_block_on_domain(domain)
    {
        false
    } else {
        eng.check_domain(domain).is_some() || any_host_matches(spent_domains(state, &eng), domain)
    };
    let json = serde_json::json!({ "domain": domain, "blocked": blocked });
    ("200 OK", json.to_string())
}

fn api_add_site(body: &str, state: &AppState) -> (&'static str, String) {
    let parsed: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let list_id = parsed["list_id"].as_str().unwrap_or("");
    let domain = parsed["domain"].as_str().unwrap_or("");
    let rule_type = parsed["rule_type"].as_str().unwrap_or("domain");

    if list_id.is_empty() || domain.is_empty() {
        return (
            "400 Bad Request",
            r#"{"error":"list_id and domain required"}"#.into(),
        );
    }

    let uuid = match uuid::Uuid::parse_str(list_id) {
        Ok(u) => u,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let mut eng = state.engine.lock().unwrap();
    // No lock check: a new site only blocks more, so a locked list takes one.
    let mut list = match eng.db().get_block_list(uuid) {
        Ok(l) => l,
        Err(e) => return ("404 Not Found", format!(r#"{{"error":"{}"}}"#, e)),
    };

    use focuser_common::types::WebsiteRule;
    let rule = match rule_type {
        "keyword" => WebsiteRule::keyword(domain),
        "wildcard" => WebsiteRule::wildcard(domain),
        "url_path" => WebsiteRule::url_path(domain),
        _ => WebsiteRule::domain(domain),
    };

    // Adding the same site twice used to create a second identical rule, which
    // is invisible in the popup and has to be deleted twice in the app.
    let already = list
        .websites
        .iter()
        .any(|existing| existing.match_type == rule.match_type);
    if already {
        return (
            "200 OK",
            serde_json::json!({ "ok": true, "added": 0, "duplicate": true }).to_string(),
        );
    }

    list.websites.push(rule);
    list.updated_at = chrono::Utc::now();

    if let Err(e) = eng.db().update_block_list(&list) {
        return (
            "500 Internal Server Error",
            format!(r#"{{"error":"{}"}}"#, e),
        );
    }
    let _ = eng.refresh();
    state.sync_hosts(&eng);

    (
        "200 OK",
        serde_json::json!({ "ok": true, "added": 1, "duplicate": false }).to_string(),
    )
}

fn api_remove_site(body: &str, state: &AppState) -> (&'static str, String) {
    let parsed: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let list_id = parsed["list_id"].as_str().unwrap_or("");
    let rule_id = parsed["rule_id"].as_str().unwrap_or("");
    let domain = parsed["domain"].as_str().unwrap_or("");

    // Support removal by rule_id OR by domain name
    if list_id.is_empty() || (rule_id.is_empty() && domain.is_empty()) {
        return (
            "400 Bad Request",
            r#"{"error":"list_id and (rule_id or domain) required"}"#.into(),
        );
    }

    let uuid = match uuid::Uuid::parse_str(list_id) {
        Ok(u) => u,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let mut eng = state.engine.lock().unwrap();
    let mut list = match eng.db().get_block_list(uuid) {
        Ok(l) => l,
        Err(e) => return ("404 Not Found", format!(r#"{{"error":"{}"}}"#, e)),
    };
    if list.is_modification_protected() || eng.is_block_list_protected(uuid) {
        return (
            "403 Forbidden",
            serde_json::json!({"error": "protected"}).to_string(),
        );
    }

    let before = list.websites.len();
    let mut left_behind = 0usize;

    if !rule_id.is_empty() {
        list.websites.retain(|r| r.id.to_string() != rule_id);
    } else if !domain.is_empty() {
        let domain_lower = domain.to_lowercase();
        list.websites.retain(|rule| {
            if !rule.matches_domain(&domain_lower) {
                return true;
            }
            // Only rules that are *about* this host go. A keyword like "tube"
            // matches youtube.com but belongs to the user's wider intent, so it
            // is reported back instead of being deleted behind their back.
            match rule.match_type {
                WebsiteMatchType::Domain(_) | WebsiteMatchType::Wildcard(_) => false,
                _ => {
                    left_behind += 1;
                    true
                }
            }
        });
    }

    let removed = before - list.websites.len();
    list.updated_at = chrono::Utc::now();

    if let Err(e) = eng.db().update_block_list(&list) {
        return (
            "500 Internal Server Error",
            format!(r#"{{"error":"{}"}}"#, e),
        );
    }
    let _ = eng.refresh();
    state.sync_hosts(&eng);

    // `removed` matters: removing nothing used to answer "ok" exactly like a
    // real removal, so the popup reported success while the site stayed blocked.
    (
        "200 OK",
        serde_json::json!({ "ok": true, "removed": removed, "left_behind": left_behind })
            .to_string(),
    )
}

/// Which lists hold a rule for this host, so a caller can say where a site is
/// blocked rather than making the user guess.
fn api_site_status(query: &str, state: &AppState) -> (&'static str, String) {
    let domain = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("domain="))
        .map(|raw| percent_decode(raw).to_lowercase())
        .unwrap_or_default();

    if domain.is_empty() {
        return ("400 Bad Request", r#"{"error":"domain required"}"#.into());
    }

    let eng = state.engine.lock().unwrap();
    let lists: Vec<serde_json::Value> = eng
        .block_lists()
        .iter()
        .filter_map(|list| {
            // Rule presence, not `should_block_domain`: a disabled list still
            // holds the site, and that is what the caller needs to act on.
            let matched = list
                .websites
                .iter()
                .find(|rule| rule.enabled && rule.matches_domain(&domain))?;
            Some(serde_json::json!({
                "id": list.id.to_string(),
                "name": list.name,
                "enabled": list.enabled,
                "rule_kind": match matched.match_type {
                    WebsiteMatchType::Domain(_) => "domain",
                    WebsiteMatchType::Wildcard(_) => "wildcard",
                    WebsiteMatchType::Keyword(_) => "keyword",
                    WebsiteMatchType::UrlPath(_) => "url_path",
                    WebsiteMatchType::EntireInternet => "everything",
                },
            }))
        })
        .collect();

    let blocked = eng.check_domain(&domain).is_some();
    (
        "200 OK",
        serde_json::json!({ "domain": domain, "blocked": blocked, "lists": lists }).to_string(),
    )
}

fn api_report_blocked(body: &str, state: &AppState) -> (&'static str, String) {
    let parsed: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let domain = parsed["domain"].as_str().unwrap_or("");
    if domain.is_empty() {
        return ("400 Bad Request", r#"{"error":"domain required"}"#.into());
    }

    state.note_website_block(domain);
    let tracking_key = parsed["tracking_key"].as_str().unwrap_or(domain);

    // Server-side dedup: only record if this exact tracking_key wasn't recorded
    // within REPORT_WINDOW. This handles multi-tab,
    // navigation redirects, service worker restarts, and duplicate event sources.
    let recorded = should_record_blocked(tracking_key);

    let eng = state.engine.lock().unwrap();

    if recorded {
        let _ = eng.record_blocked(domain);
        if tracking_key != domain {
            let _ = eng.db().record_blocked_attempt(tracking_key);
        }
    }

    // Always return the current count (whether or not we just incremented).
    let count = if tracking_key != domain {
        eng.db().get_blocked_count_today(tracking_key).unwrap_or(0)
    } else {
        eng.db().get_blocked_count_today(domain).unwrap_or(0)
    };

    let json = serde_json::json!({ "ok": true, "count": count, "recorded": recorded });
    ("200 OK", json.to_string())
}

fn api_blocked_count(path: &str, state: &AppState) -> (&'static str, String) {
    let key = path
        .split("key=")
        .nth(1)
        .unwrap_or("")
        .split('&')
        .next()
        .unwrap_or("");
    let decoded = percent_decode(key);
    let eng = state.engine.lock().unwrap();
    let count = eng.db().get_blocked_count_today(&decoded).unwrap_or(0);
    let json = serde_json::json!({ "key": decoded, "count": count });
    ("200 OK", json.to_string())
}

/// Pull one `key=value` pair out of a query string, unescaped only in the
/// sense of stopping at `&` — callers that need percent-decoding still do
/// that themselves, matching every other query-parsing site in this file.
fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix(key).and_then(|v| v.strip_prefix('=')) {
            return Some(value);
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(h) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(h, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn api_toggle_list(body: &str, state: &AppState) -> (&'static str, String) {
    let parsed: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let list_id = parsed["list_id"].as_str().unwrap_or("");
    let enabled = parsed["enabled"].as_bool().unwrap_or(true);

    let uuid = match uuid::Uuid::parse_str(list_id) {
        Ok(u) => u,
        Err(e) => return ("400 Bad Request", format!(r#"{{"error":"{}"}}"#, e)),
    };

    let mut eng = state.engine.lock().unwrap();
    let mut list = match eng.db().get_block_list(uuid) {
        Ok(l) => l,
        Err(e) => return ("404 Not Found", format!(r#"{{"error":"{}"}}"#, e)),
    };
    if list.is_modification_protected() || eng.is_block_list_protected(uuid) {
        return (
            "403 Forbidden",
            serde_json::json!({"error": "protected"}).to_string(),
        );
    }

    list.enabled = enabled;
    list.updated_at = chrono::Utc::now();

    if let Err(e) = eng.db().update_block_list(&list) {
        return (
            "500 Internal Server Error",
            format!(r#"{{"error":"{}"}}"#, e),
        );
    }
    let _ = eng.refresh();
    state.sync_hosts(&eng);

    ("200 OK", r#"{"ok":true}"#.into())
}

fn api_allowance_tick(body: &str, state: &AppState) -> (&'static str, String) {
    let tick: focuser_common::allowance::AllowanceTick = match serde_json::from_str(body) {
        Ok(t) => t,
        Err(e) => {
            tracing::debug!(error = %e, body = %body, "bad allowance-tick payload");
            return ("400 Bad Request", format!(r#"{{"error":"{e}"}}"#));
        }
    };
    if tick.hostname.is_none() || tick.app_exe.is_some() {
        return (
            "400 Bad Request",
            r#"{"error":"expected a website allowance tick"}"#.into(),
        );
    }
    let eng = match state.engine.lock() {
        Ok(e) => e,
        Err(_) => return ("500 Internal Server Error", r#"{"error":"lock"}"#.into()),
    };
    #[cfg(all(windows, not(feature = "desktop")))]
    let tick = {
        let mut tick = tick;
        let requested = tick
            .increment_secs
            .unwrap_or(focuser_core::allowance::TICK_INCREMENT_SECS)
            .clamp(1, 120);
        let seconds = crate::platform::lifecycle::browser_usage_credit(requested);
        if seconds == 0 {
            return ("200 OK", r#"{"ok":true}"#.into());
        }
        tick.increment_secs = Some(seconds);
        tick
    };
    if let Err(e) = state.allowance_tracker.ingest_tick(eng.db(), &tick) {
        tracing::warn!(error = %e, "allowance-tick ingest failed");
        return ("500 Internal Server Error", format!(r#"{{"error":"{e}"}}"#));
    }
    tracing::debug!(
        host = ?tick.hostname,
        app = ?tick.app_exe,
        active = tick.active,
        inc = ?tick.increment_secs,
        "allowance tick ingested"
    );
    ("200 OK", r#"{"ok":true}"#.into())
}

/// Sites whose allowance is used up for today. A running shared allowance
/// takes over the ones it covers.
fn spent_domains(state: &AppState, eng: &focuser_core::BlockEngine) -> Vec<String> {
    state
        .allowance_tracker
        .blocked_domains(eng.db())
        .into_iter()
        .filter(|d| !eng.shared_covers_domain(d))
        .collect()
}

fn api_allowance_blocked(state: &AppState) -> (&'static str, String) {
    let eng = state.engine.lock().unwrap();
    let domains = spent_domains(state, &eng);
    let apps: Vec<_> = state
        .allowance_tracker
        .blocked_apps(eng.db())
        .into_iter()
        .filter(|a| !eng.shared_covers_app(a))
        .collect();
    let json = serde_json::json!({ "domains": domains, "apps": apps });
    ("200 OK", json.to_string())
}

fn api_pomodoro_status(state: &AppState) -> (&'static str, String) {
    let eng = match state.engine.lock() {
        Ok(e) => e,
        Err(_) => return ("500 Internal Server Error", r#"{"error":"lock"}"#.into()),
    };
    match focuser_core::pomodoro::build_status(eng.db()) {
        Ok(Some(s)) => (
            "200 OK",
            serde_json::to_string(&s).unwrap_or_else(|_| "null".into()),
        ),
        Ok(None) => ("200 OK", "null".into()),
        Err(e) => ("500 Internal Server Error", format!(r#"{{"error":"{e}"}}"#)),
    }
}

fn api_allowances_list(state: &AppState) -> (&'static str, String) {
    let eng = match state.engine.lock() {
        Ok(e) => e,
        Err(_) => return ("500 Internal Server Error", r#"{"error":"lock"}"#.into()),
    };
    match eng.db().allowance_statuses_with_shared() {
        Ok(list) => (
            "200 OK",
            serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()),
        ),
        Err(e) => ("500 Internal Server Error", format!(r#"{{"error":"{e}"}}"#)),
    }
}

#[cfg(test)]
mod tests {
    //! Drives the real extension endpoints over real HTTP.
    //!
    //! This is the half of the allowance feature that used to be verifiable
    //! only by installing the extension and watching a number fail to move.
    //! The requests below are byte-for-byte what `background.js` sends.

    use std::io::{Read, Write};
    use std::sync::Arc;

    use focuser_app::AppContext;
    use focuser_common::allowance::AllowanceMatch;
    use focuser_common::types::{BlockList, ExceptionRule, WebsiteRule};
    use focuser_core::{BlockEngine, Database};

    #[test]
    fn report_window_expires_per_key_even_between_sweeps() {
        let mut reports = super::RecentReports::default();
        let now = std::time::Instant::now();
        let second = std::time::Duration::from_secs(1);
        assert!(reports.record("a", now));
        assert!(reports.record("b", now + second));
        assert!(!reports.record("a", now + second * 2));
        assert!(reports.record("a", now + second * 3));
        assert!(!reports.record("b", now + second * 3));
        assert!(reports.record("b", now + second * 4));
        assert!(reports.record("c", now + second * 10));
        assert_eq!(reports.seen.len(), 1);
    }

    #[test]
    fn listener_reports_persistent_failure_after_bounded_retries() {
        use std::{cell::Cell, io};
        let failures = [true, true, false, true, true, true];
        let mut calls = 0;
        let pauses = Cell::new(0);
        let error = super::accept_connections(
            || {
                let failed = failures[calls];
                calls += 1;
                if failed {
                    Err(io::Error::other("simulated accept failure"))
                } else {
                    Ok(())
                }
            },
            || pauses.set(pauses.get() + 1),
        )
        .unwrap_err();
        assert_eq!(calls, failures.len());
        assert_eq!(pauses.get(), 4);
        assert_eq!(error.to_string(), "simulated accept failure");
    }

    #[test]
    fn request_slots_are_bounded_and_returned_on_disconnect() {
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut slots = (0..super::MAX_ACTIVE_REQUESTS)
            .map(|_| super::RequestSlot::reserve(&active).unwrap())
            .collect::<Vec<_>>();
        assert!(super::RequestSlot::reserve(&active).is_none());
        drop(slots.pop());
        assert!(super::RequestSlot::reserve(&active).is_some());
    }

    #[test]
    fn partial_or_unrelated_http_traffic_does_not_record_a_check_in() {
        use std::{
            net::{Shutdown, TcpStream},
            time::Duration,
        };
        let addr = start(ctx_with_extension(|_| {}));
        let seen = || super::get_connected_browsers(120).contains(&super::BrowserType::Edge);
        for incomplete in [
            "GET /api/rules HTTP/1.1\r\nX-Focuser-Browser: Edge\r\n",
            "GET /api/rules HTTP/1.1\r\nX-Focuser-Browser: Edge\r\nContent-Length: 2\r\n\r\n",
        ] {
            let mut stream = TcpStream::connect(&addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream.write_all(incomplete.as_bytes()).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            assert!(response.is_empty());
            assert!(!seen());
        }
        assert!(
            raw_request_with(&addr, "/api/status", "X-Focuser-Browser: Edge\r\n")
                .starts_with("HTTP/1.1 200")
        );
        assert!(!seen());
        assert!(
            raw_request_with(&addr, "/api/rules", "X-Focuser-Browser: Edge\r\n")
                .starts_with("HTTP/1.1 200")
        );
        assert!(seen());
    }

    /// A context that reports a connected extension, since that is the state
    /// any request to these endpoints implies.
    fn ctx_with_extension(setup: impl FnOnce(&Database)) -> Arc<AppContext> {
        struct Connected;
        impl focuser_app::SystemSync for Connected {
            fn sync_hosts(&self, _domains: &[String]) {}
            fn connected_browsers(&self) -> Vec<String> {
                vec!["Chrome".to_string()]
            }
        }

        let db = Database::open_in_memory().unwrap();
        setup(&db);
        let engine = BlockEngine::new(db).unwrap();
        Arc::new(AppContext::new(engine, Arc::new(Connected)))
    }

    /// Start the server on an ephemeral port and return its address.
    fn start(state: Arc<AppContext>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || super::serve(listener, state));
        addr
    }

    fn request(addr: &str, method: &str, path: &str, body: Option<&str>) -> String {
        request_from_origin(addr, method, path, body, None)
    }

    fn request_from_origin(
        addr: &str,
        method: &str,
        path: &str,
        body: Option<&str>,
        origin: Option<&str>,
    ) -> String {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let body = body.unwrap_or("");
        let origin = origin.map_or_else(String::new, |value| format!("Origin: {value}\r\n"));
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
             {origin}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();

        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or(response)
    }

    fn tick(addr: &str, hostname: &str, seconds: u32) -> String {
        // Exactly the payload background.js posts.
        let body = format!(
            r#"{{"hostname":"{hostname}","app_exe":null,"active":true,\
               "source":"extension-tick","increment_secs":{seconds}}}"#
        )
        .replace("\\\n               ", "");
        request(addr, "POST", "/api/allowance-tick", Some(&body))
    }

    fn used_secs(state: &AppContext) -> u32 {
        let eng = state.engine.lock().unwrap();
        let allowances = eng.db().list_allowances().unwrap();
        eng.db().get_allowance_used_today(allowances[0].id).unwrap()
    }

    #[test]
    fn browser_requests_require_a_loopback_host_and_permitted_origin() {
        let addr = start(ctx_with_extension(|_| {}));
        for (host, headers) in [
            ("example.test", ""),
            (&addr, "Origin: https://example.test\r\n"),
            (&addr, "Sec-Fetch-Mode: no-cors\r\n"),
        ] {
            let response = request_wire(&addr, "GET", "/api/rules", host, headers, "");
            assert!(response.starts_with("HTTP/1.1 403"));
            assert_eq!(header_value(&response, "access-control-allow-origin"), None);
        }

        for origin in [
            "chrome-extension://jpnhbpbcmagoonmaleppldmcnaibkbmj",
            "moz-extension://12345678-1234-4321-1234-123456789abc",
        ] {
            let headers = format!("Origin: {origin}\r\nSec-Fetch-Mode: cors\r\n");
            let response = request_wire(&addr, "GET", "/api/rules", &addr, &headers, "");
            assert!(response.starts_with("HTTP/1.1 200"));
            assert_eq!(
                header_value(&response, "access-control-allow-origin").as_deref(),
                Some(origin)
            );
            let response = request_wire(&addr, "OPTIONS", "/api/rules", &addr, &headers, "");
            assert!(response.starts_with("HTTP/1.1 204"));
            assert!(
                header_value(&response, "access-control-allow-headers")
                    .unwrap()
                    .contains("X-Focuser-Browser")
            );
        }
    }

    #[test]
    fn only_json_website_usage_is_accepted_from_the_extension() {
        let addr = start(ctx_with_extension(|_| {}));
        let path = "/api/allowance-tick";
        let response = request_wire(
            &addr,
            "POST",
            path,
            &addr,
            "Content-Type: text/plain\r\n",
            "{}",
        );
        assert!(response.starts_with("HTTP/1.1 415"));
        let response = request_wire(
            &addr,
            "POST",
            path,
            &addr,
            "Content-Type: application/json\r\n",
            r#"{"hostname":null,"app_exe":"fixture.exe","active":true,"source":"fixture"}"#,
        );
        assert!(response.starts_with("HTTP/1.1 400"));
        assert!(response.contains("expected a website allowance tick"));
    }

    #[test]
    fn official_extension_show_offers_recent_site_and_fetches_scoped_grant() {
        use focuser_common::extension::ExtensionRuleSet;
        use focuser_common::types::IntentionalOverride;
        use serde_json::json;

        let mut list = BlockList::new("Intentional");
        list.websites.push(WebsiteRule::domain("example.com"));
        let answer_hash = IntentionalOverride::hash_answer("Reason").unwrap();
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why open this?".into(),
            answer_hash: answer_hash.clone(),
        });
        let state = ctx_with_extension(|db| db.create_block_list(&list).unwrap());
        let addr = start(Arc::clone(&state));
        request(&addr, "GET", "/api/show", None);
        assert!(state.take_website_override_offer().unwrap().is_none());
        let origins = [
            "chrome-extension://jpnhbpbcmagoonmaleppldmcnaibkbmj",
            "moz-extension://12345678-1234-4321-1234-123456789abc",
        ];
        for origin in origins {
            request_from_origin(&addr, "POST", "/api/show", Some("{}"), Some(origin));
            assert_eq!(state.take_website_override_offer().unwrap(), Some(vec![]));
        }
        request(
            &addr,
            "POST",
            "/api/blocked",
            Some(r#"{"domain":"www.example.com","tracking_key":"example.com"}"#),
        );
        assert!(state.take_website_override_offer().unwrap().is_none());
        request_from_origin(
            &addr,
            "POST",
            "/api/show",
            Some("{}"),
            Some("https://example.com"),
        );
        assert!(state.take_website_override_offer().unwrap().is_none());
        for origin in origins {
            let reply = request_from_origin(&addr, "POST", "/api/show", Some("{}"), Some(origin));
            assert_eq!(reply, r#"{"ok":true}"#);
            assert_eq!(
                state.take_website_override_offer().unwrap().unwrap(),
                ["example.com"]
            );
            assert!(state.take_website_override_offer().unwrap().is_none());
        }

        let url = "https://example.com/watch";
        let action = |body| {
            state
                .website_override(serde_json::from_value(body).unwrap())
                .unwrap()
        };
        let focuser_core::intentional_override::OverrideReply::Verified { ticket } =
            action(json!({"action":"answer","url":url,"list_id":list.id,"answer":"rEaSoN"}))
        else {
            panic!("expected a ticket");
        };
        assert!(matches!(
            action(
                json!({"action":"grant","url":url,"list_id":list.id,"ticket":ticket,"minutes":"1"})
            ),
            focuser_core::intentional_override::OverrideReply::Granted
        ));
        let wire = request(&addr, "GET", "/api/rules", None);
        assert!(!wire.contains(&answer_hash));
        assert!(!wire.contains("Why open this?"));
        assert!(!wire.contains("intentional_override"));
        let legacy: ExtensionRuleSet = serde_json::from_str(&wire).unwrap();
        assert!(
            legacy
                .blocked_domains
                .iter()
                .any(|host| host == "example.com")
        );
        assert!(legacy.allowed_domains.is_empty());
        assert_eq!(legacy.scopes[0].rules.allowed_wildcards, ["example.com"]);
        // The next rules poll after a long gap gets a new validator and the
        // original blocking rule even if no worker or client tick ran in between.
        let cache = super::RulesCache::default();
        let now = focuser_common::blocking_time::local_now();
        let before_sleep = super::api_rules(&state, &cache, false, || now);
        let recovered_cache = super::RulesCache::default();
        let after_resume = super::api_rules(&state, &recovered_cache, false, || {
            now + chrono::TimeDelta::hours(1)
        });
        assert_ne!(before_sleep.tag, after_resume.tag);
        let resumed: ExtensionRuleSet = serde_json::from_str(&after_resume.body).unwrap();
        assert!(!resumed.blocked_domains.is_empty());
        assert!(
            resumed
                .scopes
                .iter()
                .all(|scope| scope.rules.allowed_wildcards.is_empty())
        );
        let grants = state
            .engine
            .lock()
            .unwrap()
            .active_website_overrides(now)
            .unwrap();
        state
            .cancel_website_overrides([(list.id, &grants[0])])
            .unwrap();
        // The actual listener's input-based cache must reject the old grant even
        // at the same timestamp and before a blocker or tray notification runs.
        let cancelled = super::api_rules(&state, &cache, false, || now);
        assert!(!Arc::ptr_eq(&cancelled, &before_sleep));
        assert_eq!(cancelled.tag, after_resume.tag);
        assert_eq!(
            request(&addr, "POST", "/api/intentional-override", Some("{}")),
            r#"{"error":"not found"}"#
        );
    }

    #[test]
    fn scheduled_lock_guards_extension_mutations_and_relock() {
        use chrono::Datelike;
        use focuser_common::types::{Lock, Schedule, ScheduledProtection, TimeSlot, new_id};
        let mut list = BlockList::new("Scheduled");
        list.websites.push(WebsiteRule::domain("example.com"));
        list.schedule = Some(Schedule {
            id: new_id(),
            name: "Today".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                chrono::Local::now().weekday(),
                chrono::NaiveTime::MIN,
                chrono::NaiveTime::MIN,
            )],
        });
        list.scheduled_protection = Some(ScheduledProtection {
            lock: Some(Lock::password("secret").unwrap()),
        });
        let state = ctx_with_extension(|db| {
            db.create_block_list(&list).unwrap();
        });
        let body = serde_json::json!({"list_id": list.id, "domain":"example.com", "enabled":false})
            .to_string();
        let attempt = || {
            assert_eq!(super::api_remove_site(&body, &state).0, "403 Forbidden");
            assert_eq!(super::api_toggle_list(&body, &state).0, "403 Forbidden");
        };
        attempt();
        focuser_app::execute(
            &state,
            focuser_app::Command::UnlockProtection {
                list_id: list.id,
                response: "secret".into(),
            },
        )
        .unwrap();
        assert_eq!(super::api_remove_site(&body, &state).0, "200 OK");
        assert_eq!(super::api_add_site(&body, &state).0, "200 OK");
        focuser_app::execute(
            &state,
            focuser_app::Command::RelockScheduledProtection { list_id: list.id },
        )
        .unwrap();
        attempt();
    }

    #[test]
    fn a_tick_increments_the_matching_allowance_whichever_www_form_it_reports() {
        for stored in ["youtube.com", "www.youtube.com"] {
            let state = ctx_with_extension(|db| {
                db.create_allowance(&focuser_common::allowance::Allowance::new(
                    AllowanceMatch::Domain(stored.into()),
                    1800,
                    true,
                ))
                .unwrap();
            });
            let addr = start(Arc::clone(&state));

            assert_eq!(used_secs(&state), 0, "starts at zero");

            for reported in ["youtube.com", "www.youtube.com", "music.youtube.com"] {
                tick(&addr, reported, 5);
            }

            assert_eq!(
                used_secs(&state),
                15,
                "allowance stored as {stored:?} should count every form"
            );
        }
    }

    #[test]
    fn a_tick_for_an_unrelated_site_counts_nothing() {
        let state = ctx_with_extension(|db| {
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("youtube.com".into()),
                1800,
                true,
            ))
            .unwrap();
        });
        let addr = start(Arc::clone(&state));

        tick(&addr, "example.com", 30);
        tick(&addr, "notyoutube.com", 30);

        assert_eq!(used_secs(&state), 0);
    }

    #[test]
    fn usage_accumulates_until_the_limit_then_the_site_is_blocked() {
        let state = ctx_with_extension(|db| {
            let mut list = BlockList::new("Videos");
            list.websites.push(WebsiteRule::domain("youtube.com"));
            db.create_block_list(&list).unwrap();
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("www.youtube.com".into()),
                60,
                true,
            ))
            .unwrap();
        });
        let addr = start(Arc::clone(&state));

        // Under the limit: reachable, because the allowance exempts it.
        let body = request(&addr, "GET", "/api/check?domain=www.youtube.com", None);
        assert!(
            body.contains(r#""blocked":false"#),
            "should be reachable while the budget lasts, got {body}"
        );

        // Burn the whole minute.
        for _ in 0..2 {
            tick(&addr, "www.youtube.com", 30);
        }
        assert_eq!(used_secs(&state), 60);

        // Exhausted: blocked again, in either form.
        for host in ["youtube.com", "www.youtube.com"] {
            let body = request(&addr, "GET", &format!("/api/check?domain={host}"), None);
            assert!(
                body.contains(r#""blocked":true"#),
                "{host} should be blocked once the budget is spent, got {body}"
            );
        }
    }

    /// The Allowances page says a site is "blocked for the rest of the day"
    /// once its budget is used. For a site on no block list nothing carried
    /// that out while an extension was connected: only the hosts file was ever
    /// told, and the hosts file is cleared when an extension connects.
    #[test]
    fn a_site_on_no_list_is_blocked_once_its_allowance_is_spent() {
        let state = ctx_with_extension(|db| {
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("youtube.com".into()),
                60,
                true,
            ))
            .unwrap();
        });
        let addr = start(Arc::clone(&state));
        let blocked_domains = || {
            let rules: serde_json::Value =
                serde_json::from_str(&request(&addr, "GET", "/api/rules", None)).unwrap();
            rules["blocked_domains"].clone()
        };

        assert_eq!(blocked_domains(), serde_json::json!([]));

        for _ in 0..2 {
            tick(&addr, "www.youtube.com", 30);
        }

        assert_eq!(
            blocked_domains(),
            serde_json::json!(["www.youtube.com", "youtube.com"])
        );
        let body = request(&addr, "GET", "/api/check?domain=www.youtube.com", None);
        assert!(body.contains(r#""blocked":true"#), "got {body}");
    }

    #[test]
    fn strict_mode_ignores_a_tick_from_an_unfocused_tab() {
        let state = ctx_with_extension(|db| {
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("youtube.com".into()),
                1800,
                true,
            ))
            .unwrap();
        });
        let addr = start(Arc::clone(&state));

        request(
            &addr,
            "POST",
            "/api/allowance-tick",
            Some(r#"{"hostname":"youtube.com","app_exe":null,"active":false,"increment_secs":30}"#),
        );

        assert_eq!(used_secs(&state), 0, "strict mode only counts focused time");
    }

    #[test]
    fn a_locked_list_cannot_be_changed_through_the_extension_api() {
        let mut list = BlockList::new("Deep Work");
        list.websites.push(WebsiteRule::domain("youtube.com"));
        let now = chrono::Utc::now();
        list.protection = Some(focuser_common::types::Protection {
            prevent_uninstall: false,
            prevent_service_stop: false,
            prevent_modification: true,
            started_at: now,
            expires_at: Some(now + chrono::Duration::hours(1)),
        });
        let state = ctx_with_extension(|db| db.create_block_list(&list).unwrap());
        let body =
            serde_json::json!({"list_id": list.id, "domain": "youtube.com", "enabled": false})
                .to_string();

        // 0.8.0 answered 200 to all of these, so one request to this port
        // switched a locked list off.
        assert_eq!(super::api_toggle_list(&body, &state).0, "403 Forbidden");
        assert_eq!(super::api_remove_site(&body, &state).0, "403 Forbidden");

        // Adding a site only blocks more, so the popup can still do it.
        let add = serde_json::json!({"list_id": list.id, "domain": "x.example"}).to_string();
        assert_eq!(super::api_add_site(&add, &state).0, "200 OK");

        let engine = state.engine.lock().unwrap();
        let stored = engine.db().get_block_list(list.id).unwrap();
        assert!(stored.enabled, "the locked list was switched off");
        assert_eq!(stored.websites.len(), 2, "youtube.com was removed");
    }

    // A hosts file cannot express these, so this endpoint is the only way they
    // ever reach anything that enforces them.
    #[test]
    fn shared_allowance_api_preserves_scopes_pauses_individuals_and_exhausts() {
        use chrono::Datelike;
        use focuser_common::types::{Schedule, TimeSlot};
        let state = ctx_with_extension(|db| {
            let mut list = BlockList::new("Shared");
            list.websites.push(WebsiteRule::domain("youtube.com"));
            // Running now, and into tomorrow in case the test crosses midnight.
            let today = chrono::Local::now().weekday();
            list.schedule = Some(Schedule {
                id: list.id,
                name: "Today".into(),
                enabled: true,
                time_slots: [today, today.succ()]
                    .into_iter()
                    .map(|d| TimeSlot::new(d, chrono::NaiveTime::MIN, chrono::NaiveTime::MIN))
                    .collect(),
            });
            list.shared_allowance =
                Some(focuser_common::allowance::SharedAllowanceConfig { minutes: 1 });
            db.create_block_list(&list).unwrap();
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("youtube.com".into()),
                600,
                true,
            ))
            .unwrap();
        });
        let cache = super::RulesCache::default();
        let rules: serde_json::Value =
            serde_json::from_str(&super::api_rules(&state, &cache, false, chrono::Local::now).body)
                .unwrap();
        assert_eq!(rules["scopes"][0]["shared_permits"], true);
        assert!(rules["allowed_domains"].as_array().unwrap().is_empty());
        assert!(
            rules["blocked_domains"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == "youtube.com"),
            "old extension fallback stays blocked"
        );
        let result = super::api_allowance_tick(
            r#"{"hostname":"youtube.com","url":"https://youtube.com/watch","active":true,"shared_active":true,"shared_only":true,"increment_secs":60,"source":"test"}"#,
            &state,
        );
        assert_eq!(result.0, "200 OK");
        assert_eq!(used_secs(&state), 0);
        let rules: serde_json::Value =
            serde_json::from_str(&super::api_rules(&state, &cache, false, chrono::Local::now).body)
                .unwrap();
        assert_eq!(rules["scopes"][0]["shared_permits"], false);
        let eng = state.engine.lock().unwrap();
        assert_eq!(eng.check_domain("youtube.com"), Some("Shared"));
        assert!(eng.db().allowance_statuses_with_shared().unwrap()[0].paused_by_shared);
    }

    #[test]
    fn official_shared_allowance_activity_payload_keeps_all_time_websites_scoped() {
        let state = ctx_with_extension(|db| {
            let mut list = BlockList::new("All Time");
            list.websites.push(WebsiteRule::domain("example.com"));
            list.shared_allowance =
                Some(focuser_common::allowance::SharedAllowanceConfig { minutes: 1 });
            db.create_block_list(&list).unwrap();
        });
        let rules: serde_json::Value = serde_json::from_str(
            &super::api_rules(
                &state,
                &super::RulesCache::default(),
                false,
                chrono::Local::now,
            )
            .body,
        )
        .unwrap();
        assert_eq!(rules["scopes"][0]["shared_permits"], true);
        assert_eq!(rules["scopes"][0]["scheduled"], false);
        let (status, body) = super::api_allowance_tick(
            r#"{"hostname":"example.com","app_exe":null,"url":"https://example.com/","active":true,"shared_active":true,"shared_only":true,"increment_secs":5,"source":"shared-activity"}"#,
            &state,
        );
        assert_eq!((status, body.as_str()), ("200 OK", r#"{"ok":true}"#));
        let end = chrono::Local::now().date_naive();
        let engine = state.engine.lock().unwrap();
        let history = engine.db().get_stats(end.pred_opt().unwrap(), end).unwrap();
        assert_eq!(
            history.iter().map(|row| row.duration_seconds).sum::<u64>(),
            5
        );
    }

    #[test]
    fn compiled_rules_carry_the_extension_only_kinds() {
        let state = ctx_with_extension(|db| {
            let mut list = BlockList::new("Patterns");
            list.websites.push(WebsiteRule::wildcard("*.reddit.com"));
            list.websites.push(WebsiteRule::keyword("casino"));
            list.websites.push(WebsiteRule::url_path("/r/gaming"));
            list.exceptions
                .push(ExceptionRule::wildcard("*.docs.reddit.com"));
            db.create_block_list(&list).unwrap();
        });
        let addr = start(Arc::clone(&state));

        let body = request(&addr, "GET", "/api/rules", None);
        let rules: serde_json::Value = serde_json::from_str(&body).unwrap();

        for (field, value) in [
            ("blocked_wildcards", "*.reddit.com"),
            ("blocked_keywords", "casino"),
            ("blocked_url_paths", "/r/gaming"),
            ("allowed_wildcards", "*.docs.reddit.com"),
        ] {
            let served = rules[field].as_array().unwrap();
            assert!(
                served.iter().any(|v| v == value),
                "{field} should list {value}: {served:?}"
            );
        }
    }

    #[test]
    fn compiled_rules_carry_both_www_forms_for_blocks_and_exemptions() {
        let state = ctx_with_extension(|db| {
            let mut list = BlockList::new("Videos");
            list.websites.push(WebsiteRule::domain("youtube.com"));
            db.create_block_list(&list).unwrap();
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("www.youtube.com".into()),
                1800,
                true,
            ))
            .unwrap();
        });
        let addr = start(Arc::clone(&state));

        let body = request(&addr, "GET", "/api/rules", None);
        let rules: serde_json::Value = serde_json::from_str(&body).unwrap();

        let blocked = rules["blocked_domains"].as_array().unwrap();
        let allowed = rules["allowed_domains"].as_array().unwrap();

        for form in ["youtube.com", "www.youtube.com"] {
            assert!(
                blocked.iter().any(|d| d == form),
                "blocked_domains should list {form}: {blocked:?}"
            );
            assert!(
                allowed.iter().any(|d| d == form),
                "allowed_domains should list {form}: {allowed:?}"
            );
        }
    }

    /// Two lists, the site only in the second. This is the reported bug: the
    /// popup unblocked against whichever list its dropdown showed, the API
    /// answered "ok", and the site stayed blocked.
    fn two_lists_one_holding_youtube() -> (Arc<AppContext>, String, String) {
        let mut ids = Vec::new();
        let state = ctx_with_extension(|db| {
            let empty = BlockList::new("d");
            let mut videos = BlockList::new("videos");
            videos.websites.push(WebsiteRule::domain("youtube.com"));
            ids.push(empty.id.to_string());
            ids.push(videos.id.to_string());
            db.create_block_list(&empty).unwrap();
            db.create_block_list(&videos).unwrap();
        });
        let addr = start(Arc::clone(&state));
        (state, addr, format!("{}|{}", ids[0], ids[1]))
    }

    #[test]
    fn removing_from_the_wrong_list_reports_that_it_removed_nothing() {
        let (_state, addr, ids) = two_lists_one_holding_youtube();
        let (empty_id, _) = ids.split_once('|').unwrap();

        let body = format!(r#"{{"list_id":"{empty_id}","domain":"youtube.com"}}"#);
        let reply = request(&addr, "POST", "/api/remove-site", Some(&body));

        assert!(reply.contains(r#""removed":0"#), "{reply}");
    }

    #[test]
    fn removing_from_the_holding_list_actually_removes_it() {
        let (_state, addr, ids) = two_lists_one_holding_youtube();
        let (_, videos_id) = ids.split_once('|').unwrap();

        let body = format!(r#"{{"list_id":"{videos_id}","domain":"youtube.com"}}"#);
        let reply = request(&addr, "POST", "/api/remove-site", Some(&body));
        assert!(reply.contains(r#""removed":1"#), "{reply}");

        let after = request(&addr, "GET", "/api/site-status?domain=youtube.com", None);
        assert!(after.contains(r#""blocked":false"#), "{after}");
    }

    #[test]
    fn site_status_names_the_list_that_actually_holds_the_site() {
        let (_state, addr, _) = two_lists_one_holding_youtube();

        let reply = request(&addr, "GET", "/api/site-status?domain=youtube.com", None);

        assert!(reply.contains(r#""blocked":true"#), "{reply}");
        assert!(reply.contains(r#""name":"videos""#), "{reply}");
        assert!(!reply.contains(r#""name":"d""#), "{reply}");
        assert!(reply.contains(r#""rule_kind":"domain""#), "{reply}");
    }

    #[test]
    fn site_status_reports_a_site_that_is_in_no_list() {
        let (_state, addr, _) = two_lists_one_holding_youtube();

        let reply = request(&addr, "GET", "/api/site-status?domain=example.com", None);

        assert!(reply.contains(r#""blocked":false"#), "{reply}");
        assert!(reply.contains(r#""lists":[]"#), "{reply}");
    }

    #[test]
    fn a_subdomain_resolves_to_the_list_holding_its_parent() {
        let (_state, addr, _) = two_lists_one_holding_youtube();

        let reply = request(&addr, "GET", "/api/site-status?domain=m.youtube.com", None);

        assert!(reply.contains(r#""name":"videos""#), "{reply}");
    }

    #[test]
    fn a_keyword_rule_is_reported_but_not_deleted() {
        let mut list_id = String::new();
        let state = ctx_with_extension(|db| {
            let mut list = BlockList::new("keywords");
            list.websites.push(WebsiteRule::keyword("tube"));
            list_id = list.id.to_string();
            db.create_block_list(&list).unwrap();
        });
        let addr = start(Arc::clone(&state));

        let body = format!(r#"{{"list_id":"{list_id}","domain":"youtube.com"}}"#);
        let reply = request(&addr, "POST", "/api/remove-site", Some(&body));

        // Deleting a broad keyword because it happened to match one host would
        // quietly unblock everything else it covers.
        assert!(reply.contains(r#""removed":0"#), "{reply}");
        assert!(reply.contains(r#""left_behind":1"#), "{reply}");
    }

    #[test]
    fn adding_the_same_site_twice_does_not_create_a_second_rule() {
        let mut list_id = String::new();
        let state = ctx_with_extension(|db| {
            let list = BlockList::new("d");
            list_id = list.id.to_string();
            db.create_block_list(&list).unwrap();
        });
        let addr = start(Arc::clone(&state));
        let body = format!(r#"{{"list_id":"{list_id}","domain":"youtube.com"}}"#);

        let first = request(&addr, "POST", "/api/add-site", Some(&body));
        let second = request(&addr, "POST", "/api/add-site", Some(&body));

        assert!(first.contains(r#""added":1"#), "{first}");
        assert!(second.contains(r#""duplicate":true"#), "{second}");

        let eng = state.engine.lock().unwrap();
        let count = eng.block_lists()[0].websites.len();
        assert_eq!(count, 1, "a second identical rule was stored");
    }

    #[test]
    fn an_unknown_endpoint_is_a_404_rather_than_an_empty_answer() {
        // An older app 404s on endpoints a newer extension knows about. The
        // extension has to be able to tell that apart from "nothing matched".
        let state = ctx_with_extension(|_| {});
        let addr = start(state);

        let reply = request(&addr, "GET", "/api/does-not-exist", None);

        assert!(reply.contains("not found"), "{reply}");
    }

    // ─── Private-window coverage ─────────────────────────────────────

    const WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

    #[test]
    fn an_extension_too_old_to_report_still_counts_as_covering() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        hb.record(None, std::time::Duration::ZERO);
        assert!(hb.covers_private_windows(std::time::Duration::ZERO, WINDOW));
    }

    #[test]
    fn an_extension_without_private_window_access_leaves_a_gap() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        hb.record(Some(("a", false)), std::time::Duration::ZERO);
        assert!(!hb.covers_private_windows(std::time::Duration::ZERO, WINDOW));
    }

    #[test]
    fn a_rules_poll_does_not_forget_a_reported_gap() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        hb.record(Some(("a", false)), std::time::Duration::ZERO);
        hb.record(None, std::time::Duration::ZERO);
        assert!(!hb.covers_private_windows(std::time::Duration::ZERO, WINDOW));
    }

    /// Two profiles of one browser report in turn. With one slot per browser
    /// the answer flipped with every heartbeat, and the profile that leaves
    /// the gap was never held to it.
    #[test]
    fn one_profile_without_access_is_a_gap_whatever_the_others_say() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        hb.record(Some(("work", true)), std::time::Duration::ZERO);
        hb.record(Some(("home", false)), std::time::Duration::ZERO);
        hb.record(Some(("work", true)), std::time::Duration::ZERO);
        assert!(!hb.covers_private_windows(std::time::Duration::ZERO, WINDOW));
    }

    /// The browser restarts the extension when the switch is flipped, and it
    /// reports again at once. Someone who fixes it during the warning must
    /// not have the browser closed anyway.
    #[test]
    fn granting_access_in_that_profile_closes_the_gap_at_once() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        hb.record(Some(("home", false)), std::time::Duration::ZERO);
        hb.record(Some(("home", true)), std::time::Duration::ZERO);
        assert!(hb.covers_private_windows(std::time::Duration::ZERO, WINDOW));
    }

    #[test]
    fn a_profile_that_went_quiet_stops_counting() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        hb.record(Some(("gone", false)), std::time::Duration::ZERO);
        // Anything it said is older than a window of no length.
        assert!(hb.covers_private_windows(WINDOW, WINDOW));
    }

    #[test]
    fn the_profiles_kept_per_browser_are_bounded() {
        let mut hb = super::BrowserHeartbeat::new(std::time::Duration::ZERO);
        for n in 0..500 {
            hb.record(Some((&format!("p{n}"), true)), std::time::Duration::ZERO);
        }
        assert!(hb.private_windows.len() <= super::MAX_PROFILES);
    }

    /// Unknown is not "no". An extension that could not ask its browser, or a
    /// stray value, must not get a browser closed.
    #[test]
    fn only_a_plain_true_or_false_is_an_answer() {
        assert_eq!(super::parse_flag("true"), Some(true));
        assert_eq!(super::parse_flag("false"), Some(false));
        for junk in ["", "undefined", "null", "1", "True", "no"] {
            assert_eq!(super::parse_flag(junk), None, "{junk:?}");
        }
    }

    /// Over real HTTP, on a browser no other test reports for: the map of
    /// connected browsers is one per process.
    #[test]
    fn a_heartbeat_with_no_clear_answer_does_not_open_a_gap() {
        use focuser_common::extension::BrowserType::Opera;
        let addr = start(ctx_with_extension(|_| {}));
        let covered = || super::get_safely_connected_browsers(60).contains(&Opera);

        request(
            &addr,
            "GET",
            "/api/heartbeat?browser=opera&incognito_allowed=undefined",
            None,
        );
        assert!(covered(), "an unknown answer counts as covered");

        request(
            &addr,
            "GET",
            "/api/heartbeat?browser=opera&incognito_allowed=false&profile=p1",
            None,
        );
        assert!(!covered());
        assert!(
            super::get_connected_browsers(60).contains(&Opera),
            "still connected"
        );

        request(
            &addr,
            "GET",
            "/api/heartbeat?browser=opera&incognito_allowed=true&profile=p1",
            None,
        );
        assert!(covered());
    }

    /// The browser opens this address when the extension is removed. Brave,
    /// since no other test reports it.
    #[test]
    fn a_removed_extension_stops_covering_its_browser_at_once() {
        use focuser_common::extension::BrowserType::Brave;
        let addr = start(ctx_with_extension(|_| {}));
        let connected = || super::get_connected_browsers(60).contains(&Brave);

        request(
            &addr,
            "GET",
            "/api/heartbeat?browser=brave&incognito_allowed=true&profile=p1",
            None,
        );
        assert!(connected());

        // Any page can open this address, but it does not know the profile.
        let stranger = raw_request(&addr, "/api/extension-removed?browser=brave&profile=guess");
        assert!(stranger.starts_with("HTTP/1.1 302"), "{stranger}");
        assert!(connected(), "a made-up profile removed the extension");

        let removed = raw_request(&addr, "/api/extension-removed?browser=brave&profile=p1");
        assert!(!connected(), "the browser still counts as covered");
        // The tab the browser opens for it lands where the extension is back
        // one click away.
        assert!(
            removed.contains(&format!(
                "Location: {}",
                focuser_common::browser::CHROME_STORE_URL
            )),
            "{removed}"
        );
    }

    /// The whole response, status line and headers included.
    fn raw_request(addr: &str, path: &str) -> String {
        raw_request_with(addr, path, "")
    }

    /// [`raw_request`] with extra header lines, each ending in `\r\n`.
    fn raw_request_with(addr: &str, path: &str, headers: &str) -> String {
        request_wire(addr, "GET", path, addr, headers, "")
    }

    fn request_wire(
        addr: &str,
        method: &str,
        path: &str,
        host: &str,
        headers: &str,
        body: &str,
    ) -> String {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn header_value(response: &str, name: &str) -> Option<String> {
        let head = response.split("\r\n\r\n").next()?;
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }

    #[test]
    fn unchanged_polls_share_one_compiled_serialized_response_until_focus_or_settings_change() {
        use focuser_common::pomodoro::{PomodoroConfig, PomodoroSession};
        let mut list = BlockList::new("Videos");
        list.websites.push(WebsiteRule::domain("example.com"));
        let state = ctx_with_extension(|db| {
            db.create_block_list(&list).unwrap();
            db.create_allowance(&focuser_common::allowance::Allowance::new(
                AllowanceMatch::Domain("example.com".into()),
                60,
                true,
            ))
            .unwrap();
        });
        let cache = super::RulesCache::default();
        let now = chrono::Local::now();
        let poll = |secs| {
            super::api_rules(&state, &cache, false, || {
                now + chrono::Duration::seconds(secs)
            })
        };
        let first = poll(0);
        assert_eq!(first.tag, super::content_tag(&first.body));
        // Neither statistics writes nor below-limit ticks change the projection.
        {
            let eng = state.engine.lock().unwrap();
            eng.record_blocked("example.com").unwrap();
            let budget = eng.db().list_allowances().unwrap()[0].id;
            eng.db().increment_allowance_usage(budget, 5).unwrap();
        }
        for i in 1..=10 {
            assert!(Arc::ptr_eq(&first, &poll(2 * i)));
        }
        let mut session = PomodoroSession::new(list.id, PomodoroConfig::CLASSIC, true);
        session.locked_rounds = 1;
        state
            .engine
            .lock()
            .unwrap()
            .db()
            .create_pomodoro_session(&session)
            .unwrap();
        let work = poll(22);
        assert_ne!(first.tag, work.tag);
        let rules: super::ExtensionRuleSet = serde_json::from_str(&work.body).unwrap();
        assert!(rules.locked && rules.allowed_domains.is_empty());
        state
            .engine
            .lock()
            .unwrap()
            .db()
            .set_setting(focuser_app::execute::SETTING_GUARD_EXTENSIONS_PAGE, "false")
            .unwrap();
        let unguarded = poll(24);
        assert_ne!(work.tag, unguarded.tag);
        assert!(
            !serde_json::from_str::<super::ExtensionRuleSet>(&unguarded.body)
                .unwrap()
                .locked
        );
        state
            .engine
            .lock()
            .unwrap()
            .db()
            .end_pomodoro_session(session.id, chrono::Utc::now())
            .unwrap();
        assert_eq!(poll(26).body, first.body);
    }

    #[test]
    fn cached_rules_follow_schedule_unlock_expiry_and_shared_budget_reset() {
        use chrono::{Datelike, Duration, Local, NaiveTime, TimeZone};
        use focuser_common::types::{Schedule, ScheduledProtection, TimeSlot};
        let start = Local.with_ymd_and_hms(2026, 9, 28, 9, 0, 0).unwrap();
        let mut list = BlockList::new("Scheduled");
        list.websites.push(WebsiteRule::domain("example.com"));
        list.schedule = Some(Schedule {
            id: list.id,
            name: "Monday".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                start.weekday(),
                NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
            )],
        });
        list.scheduled_protection = Some(ScheduledProtection { lock: None });
        list.scheduled_edit_until = Some((start + Duration::seconds(30)).to_utc());
        list.shared_allowance =
            Some(focuser_common::allowance::SharedAllowanceConfig { minutes: 1 });
        let state = ctx_with_extension(|db| db.create_block_list(&list).unwrap());
        let cache = super::RulesCache::default();
        let poll = |offset| {
            let response =
                super::api_rules(&state, &cache, false, || start + Duration::seconds(offset));
            serde_json::from_str::<super::ExtensionRuleSet>(&response.body).unwrap()
        };
        assert!(poll(-1).blocked_domains.is_empty());
        let open = poll(0);
        assert!(!open.locked && !open.blocked_domains.is_empty());
        assert_eq!(open.scopes[0].shared_permits, Some(true));
        assert!(!poll(29).locked);
        assert!(poll(30).locked);
        let tick = serde_json::from_value(serde_json::json!({
            "hostname":"example.com","active":true,"shared_active":true,
            "increment_secs":60,"source":"test"
        }))
        .unwrap();
        assert!(
            state
                .engine
                .lock()
                .unwrap()
                .db()
                .ingest_shared_at(&tick, start + Duration::seconds(60))
                .unwrap()
        );
        assert_eq!(poll(60).scopes[0].shared_permits, Some(false));
        let ended = poll(3600);
        assert!(!ended.locked && ended.blocked_domains.is_empty() && ended.scopes.is_empty());
        let next = start + chrono::Days::new(7) + Duration::minutes(30);
        assert_eq!(
            poll((next - start).num_seconds()).scopes[0].shared_permits,
            Some(true)
        );
    }

    /// The extension asks for the rules every two seconds (#57). Sending the
    /// whole list each time was gigabytes a day over loopback for big lists.
    #[test]
    fn the_rules_go_out_again_only_once_they_have_changed() {
        let mut list = focuser_common::types::BlockList::new("Focus");
        list.websites
            .push(focuser_common::types::WebsiteRule::domain("old.example"));
        let list_id = list.id;
        let addr = start(ctx_with_extension(move |db| {
            db.create_block_list(&list).unwrap();
        }));

        let first = raw_request(&addr, "/api/rules");
        assert!(first.starts_with("HTTP/1.1 200"), "{first}");
        let tag = header_value(&first, "ETag").expect("the answer has an ETag");
        assert_eq!(
            header_value(&first, "Cache-Control").as_deref(),
            Some("no-cache"),
            "the browser must ask again each time, not reuse it unasked"
        );

        assert_eq!(raw_request(&addr, "/api/rules"), first);
        assert_eq!(
            raw_request_with(&addr, "/api/rules", "If-None-Match: \"stale\"\r\n"),
            first
        );
        let (chrome, same) = std::thread::scope(|scope| {
            let poll = |browser| {
                raw_request_with(
                    &addr,
                    "/api/rules",
                    &format!("If-None-Match: {tag}\r\nX-Focuser-Browser: {browser}\r\n"),
                )
            };
            let chrome = scope.spawn(move || poll("Chrome"));
            let firefox = poll("Firefox");
            (chrome.join().unwrap(), firefox)
        });
        assert_eq!(chrome, same);
        assert!(super::get_connected_browsers(60).contains(&super::BrowserType::Chrome));
        assert!(super::get_connected_browsers(60).contains(&super::BrowserType::Firefox));
        assert_eq!(header_value(&same, "ETag").as_ref(), Some(&tag));
        assert_eq!(header_value(&same, "Content-Length"), None);
        assert!(same.starts_with("HTTP/1.1 304"), "{same}");
        assert_eq!(same.split("\r\n\r\n").nth(1), Some(""), "a 304 has no body");

        raw_request(
            &addr,
            "/api/heartbeat?browser=Chrome&incognito_allowed=false&profile=wire-fixture",
        );
        raw_request(
            &addr,
            "/api/heartbeat?browser=Firefox&incognito_allowed=true&profile=wire-fixture",
        );
        let covered = super::get_safely_connected_browsers(60);
        raw_request(
            &addr,
            "/api/heartbeat?browser=Chrome&incognito_allowed=true&profile=wire-fixture",
        );
        assert!(!covered.contains(&super::BrowserType::Chrome));
        assert!(covered.contains(&super::BrowserType::Firefox));

        // A new rule is a new answer, with a new tag.
        let body = serde_json::json!({"list_id": list_id, "domain": "new.example"}).to_string();
        request(&addr, "POST", "/api/add-site", Some(&body));
        let changed = raw_request_with(&addr, "/api/rules", &format!("If-None-Match: {tag}\r\n"));
        assert!(changed.starts_with("HTTP/1.1 200"), "{changed}");
        assert!(changed.contains("new.example"), "{changed}");
        assert_ne!(header_value(&changed, "ETag"), Some(tag));
    }

    #[test]
    fn store_polls_after_a_closed_connection_use_the_replacement_rules() {
        use std::{
            net::{TcpListener, TcpStream},
            time::{Duration, Instant},
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let before = ctx_with_extension(|db| {
            let mut list = BlockList::new("Initial");
            list.websites.push(WebsiteRule::domain("old.test"));
            db.create_block_list(&list).unwrap();
        });
        let after = ctx_with_extension(|db| {
            let mut list = BlockList::new("Recovered");
            list.websites.push(WebsiteRule::domain("new.test"));
            list.protection = Some(focuser_common::types::Protection::for_duration(5));
            db.create_block_list(&list).unwrap();
        });
        let server = std::thread::spawn(move || {
            // Keep the fixture port reserved across the simulated outage, and
            // give the replacement a fresh rules cache and authoritative state.
            let port = listener.local_addr().unwrap().port();
            for resident in [Some(before), None, Some(after.clone()), Some(after)] {
                let (stream, _) = listener.accept().unwrap();
                if let Some(state) = resident {
                    super::handle_request(
                        stream,
                        &state,
                        &super::RulesCache::default(),
                        Instant::now() + Duration::from_secs(5),
                        port,
                    );
                }
            }
        });

        let first = raw_request_with(&addr, "/api/rules", "X-Focuser-Browser: Chrome\r\n");
        let tag = header_value(&first, "ETag").unwrap();
        assert!(first.contains("old.test"));
        let mut interrupted = TcpStream::connect(&addr).unwrap();
        interrupted
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(interrupted.read(&mut [0; 1]).unwrap(), 0);
        for browser in ["Chrome", "Firefox"] {
            let response = raw_request_with(
                &addr,
                "/api/rules",
                &format!("X-Focuser-Browser: {browser}\r\nIf-None-Match: {tag}\r\n"),
            );
            assert!(response.starts_with("HTTP/1.1 200"));
            assert_ne!(header_value(&response, "ETag"), Some(tag.clone()));
            let rules: super::ExtensionRuleSet =
                serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert!(rules.locked && rules.blocked_domains.contains(&"new.test".into()));
        }
        server.join().unwrap();
    }

    #[test]
    fn stale_check_ins_expire_at_the_same_boundary_after_a_long_gap() {
        use std::time::Duration;
        let start = Duration::from_secs(10);
        let mut beat = super::BrowserHeartbeat::new(start);
        beat.record(Some(("desktop", false)), start);
        assert!(beat.is_recent(start + WINDOW - Duration::from_millis(1), WINDOW));
        assert!(!beat.is_recent(start + WINDOW, WINDOW));
        assert!(!beat.is_recent(start + Duration::from_secs(3_600), WINDOW));
        beat.record(None, start + Duration::from_secs(3_600));
        assert!(beat.is_recent(start + Duration::from_secs(3_600), WINDOW));
        assert!(beat.covers_private_windows(start + Duration::from_secs(3_600), WINDOW));
    }

    // ─── query_param ────────────────────────────────────────────────
    //
    // Pure and side-effect-free, unlike the heartbeat-tracking functions
    // above it — those touch a process-wide static, so a unit test poking at
    // it would race every other test in this binary. This is the part of
    // that machinery that can actually be tested in isolation.

    #[test]
    fn query_param_finds_a_value_among_several() {
        assert_eq!(
            super::query_param("browser=Chrome&incognito_allowed=true", "incognito_allowed"),
            Some("true")
        );
        assert_eq!(
            super::query_param("browser=Chrome&incognito_allowed=true", "browser"),
            Some("Chrome")
        );
    }

    #[test]
    fn query_param_is_absent_for_a_missing_key() {
        assert_eq!(
            super::query_param("browser=Chrome", "incognito_allowed"),
            None
        );
    }

    #[test]
    fn query_param_does_not_match_a_key_that_is_only_a_prefix() {
        // "browser" must not match "browsers", nor grab an empty value off it.
        assert_eq!(super::query_param("browsers=Chrome", "browser"), None);
    }

    /// Turned off, the extension never hears of a lock, so it leaves the
    /// browser's extensions page alone.
    #[test]
    fn guarding_the_extensions_page_follows_its_setting() {
        let db = focuser_core::db::Database::open_in_memory().unwrap();
        assert!(super::guards_extensions_page(&db));
        db.set_setting(focuser_app::execute::SETTING_GUARD_EXTENSIONS_PAGE, "false")
            .unwrap();
        assert!(!super::guards_extensions_page(&db));
    }
}
