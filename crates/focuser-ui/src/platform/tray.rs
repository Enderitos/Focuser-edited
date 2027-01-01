//! The hidden tray window owns the message loop. Enforcement workers share the
//! same app context and never depend on a settings window.
mod countdown;
mod digits;
mod menu;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
};

use focuser_core::{BlockEngine, intentional_override::SiteGrant};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

use crate::{AppState, api, autostart, blocker, closing, foreground_watcher, machine_install};

use super::lifecycle::{self, Change, Notifications};

const TRAY: u32 = WM_APP + 1;
const TRAY_ACTION: u32 = WM_APP + 8;
const ICON_ID: u32 = 1;
const WORKER: u32 = WM_APP + 2;
const RESTORE_TRAY: u32 = WM_APP + 5;
const OVERRIDES_CHANGED: u32 = WM_APP + 9;
const COUNTDOWN_TIMER: usize = 2;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
const TRAY_RETRY_TIMER: usize = 1;
const TRAY_MENU: usize = 0;
const OPEN: usize = 1;
const QUIT: usize = 2;
// One pointer-sized slot on the hidden owner. Only its GUI thread accesses it,
// including when Win32 dispatches synchronously inside TrackPopupMenuEx.
const POPUP_STATE: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(0);
const POPUP_IDLE: isize = 0;
const POPUP_QUEUED: isize = 1;
const POPUP_OPEN: isize = 2;
static RECEIVER: AtomicIsize = AtomicIsize::new(0);
static SHOW_WEBSITES_REQUESTED: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "native-slint")]
static WINDOW_OPEN_FAILED: AtomicBool = AtomicBool::new(false);
// Compared on the existing blocker refresh, including when a grant appears
// and is revoked between refreshes but the tray has already displayed it.
static DISPLAYED_GRANTS: Mutex<Vec<SiteGrant>> = Mutex::new(Vec::new());

pub(crate) fn overrides_changed(engine: &BlockEngine) -> bool {
    let current = read_grants(engine);
    *DISPLAYED_GRANTS.lock().unwrap() != current
}

fn read_grants(engine: &BlockEngine) -> Vec<SiteGrant> {
    engine
        .active_website_overrides(focuser_common::blocking_time::local_now())
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "Could not read active website overrides for the tray");
            Vec::new()
        })
}

pub(crate) fn request_websites() {
    SHOW_WEBSITES_REQUESTED.store(true, Ordering::Relaxed);
    notify();
}

pub fn notify() {
    post_worker_message(WORKER);
}

#[cfg(feature = "native-slint")]
pub(super) fn notify_window_open_failed() {
    WINDOW_OPEN_FAILED.store(true, Ordering::Relaxed);
    notify();
}

pub(crate) fn notify_overrides_changed() {
    post_worker_message(OVERRIDES_CHANGED);
}

fn post_worker_message(message: u32) {
    let window = RECEIVER.load(Ordering::Relaxed);
    if window != 0 {
        // SAFETY: The window belongs to this process. A late post may fail at shutdown.
        if let Err(error) =
            unsafe { PostMessageW(HWND(window as _), message, WPARAM(0), LPARAM(0)) }
        {
            tracing::warn!(%error, "Could not notify the tray thread");
        }
    }
}

// Notifications carry no data. One fresh read covers all queued changes.
fn discard_duplicate_override_refreshes(window: HWND) {
    let mut queued = MSG::default();
    // SAFETY: This runs on the thread that owns the message queue and window.
    unsafe {
        while PeekMessageW(
            &mut queued,
            window,
            OVERRIDES_CHANGED,
            OVERRIDES_CHANGED,
            PM_REMOVE,
        )
        .as_bool()
        {
            // Win32 can return WM_QUIT regardless of the message filter.
            if queued.message == WM_QUIT {
                PostQuitMessage(queued.wParam.0 as i32);
                break;
            }
        }
    }
}

pub fn run(elevated: bool) -> anyhow::Result<()> {
    use super::{maintenance, resident, startup_recovery};
    if std::env::args().nth(1).as_deref() == Some(startup_recovery::CONSENT_ARG) {
        anyhow::ensure!(elevated, "Focuser recovery requires administrator consent");
        // UAC can accept credentials for another account. Recovery and the
        // resident's profile data must stay with the signed-in desktop user.
        focuser_common::windows_shell::verify_interactive_user()?;
    }
    if elevated {
        machine_install::require_machine_binary(false)?;
    }

    let login = crate::launched_at_login(&std::env::args().collect::<Vec<_>>());
    // A legacy Run entry may race the protected scheduled task at sign-in.
    if login && !elevated && autostart::scheduled_start_enabled() {
        return Ok(());
    }

    let listener = super::instance::bind_api(login, elevated)?;
    let Some(listener) = finish_direct_start(
        listener,
        || Ok(!login && !elevated && startup_recovery::direct_launch_needs_consent()?),
        startup_recovery::request_direct_launch_consent,
    )?
    else {
        return Ok(());
    };
    if elevated {
        startup_recovery::note_start(login);
    }
    focuser_common::blocking_time::anchor_native_resident();
    lifecycle::begin_browser_usage();
    let state = crate::open_app_state()?;
    if elevated {
        if let Ok(engine) = state.engine.lock() {
            autostart::reconcile_scheduled_start(engine.db());
        }
    }

    // SAFETY: Win32 window creation and dispatch stay on this thread. All
    // pointers passed to the APIs reference live values for each call.
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        #[cfg(not(feature = "native-slint"))]
        super::website_override::register(instance)?;
        #[cfg(not(feature = "native-slint"))]
        super::website_settings::register(instance)?;
        let tray_icon = match TrayIcon::load() {
            Ok(icon) => Some(icon),
            Err(error) => {
                tracing::warn!(%error, "Could not load the Focuser icon");
                None
            }
        };
        let icon_handle = match &tray_icon {
            Some(icon) => icon.0,
            None => LoadIconW(None, IDI_APPLICATION)?,
        };
        let window = create_tray_window(instance, w!("FocuserNativeTray"))?;
        let notifications = Notifications::register(window);
        let _foreground_events = foreground_watcher::ForegroundEvents::register();
        if elevated && let Err(error) = maintenance::advertise(window) {
            tracing::warn!(%error, "Could not advertise Focuser upgrade shutdown");
        }
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: TRAY,
            hIcon: icon_handle,
            ..Default::default()
        };
        let mut countdown = TrayCountdown::new(icon_handle);
        #[cfg(feature = "native-slint")]
        super::slint_websites::appearance::listen(window, notify_overrides_changed);
        countdown.read(&mut icon, &state, true);
        RECEIVER.store(window.0 as isize, Ordering::Relaxed);
        if !Shell_NotifyIconW(NIM_ADD, &icon).as_bool() {
            tracing::warn!("Tray is unavailable, waiting for Explorer");
            let _ = SetTimer(window, TRAY_RETRY_TIMER, 2_000, None);
        } else {
            set_icon_version(&icon);
        }

        let blocking_state = Arc::clone(&state);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let blocker = resident::spawn("blocker", Arc::clone(&stop), move || {
            blocker::run_blocking_loop(blocking_state, Some(worker_stop))
        })?;
        lifecycle::set_worker(Some(blocker.thread().clone()));
        // Keep port ownership in the resident even if the serving worker dies.
        let api_listener = listener.try_clone()?;
        let api_state = Arc::clone(&state);
        resident::spawn("extension-api", Arc::clone(&stop), move || {
            api::serve(api_listener, api_state).map_err(Into::into)
        })?;
        let foreground_state = Arc::clone(&state);
        resident::spawn("foreground-allowance", Arc::clone(&stop), move || {
            foreground_watcher::run_foreground_watcher(foreground_state)
        })?;
        lifecycle::request_reconcile();

        #[cfg(feature = "native-slint")]
        if !login {
            // Scheduled startup and watchdog recovery both pass --autostart.
            request_websites();
        }
        let upgrade = match message_loop(window, &mut icon, &mut countdown, &state, elevated) {
            Ok(upgrade) => upgrade,
            Err(error) => resident::fail("tray", error),
        };
        lifecycle::set_worker(None);
        stop.store(true, Ordering::Release);
        blocker.thread().unpark();
        let _ = blocker.join();
        // Leave any active hosts-file blocks in place during the handoff.
        // The next resident reconciles them with the current rules.
        if !upgrade && let Err(error) = blocker::remove_hosts_blocks() {
            tracing::warn!(%error, "Could not clean up the hosts file");
        }
        RECEIVER.store(0, Ordering::Relaxed);
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
        drop(notifications);
        let _ = DestroyWindow(window);
        Ok(())
    }
}

