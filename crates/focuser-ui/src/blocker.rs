//! Background blocking loop — syncs hosts file, closes blocked processes,
//! and enforces browser extension installation.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use focuser_app::execute::{
    DEFAULT_GRACE_PERIOD_SECS, SETTING_CLOSE_BROWSERS, SETTING_GRACE_PERIOD,
    SETTING_SPARE_AUTOMATION,
};
use focuser_common::browser::identify_browser;
use focuser_common::extension::BrowserType;
use focuser_common::host::any_host_matches;
use focuser_common::process;
use focuser_common::types::AppMatchType;
use focuser_common::uninstall;
use tracing::{info, warn};

use crate::AppState;

const HOSTS_BEGIN: &str = "# ──── BEGIN FOCUSER BLOCK ────";
const HOSTS_END: &str = "# ──── END FOCUSER BLOCK ────";
/// For whoever opens the file after Focuser went without cleaning up, for
/// instance when an antivirus removed it (#54).
const HOSTS_NOTE: &str =
    "# Added by Focuser to block sites. If Focuser is gone, delete this block from BEGIN to END.";

/// Runs the blocking loop in a background thread.
/// Every 3 seconds: re-sync hosts file, check for blocked processes,
/// and enforce browser extension installation.
pub fn run_blocking_loop(
    state: Arc<AppState>,
    stop: Option<Arc<AtomicBool>>,
) -> anyhow::Result<()> {
    info!("Background blocker started");
    let engine = || {
        state
            .engine
            .lock()
            .map_err(|_| anyhow::anyhow!("enforcement engine lock is poisoned"))
    };

    // Browser enforcement state
    let mut grace_periods = HashMap::new();
    #[cfg(not(all(windows, not(feature = "desktop"))))]
    let grace_clock = Instant::now();
    let mut was_using_hosts = true;
    let mut cleared_processes = HashSet::new();
    let mut closer = crate::closing::Closer::default();
    let mut warner = crate::closing::Warner::default();
    let mut background_usage = BackgroundAppUsage::default();

    {
        let eng = engine()?;
        // Cleanup old events on startup (keep 30 days)
        match eng.db().cleanup_old_events(30) {
            Ok(n) if n > 0 => info!(deleted = n, "Cleaned up old blocked events"),
            _ => {}
        }
        // Bootstrap allowance tracker from DB on startup.
        let _ = state.allowance_tracker.rebuild_from_db(eng.db());
    }

    let mut pomodoro_runtime = focuser_core::pomodoro::PomodoroRuntime::new();
    let mut heavy_tick_counter = 0;
    #[cfg(all(windows, not(feature = "desktop")))]
    let mut previous = crate::platform::lifecycle::Sample::now();

    loop {
        thread::park_timeout(Duration::from_secs(1));
        if stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Acquire))
        {
            break;
        }
        #[cfg(all(windows, not(feature = "desktop")))]
        let reconcile = {
            use crate::platform::lifecycle::{Sample, take_reconcile_request};
            let now = Sample::now();
            let slept = now.slept_since(previous);
            let delayed = now.elapsed_since(previous) >= Duration::from_secs(3);
            previous = now;
            if slept {
                crate::platform::lifecycle::browser_usage_credit(0);
            }
            take_reconcile_request() || slept || delayed
        };
        #[cfg(not(all(windows, not(feature = "desktop"))))]
        let reconcile = false;
        heavy_tick_counter += 1;

        // Pomodoro tick — advances phase and toggles block list enabled.
        // Evaluated every 1s so phase changes feel responsive.
        {
            let mut eng = engine()?;
            #[cfg(all(windows, not(feature = "desktop")))]
            let previous_focus = pomodoro_runtime.session_revision();
            match focuser_core::pomodoro::tick(&mut eng, &mut pomodoro_runtime) {
                Ok(focuser_core::pomodoro::TickOutcome::PhaseAdvanced { to, cycle, .. }) => {
                    crate::sound::phase_changed(eng.db(), to);
                    state.push_pomodoro_event(crate::PomodoroEvent::PhaseAdvanced {
                        to: to.as_str().to_string(),
                        cycle,
                    });
                }
                Ok(focuser_core::pomodoro::TickOutcome::TamperDetected) => {
                    state.push_pomodoro_event(crate::PomodoroEvent::TamperDetected);
                }
                _ => {}
            }
            #[cfg(all(windows, not(feature = "desktop")))]
            if previous_focus != pomodoro_runtime.session_revision() {
                crate::platform::tray::notify_overrides_changed();
            }
        }

        if !reconcile && heavy_tick_counter < 3 {
            continue;
        }
        heavy_tick_counter = 0;

        let mut processes = OnceCell::new();
        let apps_closing;
        let watch_uninstalls;
        let mut enforce_browsers = None;
        #[cfg(all(windows, not(feature = "desktop")))]
        let overrides_changed;
        {
            let mut eng = engine()?;
            // Refresh stored configuration at the existing enforcement cadence.
            let _ = eng.refresh();
            #[cfg(all(windows, not(feature = "desktop")))]
            {
                // The existing refresh also sees direct CLI writes and schedule changes.
                overrides_changed = crate::platform::tray::overrides_changed(&eng);
            }

            // Note: schedule enforcement is handled at rule compile time via
            // BlockList::is_effectively_active(), which checks both the user's
            // enabled flag AND the schedule. We no longer mutate `enabled` based
            // on the schedule — that would conflict with the user's manual toggle.

            // Sync hosts file — but skip if any browser extension is connected,
            // because the extension provides a better experience (custom block page)
            // while the hosts file just shows a connection error.
            let any_extension_connected = crate::api::any_connected_browser(120);
            if any_extension_connected {
                // Extension handles blocking — clear hosts file so extension can show block page
                if was_using_hosts {
                    // Just switched from hosts to extension — force clear and flush DNS
                    info!(
                        "Extension connected — switching from hosts file to extension-based blocking"
                    );
                    let _ = remove_hosts_blocks();
                    was_using_hosts = false;
                } else {
                    sync_hosts_file(&[]);
                }
            } else {
                // No extension — use hosts file as fallback
                was_using_hosts = true;
                let mut domains = eng.collect_blocked_domains();
                // Add allowance-exhausted domains to the hosts set.
                let spent = state.allowance_tracker.blocked_domains(eng.db());
                if !spent.is_empty() {
                    domains.extend(spent);
                    domains.sort_unstable();
                    domains.dedup();
                }
                // Remove domains that currently have an active (non-exhausted)
                // allowance — they should be reachable until the daily quota
                // runs out. Matches any subdomain too.
                let exceptions = state.allowance_exempt_domains(&eng);
                if !exceptions.is_empty() {
                    domains.retain(|d| !any_host_matches(&exceptions, d));
                }
                sync_hosts_file(&domains);
            }

            // Close blocked apps, and those over today's allowance.
            let snapshot = || processes.get_or_init(process::list).as_slice();
            let by_lists = blocked_applications_with_usage(
                &eng,
                snapshot,
                cfg!(windows).then_some((
                    &state.allowance_tracker,
                    &mut background_usage,
                    reconcile,
                )),
            );
            let blocked: Vec<(u32, String)> = by_lists
                .iter()
                .map(|(pid, name, _)| (*pid, name.clone()))
                .collect();
            apps_closing = !blocked.is_empty();
            let stopped = closer.close(
                &blocked,
                Instant::now(),
                process::ask_to_close,
                process::terminate,
            );
            for name in stopped {
                if let Some((_, _, list)) = by_lists.iter().find(|(_, n, _)| *n == name) {
                    info!(name = %name, list = %list, "Blocked an app");
                    let _ = eng.record_blocked(&name);
                }
            }
            if let Some(soon) = warner.check(
                &eng,
                snapshot,
                focuser_common::blocking_time::local_now(),
                process::exe_path,
                process::window_titles,
            ) {
                crate::closing::prompt(soon);
            }

            // Uninstall protection. Only while a lock actually asks for it.
            watch_uninstalls = eng.has_uninstall_protection();

            // Browser extension enforcement. Settings are read on every heavy
            // tick so a change in the UI applies without restarting the app.
            if enforcement_flag(eng.db(), SETTING_CLOSE_BROWSERS, true) {
                if eng.block_lists().iter().any(|l| l.is_effectively_active()) {
                    enforce_browsers = Some(enforcement_settings(eng.db()));
                } else {
                    grace_periods.clear();
                }
            }
        }

        #[cfg(all(windows, not(feature = "desktop")))]
        if overrides_changed {
            crate::platform::tray::notify_overrides_changed();
        }

        // A close may have changed the process tree.
        // Read browser and uninstall command lines outside the engine lock,
        // which is also needed by desktop commands and extension requests.
        if apps_closing {
            processes.take();
        }
        #[cfg(all(windows, not(feature = "desktop")))]
        let grace_now = previous.awake_time();
        #[cfg(not(all(windows, not(feature = "desktop"))))]
        let grace_now = grace_clock.elapsed();
        if let Some(settings) = enforce_browsers
            && enforce_browser_extension(
                processes.get_or_init(process::list),
                &settings,
                &mut grace_periods,
                grace_now,
            )
        {
            processes.take();
        }
        if watch_uninstalls {
            block_uninstall_attempts(processes.get_or_init(process::list), &mut cleared_processes);
        }
    }
    Ok(())
}