#[cfg(not(feature = "native-slint"))]
pub(super) fn window_icon(instance: HINSTANCE) -> windows::core::Result<HICON> {
    // SAFETY: Resource 1 is embedded in this executable. LR_SHARED makes the
    // handle system-owned and available for each class throughout its lifetime.
    unsafe { LoadIconW(instance, windows::core::PCWSTR(1usize as *const u16)) }
}

fn finish_direct_start(
    listener: Option<std::net::TcpListener>,
    needs_consent: impl FnOnce() -> anyhow::Result<bool>,
    request_consent: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<Option<std::net::TcpListener>> {
    let Some(listener) = listener else {
        // The existing instance already acknowledged startup or activation.
        return Ok(None);
    };
    if needs_consent()? {
        // The new resident must acquire the same single-instance listener.
        // If consent is declined, leave the desktop stopped.
        drop(listener);
        request_consent()?;
        return Ok(None);
    }
    Ok(Some(listener))
}

fn create_tray_window(instance: HINSTANCE, class: windows::core::PCWSTR) -> anyhow::Result<HWND> {
    // SAFETY: The owning UI thread registers the class and creates the window.
    unsafe {
        let window_class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(default_window_proc),
            cbWndExtra: size_of::<isize>() as i32,
            ..Default::default()
        };
        anyhow::ensure!(
            RegisterClassW(&window_class) != 0,
            "could not register tray window"
        );
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        Ok(CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("Focuser"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            instance,
            None,
        )?)
    }
}

unsafe extern "system" fn default_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Forward Win32's original synchronous menu message parameters.
    if let Some(result) = unsafe { menu::message(window, message, wparam.0, lparam) } {
        return result;
    }
    if message != WM_NULL && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
        // SAFETY: Requeue the Explorer broadcast onto the outer GUI loop.
        let _ = unsafe { PostMessageW(window, RESTORE_TRAY, WPARAM(0), LPARAM(0)) };
        return LRESULT(0);
    }
    let change = lifecycle::change(message, wparam);
    if change.is_some() {
        foreground_watcher::interrupt_app_usage();
    }
    if matches!(
        change,
        Some(Change::Resume | Change::Session | Change::Clock)
    ) {
        lifecycle::request_reconcile();
    }
    if matches!(change, Some(Change::Resume | Change::Clock))
        || matches!(message, WM_DISPLAYCHANGE | WM_DPICHANGED)
    {
        // SAFETY: Defer the refresh to the owning window's outer message loop.
        let _ = unsafe { PostMessageW(window, OVERRIDES_CHANGED, WPARAM(0), LPARAM(0)) };
    }
    if matches!(change, Some(Change::Suspend | Change::Resume)) {
        return LRESULT(1);
    }
    if message == WM_ENDSESSION
        && wparam.0 != 0
        && let Err(error) = super::startup_recovery::note_exit()
    {
        tracing::warn!(%error, "Could not record Windows session shutdown");
    }
    if message == WM_CLOSE {
        // This hidden owner has no close affordance. Only authorized commands
        // or Windows session shutdown can stop the resident.
        return LRESULT(0);
    }
    if message == TRAY {
        // SAFETY: The notification owner and its extra slot live on this thread.
        unsafe {
            match tray_notification(wparam, lparam) {
                Some(TRAY_MENU) if GetWindowLongPtrW(window, POPUP_STATE) == POPUP_IDLE => {
                    SetWindowLongPtrW(window, POPUP_STATE, POPUP_QUEUED);
                    if let Err(error) =
                        PostMessageW(window, TRAY_ACTION, WPARAM(TRAY_MENU), LPARAM(0))
                    {
                        SetWindowLongPtrW(window, POPUP_STATE, POPUP_IDLE);
                        tracing::warn!(%error, "Could not queue the Focuser tray menu");
                    }
                }
                Some(OPEN) => {
                    let _ = PostMessageW(window, TRAY_ACTION, WPARAM(OPEN), LPARAM(0));
                }
                _ => {}
            }
        }
        return LRESULT(0);
    }
    if message == WM_NCDESTROY {
        super::maintenance::unadvertise(window);
    }
    // SAFETY: Win32 supplies these arguments to the window procedure.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn tray_notification(wparam: WPARAM, lparam: LPARAM) -> Option<usize> {
    let packed = lparam.0 as u32;
    let event = packed & 0xffff;
    let version_four = packed >> 16 == ICON_ID;
    if !version_four && (packed >> 16 != 0 || wparam.0 != ICON_ID as usize) {
        return None;
    }
    match event {
        WM_CONTEXTMENU if version_four => Some(TRAY_MENU),
        WM_RBUTTONUP if !version_four => Some(TRAY_MENU),
        WM_LBUTTONUP => Some(OPEN),
        event if version_four && (event == NIN_SELECT || event == (NIN_SELECT | NINF_KEY)) => {
            Some(OPEN)
        }
        _ => None,
    }
}

fn set_icon_version(icon: &NOTIFYICONDATAW) {
    let mut descriptor = *icon;
    descriptor.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    // SAFETY: Explorer reads the descriptor during this call; older shells
    // that decline version four keep using the legacy notification format.
    let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &descriptor) };
}

struct OpenPopup(HWND);

impl OpenPopup {
    fn begin(window: HWND) -> Option<Self> {
        // SAFETY: Only the owner thread changes this window's extra slot.
        unsafe {
            if GetWindowLongPtrW(window, POPUP_STATE) != POPUP_QUEUED {
                return None;
            }
            SetWindowLongPtrW(window, POPUP_STATE, POPUP_OPEN);
        }
        Some(Self(window))
    }
}

impl Drop for OpenPopup {
    fn drop(&mut self) {
        // SAFETY: The owner outlives the popup, including native modal tracking.
        unsafe { SetWindowLongPtrW(self.0, POPUP_STATE, POPUP_IDLE) };
    }
}

unsafe fn message_loop(
    window: HWND,
    icon: &mut NOTIFYICONDATAW,
    countdown: &mut TrayCountdown,
    state: &Arc<AppState>,
    #[cfg_attr(not(feature = "native-slint"), allow(unused_variables))] elevated: bool,
) -> anyhow::Result<bool> {
    #[cfg(not(feature = "native-slint"))]
    let mut dialog = None::<super::website_override::OverrideWindow>;
    #[cfg(not(feature = "native-slint"))]
    let mut websites = None;
    #[cfg(feature = "native-slint")]
    use super::slint_process::{ViewRequest, WindowProcess};
    #[cfg(feature = "native-slint")]
    let mut window_process = WindowProcess::new(elevated);
    let mut message = MSG::default();
    // SAFETY: The window, icon descriptor and message storage stay live on
    // the GUI thread for the loop. The override window owns its controls.
    unsafe {
        loop {
            #[cfg(feature = "native-slint")]
            window_process.reopen_pending(state);
            // A modal menu may dispatch the wake-up message itself. Service
            // pending opens once the outer UI loop regains control.
            show_requested_windows(|request| match request {
                WindowRequest::Websites => {
                    #[cfg(feature = "native-slint")]
                    window_process.open(state, ViewRequest::Websites);
                    #[cfg(not(feature = "native-slint"))]
                    open_websites(window, state, &mut websites);
                }
                WindowRequest::Extension => {
                    #[cfg(feature = "native-slint")]
                    window_process.open(
                        state,
                        ViewRequest::Override {
                            from_extension: true,
                        },
                    );
                    #[cfg(not(feature = "native-slint"))]
                    open_override(window, &mut dialog, override_sites(state));
                }
            });
            #[cfg(feature = "native-slint")]
            if WINDOW_OPEN_FAILED.swap(false, Ordering::Relaxed) {
                balloon(
                    icon,
                    "Could not open Focuser",
                    "Choose Open Focuser from the tray to retry. If it fails again, sign out of Windows and sign back in. Blocking is still running.",
                );
            }
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_win32().into()),
                0 => {
                    // No resident command posts WM_QUIT. It can also surface
                    // from a nested system menu loop, without authorization.
                    tracing::warn!("Ignoring unsolicited WM_QUIT on the resident tray thread");
                    continue;
                }
                _ => {}
            }
            match message.message {
                super::maintenance::SHUTDOWN | super::maintenance::UPGRADE_SHUTDOWN
                    if message.hwnd == window && elevated =>
                {
                    let upgrade = message.message == super::maintenance::UPGRADE_SHUTDOWN;
                    match super::maintenance::receive_shutdown(
                        message.wParam.0,
                        upgrade,
                        state,
                        || {
                            #[cfg(feature = "native-slint")]
                            window_process.close_for_upgrade()?;
                            Ok(())
                        },
                    ) {
                        Ok(true) => return Ok(upgrade),
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, "Ignored Focuser upgrade shutdown request")
                        }
                    }
                }
                TRAY_ACTION if message.hwnd == window => match message.wParam.0 {
                    OPEN => SHOW_WEBSITES_REQUESTED.store(true, Ordering::Relaxed),
                    TRAY_MENU => {
                        let Some(open) = OpenPopup::begin(window) else {
                            continue;
                        };
                        let (grants, now_ms) = menu_grants(state);
                        let selection = menu::open(window, icon.uID, &grants, now_ms);
                        drop(open);
                        countdown.refresh(icon, state, false);
                        if handle_menu_selection(state, icon, &grants, selection) {
                            return Ok(false);
                        }
                    }
                    _ => {}
                },
                WORKER if message.hwnd == window => {
                    if api::EXTENSION_PROMPT_REQUESTED.swap(false, Ordering::Relaxed)
                        && let Some(prompt) = api::take_browser_prompt()
                    {
                        let text = crate::saved_locale(state);
                        let (title, body, _) =
                            crate::prompt_text(crate::i18n::strings(&text), &prompt);
                        balloon(
                            icon,
                            title,
                            &body
                                .replace("{browser}", &prompt.browser)
                                .replace(
                                    "{store}",
                                    if prompt.browser.eq_ignore_ascii_case("Firefox") {
                                        "Firefox Add-ons"
                                    } else {
                                        "Chrome Web Store"
                                    },
                                )
                                .replace(
                                    "{seconds}",
                                    &prompt.closing_in_secs.unwrap_or(0).to_string(),
                                ),
                        );
                    }
                    if let Some(soon) = closing::take_prompt() {
                        balloon(
                            icon,
                            "Apps will be closed",
                            &format!(
                                "{} will close in {} min.",
                                soon.apps.join(", "),
                                soon.minutes
                            ),
                        );
                    }
                }
                OVERRIDES_CHANGED if message.hwnd == window => {
                    discard_duplicate_override_refreshes(window);
                    countdown.refresh(icon, state, false);
                }
                RESTORE_TRAY if message.hwnd == window => {
                    countdown.refresh(icon, state, true);
                }
                WM_TIMER if message.hwnd == window => match message.wParam.0 {
                    COUNTDOWN_TIMER => countdown.refresh_timer(icon, state),
                    TRAY_RETRY_TIMER => countdown.refresh(icon, state, true),
                    _ => {}
                },
                _ => {
                    #[cfg(not(feature = "native-slint"))]
                    if let Some(settings) = websites.as_mut()
                        && settings.handle(&message, state)
                    {
                        if !settings.is_open() {
                            websites = None;
                        }
                        continue;
                    }
                    #[cfg(not(feature = "native-slint"))]
                    if let Some(override_window) = dialog.as_mut()
                        && override_window.handle(&message, state)
                    {
                        if !override_window.is_open() {
                            dialog = None;
                        }
                        continue;
                    }
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

fn menu_grants(state: &AppState) -> (Vec<menu::GrantEntry>, i64) {
    let now = focuser_common::blocking_time::local_now();
    let mut grants = match (|| -> anyhow::Result<Vec<_>> {
        let mut engine = state
            .engine
            .lock()
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        engine.refresh()?;
        Ok(engine
            .active_website_overrides_by_list(now)?
            .into_iter()
            .map(|(list, grant)| menu::GrantEntry {
                list_id: list.id,
                list_name: list.name.clone(),
                grant,
            })
            .collect())
    })() {
        Ok(grants) => grants,
        Err(error) => {
            tracing::warn!(%error, "Could not load override cancellation menu entries");
            Vec::new()
        }
    };
    grants.sort_unstable_by(|a, b| {
        (&a.grant.hostname, &a.list_name, a.list_id).cmp(&(
            &b.grant.hostname,
            &b.list_name,
            b.list_id,
        ))
    });
    (grants, now.timestamp_millis())
}

fn handle_menu_selection(
    state: &AppState,
    icon: &NOTIFYICONDATAW,
    grants: &[menu::GrantEntry],
    selection: usize,
) -> bool {
    match dispatch_menu_selection(state, icon, grants, selection) {
        OPEN => SHOW_WEBSITES_REQUESTED.store(true, Ordering::Relaxed),
        QUIT => {
            match super::maintenance::protection_check(state, super::startup_recovery::note_exit) {
                Ok(()) => return true,
                Err(error) => balloon(icon, "Could not quit Focuser", &error.to_string()),
            }
        }
        _ => {}
    }
    false
}

fn dispatch_menu_selection(
    state: &AppState,
    icon: &NOTIFYICONDATAW,
    grants: &[menu::GrantEntry],
    selection: usize,
) -> usize {
    let (one, list) = match selection {
        menu::CANCEL_ALL if grants.len() > 1 => (None, None),
        menu::CANCEL_ALL => return 0,
        index if index >= menu::FIRST_GRANT => {
            let index = index - menu::FIRST_GRANT;
            if index < grants.len() {
                (Some(index), None)
            } else {
                let Some(entry) = grants.get(index - grants.len()) else {
                    return 0;
                };
                if grants
                    .iter()
                    .filter(|other| other.list_id == entry.list_id)
                    .count()
                    < 2
                {
                    return 0;
                }
                (None, Some(entry.list_id))
            }
        }
        _ => return selection,
    };
    let selected = grants.iter().enumerate().filter_map(|(index, entry)| {
        (one.is_none_or(|one| one == index) && list.is_none_or(|id| id == entry.list_id))
            .then_some((entry.list_id, &entry.grant))
    });
    if let Err(error) = state.cancel_website_overrides(selected) {
        tracing::warn!(%error, "Could not cancel Intentional Overrides");
        balloon(
            icon,
            "Could not cancel Intentional Overrides",
            &error.to_string(),
        );
    }
    0
}

enum WindowRequest {
    Websites,
    Extension,
}

fn show_requested_windows(mut show: impl FnMut(WindowRequest)) {
    if SHOW_WEBSITES_REQUESTED.swap(false, Ordering::Relaxed) {
        show(WindowRequest::Websites);
    }
    if api::SHOW_WINDOW_REQUESTED.swap(false, Ordering::Relaxed) {
        show(WindowRequest::Extension);
    }
}

pub(super) fn grant_foreground(pid: u32) {
    // Windows can refuse a handoff if this process does not own foreground
    // permission. Grant it only to the verified process handling this open.
    // SAFETY: Callers supply the PID of the authenticated resident or managed UI child.
    if let Err(error) = unsafe { AllowSetForegroundWindow(pid) } {
        tracing::debug!(pid, %error, "Windows declined the foreground handoff");
    }
}

pub(super) fn activate_window(window: HWND) {
    // SAFETY: This is called on the thread that owns the on-demand window.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        // Present the window at the top of its normal z-order on explicit
        // opens. Leave keyboard activation to SetForegroundWindow.
        if let Err(error) = SetWindowPos(
            window,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        ) {
            tracing::warn!(%error, "Could not show the Focuser window");
        }
        if GetForegroundWindow() != window && !SetForegroundWindow(window).as_bool() {
            // Respect Windows' foreground policy and make the taskbar entry
            // discoverable when a browser request cannot activate the window.
            let _ = FlashWindowEx(&FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd: window,
                dwFlags: FLASHW_TRAY,
                uCount: 3,
                dwTimeout: 0,
            });
        }
    }
}