/// How browsers without the extension are treated.
struct Enforcement {
    grace: Duration,
    /// Browsers a test tool started are left open (#45).
    spare_automation: bool,
}

fn enforcement_flag(db: &focuser_core::db::Database, key: &str, default: bool) -> bool {
    db.get_setting_or_default(key, if default { "true" } else { "false" })
        .ok()
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(default)
}

fn enforcement_settings(db: &focuser_core::db::Database) -> Enforcement {
    let grace = db
        .get_setting(SETTING_GRACE_PERIOD)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_GRACE_PERIOD_SECS);

    Enforcement {
        grace: Duration::from_secs(grace),
        spare_automation: enforcement_flag(db, SETTING_SPARE_AUTOMATION, false),
    }
}

/// Apply blocks to the system hosts file.
pub fn apply_hosts_blocks(domains: &[String]) -> Result<(), String> {
    let path = hosts_path().map_err(|err| err.to_string())?;
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let new_content = replace_section(&content, domains);
    std::fs::write(&path, &new_content).map_err(|e| {
        format!(
            "Cannot write {}: {e}. Run as administrator.",
            path.display()
        )
    })?;
    flush_dns();
    info!(count = domains.len(), "Hosts file updated");
    Ok(())
}

/// Remove all Focuser entries from hosts file.
pub fn remove_hosts_blocks() -> Result<(), String> {
    let path = hosts_path().map_err(|err| err.to_string())?;
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let new_content = remove_hosts_section(&content)?;
    if new_content == content {
        return Ok(());
    }
    std::fs::write(&path, &new_content).map_err(|e| {
        format!(
            "Cannot write {}: {e}. Run as administrator.",
            path.display()
        )
    })?;
    flush_dns();
    info!("Hosts file cleaned");
    Ok(())
}

/// Whether the OS hosts file can be written right now.
///
/// Opened for append and immediately dropped: that needs the same privileges
/// as a real write but changes nothing, so it is safe to call on a timer.
pub fn hosts_writable() -> bool {
    hosts_path()
        .and_then(|path| std::fs::OpenOptions::new().append(true).open(path))
        .is_ok()
}

/// Whether the last hosts write failed. Read by the blocking-health command so
/// the UI can say that rules are armed but not actually in force.
static HOSTS_WRITE_FAILED: AtomicBool = AtomicBool::new(false);