#[cfg(not(feature = "native-slint"))]
fn open_websites(
    owner: HWND,
    state: &AppState,
    window: &mut Option<super::website_settings::WebsiteWindow>,
) {
    if let Some(window) = window.as_ref() {
        window.focus();
    } else {
        match super::website_settings::WebsiteWindow::open(owner, state) {
            Ok(settings) => *window = Some(settings),
            Err(error) => tracing::warn!(%error, "Could not open website management"),
        }
    }
}

#[cfg(not(feature = "native-slint"))]
fn override_sites(state: &AppState) -> Vec<String> {
    match state.take_website_override_offer() {
        Ok(sites) => sites.unwrap_or_default(),
        Err(error) => {
            tracing::warn!(%error, "Could not load recent blocked sites");
            Vec::new()
        }
    }
}

#[cfg(not(feature = "native-slint"))]
fn open_override(
    window: HWND,
    dialog: &mut Option<super::website_override::OverrideWindow>,
    sites: Vec<String>,
) {
    if let Some(existing) = dialog.as_ref().filter(|window| window.is_open()) {
        existing.focus();
    } else {
        match super::website_override::OverrideWindow::open(window, &sites) {
            Ok(window) => *dialog = Some(window),
            Err(error) => tracing::warn!(%error, "Could not open Intentional Override"),
        }
    }
}