fn sync_hosts_file(domains: &[String]) {
    let Ok(path) = hosts_path() else { return };
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return,
    };
    let new_content = replace_section(&content, domains);
    if content == new_content {
        return;
    }

    match std::fs::write(&path, &new_content) {
        Ok(()) => {
            // Only log the recovery, not every successful write.
            if HOSTS_WRITE_FAILED.swap(false, Ordering::Relaxed) {
                info!("Hosts file is writable again");
            }
            flush_dns();
        }
        Err(e) => {
            // Almost always "not running as administrator". Logged once per
            // spell rather than every three seconds, but no longer swallowed —
            // this is the difference between blocking and only looking like it.
            if !HOSTS_WRITE_FAILED.swap(true, Ordering::Relaxed) {
                warn!(
                    path = %path.display(),
                    error = %e,
                    "Cannot write the hosts file — website blocking will not take effect                      without the browser extension. Run Focuser as administrator."
                );
            }
        }
    }
}

/// Close anything that looks like it is uninstalling Focuser.
///
/// Only reached while a lock has `prevent_uninstall` set. The detection is
/// deliberately narrow — see [`focuser_common::uninstall`] — because the
/// alternative is killing an uninstaller the user aimed at other software.
fn block_uninstall_attempts(procs: &[process::Process], cleared: &mut HashSet<(u32, String)>) {
    for pid in uninstall_attempts(procs, cleared, process::cmdline) {
        if process::terminate(pid) {
            warn!(pid, "Closed an uninstall attempt — a lock is active");
        }
    }
}

/// `cleared` remembers processes already read and found harmless: a command
/// line never changes, and on macOS each read starts `ps` (#12).
fn uninstall_attempts(
    procs: &[process::Process],
    cleared: &mut HashSet<(u32, String)>,
    mut read_cmdline: impl FnMut(u32) -> Option<String>,
) -> Vec<u32> {
    cleared.retain(|(pid, name)| procs.iter().any(|p| p.pid == *pid && p.name == *name));

    uninstall::detect(procs, |pid| {
        let key = (pid, procs.iter().find(|p| p.pid == pid)?.name.clone());
        if cleared.contains(&key) {
            return None;
        }
        let line = read_cmdline(pid);
        if !uninstall::is_uninstall_attempt(&key.1, line.as_deref()) {
            cleared.insert(key);
        }
        line
    })
}

#[derive(Default)]
struct BackgroundAppUsage {
    previous: HashSet<focuser_common::types::EntityId>,
    sampled_at: Option<Instant>,
}

#[cfg(test)]
fn blocked_applications<'a>(
    eng: &focuser_core::BlockEngine,
    processes: impl FnOnce() -> &'a [process::Process],
) -> Vec<(u32, String, String)> {
    blocked_applications_with_usage(eng, processes, None)
}

/// Resolve list and daily allowance policy against the same process snapshot.
fn blocked_applications_with_usage<'a>(
    eng: &focuser_core::BlockEngine,
    processes: impl FnOnce() -> &'a [process::Process],
    accounting: Option<(
        &focuser_core::allowance::AllowanceTracker,
        &mut BackgroundAppUsage,
        bool,
    )>,
) -> Vec<(u32, String, String)> {
    use focuser_core::allowance::{AllowanceTracker, seconds_in_current_day};
    let now = focuser_common::blocking_time::local_now();
    let (statuses, current) = match eng.db().app_allowance_statuses_on(now.date_naive()) {
        Ok(rows) => (rows, true),
        Err(error) => {
            tracing::warn!(%error, "Could not read application allowance policy");
            (
                eng.db().last_app_allowance_statuses_on(now.date_naive()),
                false,
            )
        }
    };
    let mut budgets: Vec<_> = statuses
        .iter()
        // A stale snapshot can identify targets but cannot prove time remains.
        .filter_map(|status| {
            Some((
                status.allowance.target.app_match()?,
                !current || status.exhausted,
            ))
        })
        .collect();
    let has_background = current
        && accounting.is_some()
        && statuses
            .iter()
            .any(|status| !status.exhausted && !status.allowance.strict_mode);
    if budgets.iter().any(|(_, exhausted)| !exhausted)
        && (!focuser_common::session::app_usage_measurable() || !eng.db().focus_allows_exemptions())
    {
        budgets.retain(|(_, exhausted)| *exhausted);
    }
    if !has_background
        && active_app_rules(eng).next().is_none()
        && !budgets.iter().any(|(_, exhausted)| *exhausted)
    {
        if let Some((_, usage, _)) = accounting {
            *usage = BackgroundAppUsage::default();
        }
        return Vec::new();
    }
    let titles = if active_app_rules(eng)
        .chain(budgets.iter().map(|(rule, _)| rule))
        .any(|rule| matches!(rule, AppMatchType::WindowTitle(_)))
        || (has_background
            && statuses.iter().any(|status| {
                matches!(
                    status.allowance.target,
                    focuser_common::allowance::AllowanceMatch::AppWindowTitle(_)
                )
            })) {
        process::window_titles()
    } else {
        HashMap::new()
    };
    let processes = processes();
    let mut paths = HashMap::new();
    let mut path = |pid| {
        paths
            .entry(pid)
            .or_insert_with(|| process::exe_path(pid))
            .clone()
    };
    if let Some((tracker, usage, interrupted)) = accounting {
        let sampled = Instant::now();
        let elapsed = usage
            .sampled_at
            .replace(sampled)
            .map_or(0, |prior| sampled.duration_since(prior).as_secs());
        if interrupted || elapsed > 6 {
            usage.previous.clear();
        }
        let mut current = HashSet::new();
        if has_background {
            let wants_paths = active_app_rules(eng).any(AppMatchType::needs_executable_path)
                || statuses.iter().any(|status| {
                    matches!(
                        status.allowance.target,
                        focuser_common::allowance::AllowanceMatch::AppPath(_)
                            | focuser_common::allowance::AllowanceMatch::AppFolder { .. }
                    )
                });
            for app in processes.iter().filter(|app| app.is_killable()) {
                let executable = wants_paths.then(|| path(app.pid)).flatten();
                let process_titles = titles
                    .get(&app.pid)
                    .filter(|_| identify_browser(&app.name).is_none());
                let titles = process_titles.into_iter().flatten().map(String::as_str);
                if let Some(status) = AllowanceTracker::winning_app_budget(
                    &statuses,
                    &app.name,
                    executable.as_deref(),
                    titles.clone(),
                ) && !status.exhausted
                    && !status.allowance.strict_mode
                    && !eng.shared_covers_process(&app.name, executable.as_deref(), None)
                    && !titles.clone().any(|title| {
                        eng.shared_covers_process(&app.name, executable.as_deref(), Some(title))
                    })
                    && current.insert(status.allowance.id)
                    && usage.previous.contains(&status.allowance.id)
                {
                    let seconds = seconds_in_current_day(&now, elapsed as u32);
                    if let Err(error) = tracker.credit_app_budget(
                        eng.db(),
                        &status.allowance,
                        now.date_naive(),
                        seconds,
                    ) {
                        tracing::warn!(%error, "Could not account for open applications");
                    }
                }
            }
        }
        usage.previous = current;
    }
    blocked_processes(eng, processes, &budgets, path, &titles)
}