fn balloon(icon: &NOTIFYICONDATAW, title: &str, body: &str) {
    let mut notice = *icon;
    notice.uFlags = NIF_INFO;
    copy_wide(&mut notice.szInfoTitle, title);
    copy_wide(&mut notice.szInfo, body);
    // SAFETY: Shell_NotifyIconW reads the descriptor during the call.
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &notice) };
}

struct TrayCountdown {
    branded: HICON,
    accent: [u8; 3],
    rendered: Option<(countdown::Digits, digits::IconSize, TrayIcon)>,
}

impl TrayCountdown {
    fn new(branded: HICON) -> Self {
        Self {
            branded,
            accent: [96, 165, 250],
            rendered: None,
        }
    }

    fn read(
        &mut self,
        icon: &mut NOTIFYICONDATAW,
        state: &AppState,
        refresh_grants: bool,
    ) -> NOTIFY_ICON_DATA_FLAGS {
        let view = if let Ok(engine) = state.engine.lock() {
            let focus = engine
                .db()
                .get_active_pomodoro_session()
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "Could not read the Focus Session for the tray");
                    None
                });
            let grants = (refresh_grants || focus.is_none()).then(|| read_grants(&engine));
            #[cfg(feature = "native-slint")]
            if refresh_grants
                && focus
                    .as_ref()
                    .is_some_and(|session| session.current_phase.is_work())
            {
                self.accent = super::slint_websites::appearance::accent_rgb();
            }
            let view = countdown::Countdown::select(
                focus.as_ref(),
                grants.as_deref().unwrap_or_default(),
                focuser_common::blocking_time::utc_now(),
                self.accent,
            );
            if let Some(grants) = grants {
                *DISPLAYED_GRANTS.lock().unwrap() = grants;
            }
            view
        } else {
            None
        };
        let (changes, next_wake) = self.apply(icon, view.as_ref());
        // SAFETY: This timer belongs to the live tray window on its UI thread.
        unsafe {
            let _ = KillTimer(icon.hWnd, COUNTDOWN_TIMER);
            if let Some(wake) = next_wake {
                let _ = SetTimer(icon.hWnd, COUNTDOWN_TIMER, wake, None);
            }
        }
        changes
    }

    fn apply(
        &mut self,
        icon: &mut NOTIFYICONDATAW,
        view: Option<&countdown::Countdown>,
    ) -> (NOTIFY_ICON_DATA_FLAGS, Option<u32>) {
        let wake = view.and_then(|view| {
            let wake = view.wake_in_ms.clamp(1, i64::from(USER_TIMER_MAXIMUM)) as u32;
            let size = digits::IconSize::for_taskbar();
            if self
                .rendered
                .as_ref()
                .is_none_or(|(digits, rendered_size, _)| {
                    *digits != view.digits || *rendered_size != size
                })
            {
                self.rendered = match TrayIcon::countdown(&view.digits, size) {
                    Ok(icon) => Some((view.digits.clone(), size, icon)),
                    Err(error) => {
                        tracing::warn!(%error, "Could not render the tray countdown");
                        None
                    }
                };
            }
            // Retry after a transient native allocation failure.
            if self.rendered.is_none() {
                Some(if view.wake_in_ms == 0 {
                    2_000
                } else {
                    wake.min(2_000)
                })
            } else {
                (view.wake_in_ms > 0).then_some(wake)
            }
        });
        if view.is_none() {
            self.rendered = None;
        }

        let mut tip = [0; 128];
        copy_wide(
            &mut tip,
            view.as_ref().map_or("Focuser", |view| &view.tooltip),
        );
        let mut changes = NOTIFY_ICON_DATA_FLAGS::default();
        if tip != icon.szTip {
            icon.szTip = tip;
            changes |= NIF_TIP;
        }
        let handle = self
            .rendered
            .as_ref()
            .map_or(self.branded, |(_, _, icon)| icon.0);
        if handle != icon.hIcon {
            icon.hIcon = handle;
            changes |= NIF_ICON;
        }
        (changes, wake)
    }

    fn refresh(&mut self, icon: &mut NOTIFYICONDATAW, state: &AppState, restore: bool) {
        let changes = self.read(icon, state, true);
        self.publish(icon, changes, restore);
    }

    fn refresh_timer(&mut self, icon: &mut NOTIFYICONDATAW, state: &AppState) {
        let changes = self.read(icon, state, false);
        self.publish(icon, changes, false);
    }

    fn publish(&self, icon: &NOTIFYICONDATAW, changes: NOTIFY_ICON_DATA_FLAGS, restore: bool) {
        // SAFETY: The descriptor and any icon it references are valid for the
        // call. Explorer copies the icon and does not own our handles.
        unsafe {
            if restore {
                if Shell_NotifyIconW(NIM_ADD, icon).as_bool()
                    || Shell_NotifyIconW(NIM_MODIFY, icon).as_bool()
                {
                    set_icon_version(icon);
                    let _ = KillTimer(icon.hWnd, TRAY_RETRY_TIMER);
                    return;
                }
            } else if changes == NOTIFY_ICON_DATA_FLAGS::default() {
                return;
            } else if Shell_NotifyIconW(
                NIM_MODIFY,
                &NOTIFYICONDATAW {
                    uFlags: if changes.contains(NIF_TIP) {
                        changes | NIF_SHOWTIP
                    } else {
                        changes
                    },
                    ..*icon
                },
            )
            .as_bool()
            {
                return;
            }
            // Leave the desired descriptor ready for Explorer recovery.
            let _ = SetTimer(icon.hWnd, TRAY_RETRY_TIMER, 2_000, None);
        }
    }
}