/// The app rules of every list that is blocking right now.
fn active_app_rules(eng: &focuser_core::BlockEngine) -> impl Iterator<Item = &AppMatchType> {
    eng.block_lists()
        .iter()
        .filter(|l| !l.applications.is_empty() && l.is_effectively_active())
        .flat_map(|l| &l.applications)
        .filter(|r| r.enabled)
        .map(|r| &r.match_type)
}

/// Which running processes a list blocks, and which list.
///
/// A program's path is read only while some rule is written against one.
/// Window titles never count for a browser: its title follows the open tab,
/// and sites are the website rules' job.
fn blocked_processes(
    eng: &focuser_core::BlockEngine,
    procs: &[process::Process],
    budgets: &[(AppMatchType, bool)],
    mut exe_path: impl FnMut(u32) -> Option<String>,
    titles: &HashMap<u32, Vec<String>>,
) -> Vec<(u32, String, String)> {
    let wants_paths = active_app_rules(eng)
        .chain(budgets.iter().map(|(rule, _)| rule))
        .any(AppMatchType::needs_executable_path);
    let mut blocked = Vec::new();
    for proc in procs {
        if !proc.is_killable() {
            continue;
        }
        let path = if wants_paths {
            exe_path(proc.pid)
        } else {
            None
        };
        let own_titles = titles
            .get(&proc.pid)
            .filter(|_| identify_browser(&proc.name).is_none())
            .filter(|t| !t.is_empty());
        let check = |title: Option<&str>| {
            let mut daily_allowance = false;
            for (rule, exhausted) in budgets {
                if rule.matches_process(&proc.name, path.as_deref(), title) {
                    if *exhausted && !eng.shared_covers_process(&proc.name, path.as_deref(), title)
                    {
                        return Some("Daily allowance");
                    }
                    daily_allowance |= !exhausted;
                }
            }
            eng.check_app_with_allowance(&proc.name, path.as_deref(), title, daily_allowance)
        };
        let list = match own_titles {
            Some(titles) => titles.iter().find_map(|title| check(Some(title))),
            None => check(None),
        };
        if let Some(list) = list {
            blocked.push((proc.pid, proc.name.clone(), list.to_string()));
        }
    }
    blocked
}

/// Enforce browser extension installation.
///
/// If active blocks exist and a browser is running without the Focuser extension
/// connected, start a grace period. After the grace period expires, kill the browser.
///
/// "Connected" means the extension polled `/api/rules` recently — that HTTP
/// call is the only signal we get, so a browser is judged by whether its
/// extension has been in touch, not by asking the browser anything.
fn enforce_browser_extension(
    processes: &[process::Process],
    settings: &Enforcement,
    grace_periods: &mut BrowserGrace,
    now: Duration,
) -> bool {
    let mut closing = false;
    let mut running = browser_main_processes(processes, process::cmdline);
    if settings.spare_automation {
        spare_automation_browsers(&mut running, process::cmdline);
    }

    // Service-worker alarms normally check in every 30 seconds. Keep the
    // existing two-minute window, including profile-specific private access.
    let safely_connected = crate::api::get_safely_connected_browsers(crate::EXTENSION_SEEN_SECS);
    grace_periods.retain(|(browser, pid), _| {
        !safely_connected.contains(browser)
            && running.get(browser).is_some_and(|pids| pids.contains(pid))
    });

    for (browser, pids) in &running {
        if safely_connected.contains(browser) {
            continue;
        }

        let (close, warning) =
            advance_browser_grace(grace_periods, browser, pids, now, settings.grace);
        if close.is_empty() && warning.is_none() {
            continue;
        }
        if crate::api::is_safely_connected(browser) {
            grace_periods.retain(|(kind, _), _| kind != browser);
            continue;
        }
        let reason =
            if crate::api::get_connected_browsers(crate::EXTENSION_SEEN_SECS).contains(browser) {
                crate::api::ClosedReason::IncognitoNotAllowed
            } else {
                crate::api::ClosedReason::NotInstalled
            };
        let name = focuser_common::browser::KNOWN_BROWSERS
            .iter()
            .find(|b| b.browser_type == *browser)
            .map(|b| b.display_name)
            .unwrap_or("your browser");

        if close.is_empty() {
            crate::api::prompt_about_browser(crate::api::BrowserPrompt {
                browser: name.to_string(),
                reason,
                closing_in_secs: warning.map(|left| left.as_secs()),
            });
            continue;
        }
        info!(
            browser = ?browser, pid_count = close.len(), reason = ?reason,
            "Grace period expired — terminating browser without full extension coverage"
        );
        closing = true;
        for pid in close {
            process::terminate(pid);
            grace_periods.remove(&(browser.clone(), pid));
        }

        crate::api::prompt_about_browser(crate::api::BrowserPrompt {
            browser: name.to_string(),
            reason,
            closing_in_secs: None,
        });
        #[cfg(feature = "desktop")]
        crate::api::request_show();
    }
    closing
}

type BrowserGrace = HashMap<(BrowserType, u32), Grace>;

fn advance_browser_grace(
    grace_periods: &mut BrowserGrace,
    browser: &BrowserType,
    pids: &[u32],
    now: Duration,
    duration: Duration,
) -> (Vec<u32>, Option<Duration>) {
    let mut close = Vec::new();
    let mut warning: Option<Duration> = None;
    for &pid in pids {
        let grace = grace_periods
            .entry((browser.clone(), pid))
            .or_insert_with(|| {
                warn!(
                    ?browser,
                    pid,
                    grace_secs = duration.as_secs(),
                    "Browser running without full Focuser coverage"
                );
                Grace {
                    started: now,
                    warned: false,
                }
            });
        let waited = now.saturating_sub(grace.started);
        match grace_step(waited, duration, grace.warned) {
            GraceStep::Wait => {}
            GraceStep::Warn => {
                grace.warned = true;
                let left = duration.saturating_sub(waited);
                warning = Some(warning.map_or(left, |previous| previous.min(left)));
            }
            GraceStep::Close => close.push(pid),
        }
    }
    (close, warning)
}

/// Leave out the browsers a test tool started (#45). A browser type with
/// none left is not running as far as closing it goes.
fn spare_automation_browsers(
    running: &mut HashMap<BrowserType, Vec<u32>>,
    mut read_cmdline: impl FnMut(u32) -> Option<String>,
) {
    for pids in running.values_mut() {
        pids.retain(|&pid| {
            !read_cmdline(pid).is_some_and(|line| focuser_common::browser::is_automation(&line))
        });
    }
    running.retain(|_, pids| !pids.is_empty());
}

/// How long a browser has been running without cover, and whether the user
/// has been told.
struct Grace {
    started: Duration,
    warned: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum GraceStep {
    Wait,
    Warn,
    Close,
}

/// A browser that has only just started has not heard from its extension yet,
/// so its first seconds say nothing. Warning then would be a false alarm on
/// every start.
const SETTLE: Duration = Duration::from_secs(15);

/// What to do about a browser that has run without cover for `waited`.
///
/// It is closed when the grace period ends. Before that the user is told
/// once, with time left to fix it: closing a browser loses work, and nobody
/// should learn why only afterwards.
fn grace_step(waited: Duration, grace: Duration, warned: bool) -> GraceStep {
    if waited >= grace {
        GraceStep::Close
    } else if !warned && waited >= SETTLE {
        GraceStep::Warn
    } else {
        GraceStep::Wait
    }
}

/// The main process of every running browser.
///
/// Chromium's renderer, GPU, zygote, and utility subprocesses exec the same
/// binary as the browser itself, so on Linux and Windows they report the same
/// name as the top-level process. Killing them individually bypasses the
/// browser's own shutdown path entirely and reads as a crash, not a close.
/// Every subprocess carries `--type=...`; the top-level process never does.
/// Firefox's equivalent is `-contentproc`: its children usually rename
/// themselves ("Web Content", "forkserver"), but not reliably before we look.
fn browser_main_processes(
    procs: &[process::Process],
    mut read_cmdline: impl FnMut(u32) -> Option<String>,
) -> HashMap<BrowserType, Vec<u32>> {
    // On macOS a helper runs from its own bundle under its own name ("Google
    // Chrome Helper (Renderer)", "plugin-container"), so the name already
    // picks out the main process, and every command line read starts `ps`.
    let helpers_share_the_name = !cfg!(target_os = "macos");

    let mut running: HashMap<BrowserType, Vec<u32>> = HashMap::new();
    for proc in procs.iter().filter(|p| p.is_killable()) {
        let Some(info) = identify_browser(&proc.name) else {
            continue;
        };
        if helpers_share_the_name {
            let Some(command_line) = read_cmdline(proc.pid) else {
                tracing::debug!(
                    pid = proc.pid,
                    "Browser process role unavailable; checking on the next scan"
                );
                continue;
            };
            if is_browser_subprocess(&command_line) {
                continue;
            }
        }
        running
            .entry(info.browser_type.clone())
            .or_default()
            .push(proc.pid);
    }
    running
}

/// Whether a browser process command line belongs to a child process
/// (Chromium `--type=...`, Firefox `-contentproc`) rather than the browser
/// itself.
fn is_browser_subprocess(cmdline: &str) -> bool {
    cmdline.split_whitespace().any(|arg| {
        let arg = arg.trim_matches('"');
        arg.starts_with("--type=") || matches!(arg, "--type" | "-contentproc")
    })
}

fn hosts_path() -> std::io::Result<std::path::PathBuf> {
    #[cfg(windows)]
    {
        focuser_common::windows_paths::system_directory()
            .map(|path| path.join(r"drivers\etc\hosts"))
    }
    #[cfg(not(windows))]
    {
        Ok("/etc/hosts".into())
    }
}

fn remove_hosts_section(content: &str) -> Result<String, String> {
    let mut result = String::with_capacity(content.len());
    let mut in_section = false;
    for line in content.split_inclusive('\n') {
        match line.trim() {
            HOSTS_BEGIN if !in_section => in_section = true,
            HOSTS_END if in_section => in_section = false,
            HOSTS_BEGIN | HOSTS_END => {
                return Err("Focuser's hosts-file markers are mismatched.".into());
            }
            _ if !in_section => result.push_str(line),
            _ => {}
        }
    }
    if in_section {
        return Err("Focuser's hosts-file block is missing its end marker.".into());
    }
    Ok(result)
}

fn replace_section(content: &str, domains: &[String]) -> String {
    let mut result = String::with_capacity(content.len() + domains.len() * 30);
    let mut in_section = false;

    for line in content.lines() {
        if line.trim() == HOSTS_BEGIN {
            in_section = true;
            continue;
        }
        if line.trim() == HOSTS_END {
            in_section = false;
            continue;
        }
        if !in_section {
            result.push_str(line);
            result.push('\n');
        }
    }

    let mut domains = domains.iter().filter(|domain| {
        // Rules can come from older databases, imports and the extension API.
        // Only write single hostname tokens to the system hosts file.
        !domain.is_empty()
            && domain
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    });
    if let Some(first) = domains.next() {
        if !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(HOSTS_BEGIN);
        result.push('\n');
        result.push_str(HOSTS_NOTE);
        result.push('\n');
        for domain in std::iter::once(first).chain(domains) {
            result.push_str("127.0.0.1 ");
            result.push_str(domain);
            result.push_str("\n::1 ");
            result.push_str(domain);
            result.push('\n');
        }
        result.push_str(HOSTS_END);
        result.push('\n');
    }

    result
}

fn flush_dns() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Ok(directory) = focuser_common::windows_paths::system_directory() else {
            warn!("Could not locate the Windows system directory for DNS cache flushing");
            return;
        };
        let _ = std::process::Command::new(directory.join("ipconfig.exe"))
            .args(["/flushdns"])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .output();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("dscacheutil")
            .args(["-flushcache"])
            .output();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("systemd-resolve")
            .args(["--flush-caches"])
            .output();
    }
}