struct TrayIcon(HICON);

impl TrayIcon {
    fn load() -> anyhow::Result<Self> {
        let ico = include_bytes!("../../icons/icon.ico");
        let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
        // SAFETY: This queries Windows for the system tray icon dimensions.
        let (width, height) =
            unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
        let entry = ico[6..]
            .chunks_exact(16)
            .take(count)
            .min_by_key(|entry| {
                let size = if entry[0] == 0 {
                    256
                } else {
                    i32::from(entry[0])
                };
                (size < width, size.abs_diff(width))
            })
            .ok_or_else(|| anyhow::anyhow!("Focuser icon has no images"))?;
        let length = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let image = ico
            .get(offset..offset.saturating_add(length))
            .ok_or_else(|| anyhow::anyhow!("Focuser icon image is truncated"))?;
        // CreateIconFromResourceEx requires DWORD alignment. Image offsets in
        // an ICO file are byte offsets and need not be aligned.
        let mut aligned = vec![0u32; image.len().div_ceil(size_of::<u32>())];
        // SAFETY: The u32 allocation is initialized, aligned, uniquely borrowed,
        // and large enough for this byte slice. Every bit pattern is a valid u32.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(aligned.as_mut_ptr().cast::<u8>(), image.len())
        };
        bytes.copy_from_slice(image);
        // SAFETY: The buffer contains an aligned, complete PNG icon resource.
        // Without LR_SHARED the returned icon belongs to this caller.
        Ok(Self(unsafe {
            CreateIconFromResourceEx(bytes, true, 0x0003_0000, width, height, LR_DEFAULTCOLOR)
        }?))
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        // SAFETY: This handle was created without LR_SHARED and is owned here.
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

fn copy_wide(dest: &mut [u16], text: &str) {
    dest.fill(0);
    let mut used = 0;
    for ch in text.chars() {
        let units = ch.len_utf16();
        if used + units >= dest.len() {
            break;
        }
        ch.encode_utf16(&mut dest[used..used + units]);
        used += units;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        time::Duration,
    };

    fn next_message(window: HWND, kind: u32) -> MSG {
        let mut msg = MSG::default();
        // SAFETY: The test owns this window on the calling thread.
        assert!(unsafe { PeekMessageW(&mut msg, window, kind, kind, PM_REMOVE) }.as_bool());
        msg
    }

    #[test]
    fn tray_keyboard_notifications_and_legacy_mouse_dispatch_once() {
        let legacy = |event| tray_notification(WPARAM(ICON_ID as usize), LPARAM(event as isize));
        let current = |event| {
            tray_notification(
                WPARAM(0xff00_0002),
                LPARAM(((ICON_ID << 16) | event) as isize),
            )
        };
        assert_eq!(legacy(WM_RBUTTONUP), Some(TRAY_MENU));
        assert_eq!(legacy(WM_LBUTTONUP), Some(OPEN));
        assert_eq!(current(WM_CONTEXTMENU), Some(TRAY_MENU));
        assert_eq!(current(WM_RBUTTONUP), None);
        assert_eq!(current(NIN_SELECT), Some(OPEN));
        assert_eq!(current(NIN_SELECT | NINF_KEY), Some(OPEN));
        assert_eq!(
            tray_notification(WPARAM(2), LPARAM(WM_RBUTTONUP as isize)),
            None
        );
    }

    #[test]
    fn rapid_tray_requests_coalesce_before_open_and_during_modal_dispatch() {
        let class = w!("FocuserTrayCoalescingTest");
        // SAFETY: This thread owns the test window, class and message queue.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            let window = create_tray_window(instance, class).unwrap();
            let click = || {
                SendMessageW(
                    window,
                    TRAY,
                    WPARAM(0),
                    LPARAM(((ICON_ID << 16) | WM_CONTEXTMENU) as isize),
                );
            };
            for _ in 0..64 {
                click();
            }
            assert_eq!(next_message(window, TRAY_ACTION).wParam.0, TRAY_MENU);
            let popup = OpenPopup::begin(window).unwrap();
            for _ in 0..64 {
                click();
            }
            let mut queued = MSG::default();
            assert!(
                !PeekMessageW(&mut queued, window, TRAY_ACTION, TRAY_ACTION, PM_REMOVE).as_bool()
            );
            assert!(OpenPopup::begin(window).is_none());

            SendMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(IsWindow(window).as_bool());
            drop(popup);
            assert!(OpenPopup::begin(window).is_none());
            click();
            assert_eq!(next_message(window, TRAY_ACTION).wParam.0, TRAY_MENU);
            drop(OpenPopup::begin(window).unwrap());

            DestroyWindow(window).unwrap();
            UnregisterClassW(class, instance).unwrap();
        }
    }

    #[test]
    fn menu_commands_cancel_only_the_selected_grants_and_keep_quit_protected() {
        use focuser_common::types::{BlockList, IntentionalOverride, Protection, WebsiteRule};
        use focuser_core::intentional_override::{OverrideReply, OverrideRequest};

        let db = focuser_core::Database::open_in_memory().unwrap();
        let answer_hash = IntentionalOverride::hash_answer("Work").unwrap();
        let now = chrono::Utc::now();
        let lists = ["Focus", "Study", "Work"].map(|name| {
            let mut list = BlockList::new(name);
            list.websites.push(WebsiteRule::domain("example.test"));
            if name == "Study" {
                list.websites.push(WebsiteRule::domain("more.test"));
                list.websites.push(WebsiteRule::domain("other.test"));
            }
            list.intentional_override = Some(IntentionalOverride {
                enabled: true,
                question: "Why?".into(),
                answer_hash: answer_hash.clone(),
            });
            list.protection = Some(Protection {
                prevent_service_stop: true,
                prevent_uninstall: false,
                prevent_modification: false,
                started_at: now,
                expires_at: Some(now + chrono::Duration::minutes(30)),
            });
            db.create_block_list(&list).unwrap();
            list.id
        });
        let state = AppState::new_headless(BlockEngine::new(db).unwrap());
        let url = "https://example.test/";
        for (id, url) in lists.into_iter().map(|id| (id, url)).chain([
            (lists[1], "https://more.test/"),
            (lists[1], "https://other.test/"),
        ]) {
            let OverrideReply::Verified { ticket } = state
                .website_override(OverrideRequest::answer(url.into(), id, "Work".into()))
                .unwrap()
            else {
                panic!("expected an authorized override ticket");
            };
            assert!(matches!(
                state
                    .website_override(OverrideRequest::grant(url.into(), id, ticket, "1".into()),)
                    .unwrap(),
                OverrideReply::Granted
            ));
        }
        let (grants, _) = menu_grants(&state);
        assert_eq!(grants.len(), 5);
        let icon = NOTIFYICONDATAW::default();
        assert!(!handle_menu_selection(&state, &icon, &grants, 0));
        assert!(!handle_menu_selection(&state, &icon, &grants, QUIT));
        assert_eq!(
            dispatch_menu_selection(&state, &icon, &grants, menu::FIRST_GRANT + 2 * grants.len()),
            0
        );
        assert_eq!(menu_grants(&state).0.len(), 5);
        assert_eq!(
            dispatch_menu_selection(&state, &icon, &grants, menu::FIRST_GRANT + 1),
            0
        );
        let (remaining, _) = menu_grants(&state);
        assert_eq!(remaining.len(), 4);
        let study = remaining
            .iter()
            .position(|entry| entry.list_id == lists[1])
            .unwrap();
        assert_eq!(
            dispatch_menu_selection(
                &state,
                &icon,
                &remaining,
                menu::FIRST_GRANT + remaining.len() + study
            ),
            0
        );
        let (remaining, _) = menu_grants(&state);
        assert_eq!(remaining.len(), 2);
        assert!(
            remaining
                .iter()
                .all(|entry| entry.list_id != grants[1].list_id)
        );
        assert_eq!(
            dispatch_menu_selection(&state, &icon, &remaining, menu::CANCEL_ALL),
            0
        );
        assert!(menu_grants(&state).0.is_empty());
        assert_eq!(
            dispatch_menu_selection(&state, &icon, &remaining, QUIT),
            QUIT
        );
        assert!(
            super::super::maintenance::protection_check(&state, || panic!(
                "menu dispatch cannot authorize a protected exit"
            ),)
            .is_err()
        );
    }