#[cfg(test)]
mod tests {
    use super::is_browser_subprocess;

    fn engine_with_app_rules(
        rules: Vec<focuser_common::types::AppRule>,
    ) -> focuser_core::BlockEngine {
        let db = focuser_core::db::Database::open_in_memory().unwrap();
        let mut list = focuser_common::types::BlockList::new("Games");
        list.applications = rules;
        db.create_block_list(&list).unwrap();
        focuser_core::BlockEngine::new(db).unwrap()
    }

    fn proc(pid: u32, name: &str) -> process::Process {
        process::Process {
            pid,
            name: name.into(),
        }
    }

    #[cfg(all(windows, not(feature = "desktop")))]
    #[test]
    fn persisted_application_rule_closes_a_real_windows_process() {
        use focuser_app::Command;
        use focuser_common::types::{BlockList, new_id};
        use std::os::windows::process::CommandExt;
        use std::process::{Child, Stdio};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        struct Fixture(Child);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let name = format!("app-rule-{}.exe", new_id());
        let path = dir.path().join(&name);
        let comspec = std::env::var_os("ComSpec").unwrap();
        std::fs::copy(comspec, &path).unwrap();
        let mut fixture = Fixture(
            std::process::Command::new(&path)
                .args(["/d", "/c", "pause"])
                .creation_flags(CREATE_NO_WINDOW.0)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        assert!(fixture.0.try_wait().unwrap().is_none());

        let db = focuser_core::Database::open(dir.path().join("rules.sqlite")).unwrap();
        let list = BlockList::new("Fixture");
        db.create_block_list(&list).unwrap();
        let state = AppState::new_headless(focuser_core::BlockEngine::new(db).unwrap());
        focuser_app::execute(
            &state,
            Command::AddAppRule {
                list_id: list.id,
                rule: AppMatchType::ExecutableName(name.clone()),
            },
        )
        .unwrap();
        drop(state);
        let db = focuser_core::Database::open(dir.path().join("rules.sqlite")).unwrap();
        let engine = focuser_core::BlockEngine::new(db).unwrap();

        let pid = fixture.0.id();
        let processes: Vec<_> = process::list()
            .into_iter()
            .filter(|proc| proc.pid == pid)
            .collect();
        let blocked = blocked_applications(&engine, || &processes);
        assert_eq!(blocked, [(pid, name.clone(), list.name)]);
        let mut closer = crate::closing::Closer::default();
        assert_eq!(
            closer.close(
                &[(pid, name.clone())],
                Instant::now(),
                process::ask_to_close,
                process::terminate
            ),
            [name],
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while fixture.0.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the blocked process did not exit"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn daily_app_allowance_respects_work_and_pause_in_the_process_scan() {
        use focuser_common::allowance::{Allowance, AllowanceMatch};
        use focuser_common::pomodoro::{PomodoroConfig, PomodoroSession};
        use focuser_common::types::AppRule;

        let engine = engine_with_app_rules(vec![AppRule::executable("game.exe")]);
        let db = engine.db();
        let app = Allowance::new(AllowanceMatch::AppExecutable("game.exe".into()), 60, false);
        db.create_allowance(&app).unwrap();
        let processes = [proc(10, "game.exe")];
        let blocked = || !blocked_applications(&engine, || &processes).is_empty();
        let measurable = focuser_common::session::app_usage_measurable();
        assert_eq!(blocked(), !measurable);
        let mut session =
            PomodoroSession::new(engine.block_lists()[0].id, PomodoroConfig::CLASSIC, true);
        db.create_pomodoro_session(&session).unwrap();
        assert!(blocked());
        session.paused_remaining_secs = Some(10);
        db.update_pomodoro_session(&session).unwrap();
        assert_eq!(blocked(), !measurable);
        db.increment_allowance_usage(app.id, 60).unwrap();
        assert!(blocked());
    }

    #[test]
    fn app_rules_and_exhausted_allowances_only_scan_when_needed() {
        use focuser_common::types::AppRule;
        use std::cell::Cell;

        let mut rule = AppRule::executable("game.exe");
        rule.enabled = false;
        let mut eng = engine_with_app_rules(vec![rule]);
        let scans = Cell::new(0);
        let snapshot = OnceCell::new();
        let processes = || {
            snapshot
                .get_or_init(|| {
                    scans.set(scans.get() + 1);
                    vec![proc(10, "game.exe"), proc(11, "allowed.exe")]
                })
                .as_slice()
        };

        assert!(blocked_applications(&eng, processes).is_empty());
        assert_eq!(scans.get(), 0);

        let mut list = eng.block_lists()[0].clone();
        list.applications[0].enabled = true;
        eng.db().update_block_list(&list).unwrap();
        eng.refresh().unwrap();
        assert_eq!(blocked_applications(&eng, processes)[0].0, 10);
        assert_eq!(
            blocked_processes(
                &eng,
                processes(),
                &[(AppMatchType::ExecutableName("allowed.exe".into()), true)],
                |_| None,
                &HashMap::new()
            )
            .last()
            .cloned(),
            Some((11, "allowed.exe".into(), "Daily allowance".into()))
        );
        assert_eq!(scans.get(), 1);
    }

    /// Both kinds were offered on the Applications page and never blocked
    /// anything, because the loop only ever passed the name (#56).
    #[test]
    fn a_program_is_closed_by_its_path_or_its_window_title_too() {
        use focuser_common::types::AppRule;
        let eng = engine_with_app_rules(vec![
            AppRule::path(r"C:\Games\game.exe"),
            AppRule::window_title("Minecraft"),
        ]);
        let browser = focuser_common::browser::KNOWN_BROWSERS[0].exe_names[0];
        let procs = [
            proc(10, "game.exe"),
            proc(11, "javaw.exe"),
            proc(12, "notepad.exe"),
            proc(13, browser),
        ];
        let titles = HashMap::from([
            (11, vec!["Minecraft 1.21".to_string()]),
            // A browser's title follows its tab, and sites are the website
            // rules' job. Closing the whole browser for it would be wrong.
            (13, vec!["Minecraft - YouTube".to_string()]),
        ]);
        let path = |pid| (pid == 10).then(|| r"C:\Games\game.exe".to_string());

        let closed: Vec<u32> = blocked_processes(&eng, &procs, &[], path, &titles)
            .into_iter()
            .map(|(pid, _, _)| pid)
            .collect();
        assert_eq!(closed, [10, 11]);
    }

    #[test]
    fn exhausted_folder_budget_blocks_only_matching_executables_even_with_a_broader_budget() {
        let engine = engine_with_app_rules(vec![]);
        let policies = [
            (
                AppMatchType::ExecutableFolder {
                    path: r"C:\Games\Editor".into(),
                    include_subfolders: true,
                },
                true,
            ),
            (AppMatchType::ExecutableName("editor.exe".into()), false),
        ];
        let processes = [
            proc(10, "editor.exe"),
            proc(11, "editor.exe"),
            proc(12, "helper.exe"),
        ];
        let path = |pid| {
            Some(
                match pid {
                    10 => r"C:\Games\Editor\editor.exe",
                    11 => r"C:\Games\Editor2\editor.exe",
                    _ => r"C:\Games\Editor\Tools\helper.exe",
                }
                .to_owned(),
            )
        };
        let closed = blocked_processes(&engine, &processes, &policies, path, &HashMap::new());
        assert_eq!(
            closed
                .into_iter()
                .map(|(pid, _, _)| pid)
                .collect::<Vec<_>>(),
            [10, 12]
        );
    }

    #[test]
    fn nobody_is_asked_for_a_path_while_no_rule_needs_one() {
        let eng =
            engine_with_app_rules(vec![focuser_common::types::AppRule::executable("game.exe")]);
        let mut asked = 0;
        let closed = blocked_processes(
            &eng,
            &[proc(10, "game.exe"), proc(11, "other.exe")],
            &[],
            |_| {
                asked += 1;
                None
            },
            &HashMap::new(),
        );
        assert_eq!(closed.len(), 1);
        assert_eq!(asked, 0);
    }

    #[test]
    fn the_hosts_block_says_how_to_remove_it_by_hand() {
        let original = "127.0.0.1 localhost\n";
        let blocked = replace_section(original, &["reddit.com".into()]);
        let lines: Vec<&str> = blocked.lines().collect();
        let begin = lines.iter().position(|l| *l == HOSTS_BEGIN).unwrap();
        // Read by whoever opens the file after Focuser is gone without
        // cleaning up, for instance after an antivirus removed it (#54).
        assert!(
            lines[begin + 1].starts_with("# ") && lines[begin + 1].contains("delete"),
            "{blocked}"
        );

        assert_eq!(
            replace_section(&blocked, &["reddit.com".into()]),
            blocked,
            "writing it again changes nothing"
        );
        assert_eq!(replace_section(&blocked, &[]), original);
    }

    #[test]
    fn hosts_output_skips_values_that_are_not_single_hostname_tokens() {
        let original = "127.0.0.1 localhost\n";
        let invalid = [
            "",
            "two names.test",
            "broken\nname.test",
            "control\0.test",
            "# comment",
        ]
        .map(str::to_owned);
        assert_eq!(replace_section(original, &invalid), original);
        let valid = "xn--bcher-kva.example".to_owned();
        let mut mixed = invalid.to_vec();
        mixed.push(valid.clone());
        assert_eq!(
            replace_section(original, &mixed),
            replace_section(original, &[valid])
        );
    }

    #[test]
    fn a_browser_main_process_is_not_a_subprocess() {
        assert!(!is_browser_subprocess(
            "/app/brave/brave --no-default-browser-check"
        ));
        assert!(!is_browser_subprocess("/usr/lib/firefox/firefox-bin"));
    }

    #[test]
    fn chromium_and_firefox_children_are_subprocesses() {
        assert!(is_browser_subprocess(
            "/app/brave/brave --type=zygote --no-zygote-sandbox"
        ));
        assert!(is_browser_subprocess(
            "/opt/google/chrome/chrome --type=renderer"
        ));
        assert!(is_browser_subprocess(
            "/usr/lib/firefox/firefox-bin -contentproc -childID 3 tab"
        ));
    }

    use super::*;
    use focuser_common::process::Process;

    const MINUTE: Duration = Duration::from_secs(60);
    const fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A browser that has only just started has not heard from its extension
    /// yet. Telling the user then would be a false alarm on every start.
    #[test]
    fn a_browser_that_has_just_started_is_given_time_to_report() {
        assert_eq!(grace_step(secs(0), MINUTE, false), GraceStep::Wait);
        assert_eq!(grace_step(secs(9), MINUTE, false), GraceStep::Wait);
    }

    #[test]
    fn the_user_is_warned_once_while_there_is_still_time_to_fix_it() {
        assert_eq!(grace_step(SETTLE, MINUTE, false), GraceStep::Warn);
        assert_eq!(grace_step(secs(30), MINUTE, false), GraceStep::Warn);
        assert_eq!(grace_step(secs(30), MINUTE, true), GraceStep::Wait);
    }

    #[test]
    fn the_browser_is_closed_when_the_grace_period_is_over() {
        assert_eq!(grace_step(MINUTE, MINUTE, true), GraceStep::Close);
        assert_eq!(grace_step(secs(61), MINUTE, false), GraceStep::Close);
    }

    /// Someone who set the grace period this short asked for a quick close.
    #[test]
    fn a_grace_period_shorter_than_the_settle_time_closes_with_no_warning() {
        assert_eq!(grace_step(secs(3), secs(5), false), GraceStep::Wait);
        assert_eq!(grace_step(secs(6), secs(5), false), GraceStep::Close);
    }

    #[test]
    fn a_restarted_browser_gets_its_own_awake_grace() {
        use BrowserType::{Chrome, Firefox};
        let mut grace = BrowserGrace::new();
        assert!(
            advance_browser_grace(&mut grace, &Chrome, &[10], secs(5), MINUTE)
                .0
                .is_empty()
        );
        assert!(
            advance_browser_grace(&mut grace, &Firefox, &[20], secs(50), MINUTE)
                .0
                .is_empty()
        );

        // The clock is Windows awake time. Hours of simulated suspension
        // between these calls therefore add no time to any pending grace.
        assert!(
            advance_browser_grace(&mut grace, &Chrome, &[10], secs(64), MINUTE)
                .0
                .is_empty()
        );
        let (closed, _) = advance_browser_grace(&mut grace, &Chrome, &[10, 11], secs(65), MINUTE);
        assert_eq!(closed, [10]);
        assert!(
            advance_browser_grace(&mut grace, &Firefox, &[20], secs(65), MINUTE)
                .0
                .is_empty()
        );
        assert_eq!(
            advance_browser_grace(&mut grace, &Chrome, &[11], secs(125), MINUTE).0,
            [11]
        );
    }

    #[test]
    fn a_browser_is_closed_through_its_main_process_only() {
        let name = focuser_common::browser::KNOWN_BROWSERS[0].exe_names[0];
        let procs = [10, 11, 12].map(|pid| Process {
            pid,
            name: name.into(),
        });
        let mut reads = 0;
        let running = browser_main_processes(&procs, |pid| {
            reads += 1;
            if pid == 12 {
                return None;
            }
            Some(
                if pid == 11 {
                    "browser --type=renderer"
                } else {
                    "browser"
                }
                .to_string(),
            )
        });
        let pids = running.into_values().next().unwrap_or_default();

        if cfg!(target_os = "macos") {
            // A helper has its own name there, so both of these are main
            // processes, and nothing had to start `ps` to find that out.
            assert_eq!((pids, reads), (vec![10, 11, 12], 0));
        } else {
            assert_eq!(pids, [10]);
        }
    }

    #[test]
    fn a_browser_a_test_tool_started_is_left_out_and_the_others_stay() {
        use focuser_common::extension::BrowserType::{Chrome, Firefox};
        let mut running = HashMap::from([(Chrome, vec![20, 21]), (Firefox, vec![30])]);
        spare_automation_browsers(&mut running, |pid| {
            Some(
                match pid {
                    20 => "chrome --remote-debugging-pipe",
                    30 => "firefox -juggler-pipe",
                    _ => "chrome",
                }
                .to_string(),
            )
        });
        // The person's own Chrome is still there to be closed. Firefox ran
        // only for a test, so it is not counted as running at all.
        assert_eq!(running, HashMap::from([(Chrome, vec![21])]));
    }

    #[test]
    fn a_harmless_shell_is_read_once_and_an_uninstall_every_time() {
        let (shell, removal) = if cfg!(windows) {
            ("cmd.exe", r"cmd.exe /c rd /s /q %LOCALAPPDATA%\Focuser")
        } else if cfg!(target_os = "macos") {
            ("bash", "bash -c rm -rf /Applications/Focuser.app")
        } else {
            ("bash", "bash -c rm -f /usr/bin/focuser-ui")
        };
        let procs = [7, 9].map(|pid| Process {
            pid,
            name: shell.into(),
        });
        let mut cleared = HashSet::new();
        let mut reads = Vec::new();
        let mut read = |pid| {
            reads.push(pid);
            Some(if pid == 9 { removal } else { "dir" }.to_string())
        };

        assert_eq!(uninstall_attempts(&procs, &mut cleared, &mut read), [9]);
        assert_eq!(uninstall_attempts(&procs, &mut cleared, &mut read), [9]);

        // Gone, so a new process reusing pid 7 gets read afresh.
        uninstall_attempts(&procs[1..], &mut cleared, &mut read);
        assert!(cleared.is_empty());

        assert_eq!(reads, [7, 9, 9, 9], "the harmless shell was read again");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_script_that_only_mentions_uninstalling_focuser_is_left_running() {
        // Killed with exit 144 on 2026-10-03 while a list was locked.
        let procs = [Process {
            pid: 7,
            name: "bash".into(),
        }];
        let line = "bash -c python3 - <<'EOF'\nimport sqlite3\n\
                    db = sqlite3.connect('/home/u/.local/share/focuser/focuser.db')\n\
                    db.execute('UPDATE block_lists SET prevent_uninstall = 0')\n\
                    db.execute('DELETE FROM blocks')\nEOF";
        let mut cleared = HashSet::new();
        let found = uninstall_attempts(&procs, &mut cleared, |_| Some(line.to_string()));
        assert!(found.is_empty());
        assert!(cleared.contains(&(7, "bash".to_string())));
    }

    #[test]
    fn uninstall_preserves_unrelated_hosts_entries() {
        let hosts = format!(
            "127.0.0.1 localhost\r\n{HOSTS_BEGIN}\r\n127.0.0.1 blocked.example\r\n{HOSTS_END}\r\n127.0.0.1 local.test"
        );
        assert_eq!(
            remove_hosts_section(&hosts).unwrap(),
            "127.0.0.1 localhost\r\n127.0.0.1 local.test"
        );
        assert!(remove_hosts_section(&format!("{HOSTS_BEGIN}\n127.0.0.1 local.test")).is_err());
    }
}