    #[test]
    fn queued_override_notifications_share_one_tray_refresh() {
        // SAFETY: This test owns the window and its queue on this thread.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            for _ in 0..3 {
                PostMessageW(window, OVERRIDES_CHANGED, WPARAM(0), LPARAM(0)).unwrap();
            }
            PostMessageW(window, RESTORE_TRAY, WPARAM(0), LPARAM(0)).unwrap();
            next_message(window, OVERRIDES_CHANGED);
            discard_duplicate_override_refreshes(window);
            let mut remaining = MSG::default();
            assert!(
                !PeekMessageW(
                    &mut remaining,
                    window,
                    OVERRIDES_CHANGED,
                    OVERRIDES_CHANGED,
                    PM_NOREMOVE
                )
                .as_bool()
            );
            next_message(window, RESTORE_TRAY);
            DestroyWindow(window).unwrap();
        }
    }

    #[test]
    fn countdown_tray_icon_lifecycle() {
        use focuser_core::intentional_override::SiteGrant;

        let brand = TrayIcon::load().unwrap();
        let mut tray = TrayCountdown::new(brand.0);
        let mut icon = NOTIFYICONDATAW {
            hIcon: brand.0,
            ..Default::default()
        };
        let view_at = |now, later| {
            countdown::Countdown::new(
                &[
                    SiteGrant {
                        hostname: "soon.test".into(),
                        expires_at_ms: 30_000,
                    },
                    SiteGrant {
                        hostname: "later.test".into(),
                        expires_at_ms: later,
                    },
                ],
                now,
            )
        };

        assert_eq!(tray.apply(&mut icon, None), (NIF_TIP, None));
        let thirty = view_at(0, 200_000);
        assert_eq!(
            tray.apply(&mut icon, thirty.as_ref()),
            (NIF_ICON | NIF_TIP, Some(1_000))
        );
        let first = icon.hIcon;
        assert_ne!(first, brand.0);
        assert_eq!(
            tray.apply(&mut icon, thirty.as_ref()).0,
            NOTIFY_ICON_DATA_FLAGS::default()
        );
        assert_eq!(icon.hIcon, first);

        let tooltip_changed = view_at(0, 300_000);
        assert_eq!(tray.apply(&mut icon, tooltip_changed.as_ref()).0, NIF_TIP);
        assert_eq!(icon.hIcon, first);

        let red = view_at(20_000, 300_000);
        assert_eq!(tray.apply(&mut icon, red.as_ref()).0, NIF_ICON | NIF_TIP);
        let second = icon.hIcon;
        assert_ne!(second, first);
        // SAFETY: CopyIcon can validate a handle without dereferencing it.
        assert!(unsafe { CopyIcon(first) }.map(TrayIcon).is_err());

        let expired = view_at(300_000, 300_000);
        assert_eq!(
            tray.apply(&mut icon, expired.as_ref()),
            (NIF_ICON | NIF_TIP, None)
        );
        assert_eq!(icon.hIcon, brand.0);
        assert!(unsafe { CopyIcon(second) }.map(TrayIcon).is_err());
        assert_eq!(String::from_utf16_lossy(&icon.szTip[..7]), "Focuser");
        assert_eq!(icon.szTip[7], 0);
        assert_eq!(
            tray.apply(&mut icon, None),
            (NOTIFY_ICON_DATA_FLAGS::default(), None)
        );
    }

    #[test]
    fn only_a_cold_start_that_needs_consent_releases_the_listener_for_handoff() -> anyhow::Result<()>
    {
        use std::net::TcpListener;

        assert!(
            finish_direct_start(
                None,
                || panic!("existing instance"),
                || panic!("unexpected prompt")
            )?
            .is_none()
        );

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let listener =
            finish_direct_start(Some(listener), || Ok(false), || panic!("unexpected prompt"))?
                .expect("keep the ordinary listener when consent is unnecessary");
        assert_eq!(listener.local_addr()?, address);
        assert!(
            finish_direct_start(
                Some(listener),
                || Ok(true),
                || {
                    let _replacement = TcpListener::bind(address)?;
                    Ok(())
                }
            )?
            .is_none()
        );
        Ok(())
    }

    #[cfg(not(feature = "native-slint"))]
    fn verify_window(hwnd: HWND, owner: HWND, branded: HICON) {
        // SAFETY: The on-demand window is alive and owned by this thread.
        unsafe {
            assert_eq!(GetClassLongPtrW(hwnd, GCLP_HICON), branded.0 as usize);
            assert_eq!(
                GetWindowThreadProcessId(hwnd, None),
                GetWindowThreadProcessId(owner, None)
            );
            assert!(IsWindowVisible(hwnd).as_bool());
            let _ = ShowWindow(hwnd, SW_HIDE);
            activate_window(hwnd);
            assert!(IsWindowVisible(hwnd).as_bool());
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            assert!(IsIconic(hwnd).as_bool());
            activate_window(hwnd);
            assert!(!IsIconic(hwnd).as_bool());
            assert_eq!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
                0
            );
            assert_ne!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_APPWINDOW.0,
                0
            );
        }
    }

    #[test]
    fn native_tray_dispatches_shell_and_http_events() {
        // SAFETY: The test registers and dispatches the test windows on this thread.
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let window = create_tray_window(instance, w!("FocuserNativeTray")).unwrap();
        #[cfg(not(feature = "native-slint"))]
        let branded = window_icon(instance).expect("executable contains the Focuser icon");
        #[cfg(not(feature = "native-slint"))]
        super::super::website_settings::register_for_test(instance);
        #[cfg(not(feature = "native-slint"))]
        super::super::website_override::register_for_test(instance);
        let _icon = TrayIcon::load().unwrap();
        // SAFETY: These simulate the notifications on our test window without
        // putting the machine to sleep or changing the session or clock.
        unsafe {
            use super::super::lifecycle::take_reconcile_request;
            assert!(!take_reconcile_request());
            SendMessageW(
                window,
                WM_POWERBROADCAST,
                WPARAM(PBT_APMSUSPEND as _),
                LPARAM(0),
            );
            assert!(!take_reconcile_request());
            for event in [PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND] {
                SendMessageW(window, WM_POWERBROADCAST, WPARAM(event as _), LPARAM(0));
            }
            assert!(take_reconcile_request());
            assert!(!take_reconcile_request());
            SendMessageW(
                window,
                WM_WTSSESSION_CHANGE,
                WPARAM(WTS_SESSION_UNLOCK as _),
                LPARAM(0),
            );
            assert!(take_reconcile_request());
            SendMessageW(window, WM_TIMECHANGE, WPARAM(0), LPARAM(0));
            assert!(take_reconcile_request());
        }
        discard_duplicate_override_refreshes(window);
        // SAFETY: All messages use scalar parameters and the test owns the window.
        unsafe {
            for input in [WM_LBUTTONUP, WM_LBUTTONDBLCLK] {
                SendMessageW(
                    window,
                    TRAY,
                    WPARAM(ICON_ID as usize),
                    LPARAM(input as isize),
                );
            }
            PostMessageW(
                window,
                TRAY,
                WPARAM(ICON_ID as usize),
                LPARAM(WM_RBUTTONUP as isize),
            )
            .unwrap();
        }
        let click = next_message(window, TRAY_ACTION).wParam.0;
        assert_eq!(click, OPEN);

        // SAFETY: This is the posted notification retrieved above.
        unsafe { DispatchMessageW(&next_message(window, TRAY)) };
        assert_eq!(next_message(window, TRAY_ACTION).wParam.0, TRAY_MENU);

        use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
        let db = focuser_core::Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("example.test"));
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why?".into(),
            answer_hash: IntentionalOverride::hash_answer("Work").unwrap(),
        });
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let api_state = Arc::clone(&state);
        std::thread::spawn(move || api::serve(server, api_state));
        RECEIVER.store(window.0 as isize, Ordering::Relaxed);
        #[cfg(not(feature = "native-slint"))]
        let mut settings = None;
        #[cfg(not(feature = "native-slint"))]
        let mut override_dialog = None;
        let mut blocked = TcpStream::connect(address).unwrap();
        blocked
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let body = r#"{"domain":"example.test","tracking_key":"example.test"}"#;
        write!(
            blocked,
            "POST /api/blocked HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        blocked.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        show_requested_windows(|_| panic!("a blocked website must not open a window"));

        for (request, is_get) in [
            ("GET /api/show HTTP/1.0\r\n\r\n", true),
            (
                "POST /api/show HTTP/1.1\r\nOrigin: chrome-extension://jpnhbpbcmagoonmaleppldmcnaibkbmj\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
                false,
            ),
            (
                "POST /api/show HTTP/1.1\r\nOrigin: moz-extension://12345678-1234-4321-1234-123456789abc\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
                false,
            ),
        ] {
            let mut client = TcpStream::connect(address).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            client.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"));
            next_message(window, WORKER);
            let mut activations = 0;
            show_requested_windows(|request| {
                activations += 1;
                match request {
                    WindowRequest::Websites => {
                        assert!(is_get);
                        #[cfg(not(feature = "native-slint"))]
                        open_websites(window, &state, &mut settings);
                    }
                    WindowRequest::Extension => {
                        assert!(!is_get);
                        #[cfg(not(feature = "native-slint"))]
                        open_override(window, &mut override_dialog, override_sites(&state));
                    }
                }
            });
            assert_eq!(activations, 1);
            #[cfg(not(feature = "native-slint"))]
            {
                let hwnd = if is_get {
                    assert!(override_dialog.is_none());
                    settings.as_ref().unwrap().hwnd()
                } else {
                    override_dialog.as_ref().unwrap().hwnd()
                };
                verify_window(hwnd, window, branded);
            }
        }
        RECEIVER.store(0, Ordering::Relaxed);
        #[cfg(not(feature = "native-slint"))]
        {
            drop(settings);
            drop(override_dialog);
        }
        // SAFETY: The test no longer uses the hidden owner.
        unsafe { DestroyWindow(window).unwrap() };
    }
}
