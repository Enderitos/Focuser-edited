//! The hidden tray window owns the message loop. Enforcement workers share the
//! same app context and never depend on a settings window.
mod countdown;
mod digits;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
};

use focuser_core::{BlockEngine, intentional_override::SiteGrant};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

use crate::{AppState, api, autostart, blocker, closing, foreground_watcher, machine_install};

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
const WEBSITES: usize = 3;
#[cfg(feature = "native-slint")]
const WEBSITES_PREVIEW: usize = 4;
#[cfg(feature = "native-slint")]
const PRIMARY_WEBSITES: usize = WEBSITES_PREVIEW;
#[cfg(not(feature = "native-slint"))]
const PRIMARY_WEBSITES: usize = WEBSITES;
static RECEIVER: AtomicIsize = AtomicIsize::new(0);
static SHOW_WEBSITES_REQUESTED: AtomicBool = AtomicBool::new(false);
// Compared on the existing blocker refresh, including when a grant appears
// and is revoked between refreshes but the tray has already displayed it.
static DISPLAYED_GRANTS: Mutex<Vec<SiteGrant>> = Mutex::new(Vec::new());

pub(crate) fn overrides_changed(engine: &BlockEngine) -> bool {
    let current = read_grants(engine);
    *DISPLAYED_GRANTS.lock().unwrap() != current
}

fn read_grants(engine: &BlockEngine) -> Vec<SiteGrant> {
    engine
        .active_website_overrides(chrono::Local::now())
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

pub fn run(elevated: bool) -> anyhow::Result<()> {
    use super::{maintenance, startup_recovery};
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
        let window = create_tray_window(instance)?;
        if elevated && let Err(error) = maintenance::advertise(window) {
            tracing::warn!(%error, "Could not advertise Focuser upgrade shutdown");
        }
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: icon_handle,
            ..Default::default()
        };
        let mut countdown = TrayCountdown::new(icon_handle);
        countdown.read(&mut icon, &state);
        RECEIVER.store(window.0 as isize, Ordering::Relaxed);
        if !Shell_NotifyIconW(NIM_ADD, &icon).as_bool() {
            tracing::warn!("Tray is unavailable, waiting for Explorer");
            let _ = SetTimer(window, TRAY_RETRY_TIMER, 2_000, None);
        }

        let api_state = Arc::clone(&state);
        std::thread::spawn(move || api::serve(listener, api_state));
        let blocking_state = Arc::clone(&state);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let blocker = std::thread::spawn(move || {
            blocker::run_blocking_loop(blocking_state, Some(worker_stop))
        });
        let foreground_state = Arc::clone(&state);
        std::thread::spawn(move || foreground_watcher::run_foreground_watcher(foreground_state));

        #[cfg(feature = "native-slint")]
        if !login {
            // Scheduled startup and watchdog recovery both pass --autostart.
            request_websites();
        }
        let result = message_loop(window, &mut icon, &mut countdown, &state, elevated);
        stop.store(true, Ordering::Release);
        blocker.thread().unpark();
        let _ = blocker.join();
        if let Err(error) = blocker::remove_hosts_blocks() {
            tracing::warn!(%error, "Could not clean up the hosts file");
        }
        RECEIVER.store(0, Ordering::Relaxed);
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
        let _ = DestroyWindow(window);
        result
    }
}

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

fn create_tray_window(instance: HINSTANCE) -> anyhow::Result<HWND> {
    // SAFETY: The owning UI thread registers the class and creates the window.
    unsafe {
        let class = w!("FocuserNativeTray");
        let window_class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(default_window_proc),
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
    if message != WM_NULL && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
        // SAFETY: Requeue the Explorer broadcast onto the outer GUI loop.
        let _ = unsafe { PostMessageW(window, RESTORE_TRAY, WPARAM(0), LPARAM(0)) };
        return LRESULT(0);
    }
    if matches!(message, WM_TIMECHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED) {
        // SAFETY: Defer the refresh to the owning window's outer message loop.
        let _ = unsafe { PostMessageW(window, OVERRIDES_CHANGED, WPARAM(0), LPARAM(0)) };
    }
    if message == WM_ENDSESSION && wparam.0 != 0 {
        super::startup_recovery::note_exit();
    }
    if message == TRAY {
        // Sent messages arrive directly here. Posted ones reach here via
        // DispatchMessageW. Defer actions in both cases to the outer loop.
        if wparam.0 == ICON_ID as usize {
            let action = match lparam.0 as u32 {
                WM_RBUTTONUP => TRAY_MENU,
                WM_LBUTTONUP => PRIMARY_WEBSITES,
                _ => return LRESULT(0),
            };
            // SAFETY: Post only the scalar action to this same window.
            let _ = unsafe { PostMessageW(window, TRAY_ACTION, WPARAM(action), LPARAM(0)) };
        }
        return LRESULT(0);
    }
    if message == WM_CLOSE {
        return LRESULT(0);
    }
    if message == WM_NCDESTROY {
        super::maintenance::unadvertise(window);
    }
    // SAFETY: Win32 supplies these arguments to the window procedure.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe fn message_loop(
    window: HWND,
    icon: &mut NOTIFYICONDATAW,
    countdown: &mut TrayCountdown,
    state: &Arc<AppState>,
    #[cfg_attr(not(feature = "native-slint"), allow(unused_variables))] elevated: bool,
) -> anyhow::Result<()> {
    #[cfg(not(feature = "native-slint"))]
    let mut dialog = None::<super::website_override::OverrideWindow>;
    let mut websites = None::<super::website_settings::WebsiteWindow>;
    #[cfg(feature = "native-slint")]
    use super::{
        slint_backend::ClassicRequest,
        slint_process::{Preview, ViewRequest},
        website_settings::ClassicPage,
    };
    #[cfg(feature = "native-slint")]
    let mut preview = Preview::new(elevated);
    let mut message = MSG::default();
    // SAFETY: The window, icon descriptor and message storage stay live on
    // the GUI thread for the loop. The override window owns its controls.
    unsafe {
        loop {
            // A modal menu may dispatch the wake-up message itself. Service
            // pending opens once the outer UI loop regains control.
            show_requested_windows(|request| match request {
                WindowRequest::Websites(action) => match action {
                    #[cfg(feature = "native-slint")]
                    WEBSITES_PREVIEW => preview.open(state, ViewRequest::Websites),
                    WEBSITES => open_websites(window, state, &mut websites),
                    _ => unreachable!("unexpected primary Websites action"),
                },
                WindowRequest::Extension => {
                    #[cfg(feature = "native-slint")]
                    preview.open(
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
            {
                for request in preview.classic_requests() {
                    open_websites(window, state, &mut websites);
                    if let ClassicRequest::Schedule(list) = request
                        && let Some(classic) = &mut websites
                    {
                        classic.open_from_modern(state, list, ClassicPage::Schedule);
                    }
                }
            }
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_win32().into()),
                0 => {
                    super::startup_recovery::note_exit();
                    return Ok(());
                }
                _ => {}
            }
            match message.message {
                super::maintenance::SHUTDOWN if message.hwnd == window && elevated => {
                    match super::maintenance::receive_shutdown(message.wParam.0, state, || {
                        #[cfg(feature = "native-slint")]
                        preview.close_for_upgrade()?;
                        Ok(())
                    }) {
                        Ok(true) => return Ok(()),
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, "Ignored Focuser upgrade shutdown request")
                        }
                    }
                }
                TRAY_ACTION if message.hwnd == window => {
                    let action = if message.wParam.0 == TRAY_MENU {
                        let selection = tray_menu(window);
                        // The menu's modal loop may consume timer or change messages.
                        countdown.refresh(icon, state, false);
                        selection
                    } else {
                        message.wParam.0
                    };
                    match action {
                        #[cfg(not(feature = "native-slint"))]
                        OPEN => open_override(window, &mut dialog, override_sites(state)),
                        #[cfg(feature = "native-slint")]
                        OPEN => preview.open(
                            state,
                            ViewRequest::Override {
                                from_extension: false,
                            },
                        ),
                        WEBSITES => open_websites(window, state, &mut websites),
                        #[cfg(feature = "native-slint")]
                        WEBSITES_PREVIEW => preview.open(state, ViewRequest::Websites),
                        QUIT => {
                            if let Some(reason) = crate::quit_blocked_by(state) {
                                balloon(icon, "Focuser is locked", &reason);
                            } else if state.engine.is_poisoned() {
                                balloon(
                                    icon,
                                    "Could not quit Focuser",
                                    "The lock state could not be read.",
                                );
                            } else {
                                super::startup_recovery::note_exit();
                                return Ok(());
                            }
                        }
                        _ => {}
                    }
                }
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
                    countdown.refresh(icon, state, false);
                }
                RESTORE_TRAY if message.hwnd == window => {
                    countdown.refresh(icon, state, true);
                }
                WM_TIMER if message.hwnd == window => match message.wParam.0 {
                    COUNTDOWN_TIMER => countdown.refresh(icon, state, false),
                    TRAY_RETRY_TIMER => countdown.refresh(icon, state, true),
                    _ => {}
                },
                _ => {
                    if let Some(settings) = websites.as_mut()
                        && settings.handle(&message, state)
                    {
                        #[cfg(feature = "native-slint")]
                        if let Some(list) = settings.take_override_settings_request() {
                            preview.open(state, ViewRequest::OverrideSettings(list));
                        }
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

enum WindowRequest {
    Websites(usize),
    Extension,
}

fn show_requested_windows(mut show: impl FnMut(WindowRequest)) {
    if SHOW_WEBSITES_REQUESTED.swap(false, Ordering::Relaxed) {
        show(WindowRequest::Websites(PRIMARY_WEBSITES));
    }
    if api::SHOW_WINDOW_REQUESTED.swap(false, Ordering::Relaxed) {
        show(WindowRequest::Extension);
    }
}

pub(super) fn grant_foreground(pid: u32) {
    // Windows can refuse a handoff if this process does not own foreground
    // permission. Grant it only to the verified process handling this open.
    // SAFETY: Callers supply the PID of the authenticated resident or managed UI child.
    let _ = unsafe { AllowSetForegroundWindow(pid) };
}

pub(super) fn activate_window(window: HWND) {
    // SAFETY: This is called on the thread that owns the on-demand window.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        // Show explicitly. The first ShowWindow call can inherit a hidden
        // show state from the process launcher.
        if let Err(error) = SetWindowPos(
            window,
            None,
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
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

unsafe fn tray_menu(window: HWND) -> usize {
    // SAFETY: The menu is owned here and destroyed after tracking returns.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let _ = AppendMenuW(menu, MF_STRING, WEBSITES, w!("Manage websites"));
        #[cfg(feature = "native-slint")]
        let _ = AppendMenuW(menu, MF_STRING, WEBSITES_PREVIEW, w!("Websites preview"));
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Intentional Override"));
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            window,
            None,
        )
        .0 as usize;
        let _ = PostMessageW(window, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        selected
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
    rendered: Option<(countdown::Digits, digits::IconSize, TrayIcon)>,
}

impl TrayCountdown {
    fn new(branded: HICON) -> Self {
        Self {
            branded,
            rendered: None,
        }
    }

    fn read(&mut self, icon: &mut NOTIFYICONDATAW, state: &AppState) -> NOTIFY_ICON_DATA_FLAGS {
        let view = if let Ok(engine) = state.engine.lock() {
            let grants = read_grants(&engine);
            let view = countdown::Countdown::new(&grants, chrono::Utc::now().timestamp_millis());
            *DISPLAYED_GRANTS.lock().unwrap() = grants;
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
        let wake = view.map(|view| {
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
            if self.rendered.is_some() {
                wake
            } else {
                wake.min(2_000)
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
        let changes = self.read(icon, state);
        // SAFETY: The descriptor and any icon it references are valid for the
        // call. Explorer copies the icon and does not own our handles.
        unsafe {
            if restore {
                if Shell_NotifyIconW(NIM_ADD, icon).as_bool()
                    || Shell_NotifyIconW(NIM_MODIFY, icon).as_bool()
                {
                    let _ = KillTimer(icon.hWnd, TRAY_RETRY_TIMER);
                    return;
                }
            } else if changes == NOTIFY_ICON_DATA_FLAGS::default() {
                return;
            } else if Shell_NotifyIconW(
                NIM_MODIFY,
                &NOTIFYICONDATAW {
                    uFlags: changes,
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
        let window = create_tray_window(instance).unwrap();
        let branded = window_icon(instance).expect("executable contains the Focuser icon");
        super::super::website_settings::register_for_test(instance);
        #[cfg(not(feature = "native-slint"))]
        super::super::website_override::register(instance).unwrap();
        let _icon = TrayIcon::load().unwrap();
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
        #[cfg(feature = "native-slint")]
        assert_eq!(click, WEBSITES_PREVIEW);
        #[cfg(not(feature = "native-slint"))]
        assert_eq!(click, WEBSITES);

        // SAFETY: This is the posted notification retrieved above.
        unsafe { DispatchMessageW(&next_message(window, TRAY)) };
        assert_eq!(next_message(window, TRAY_ACTION).wParam.0, TRAY_MENU);

        let state = Arc::new(AppState::new_headless(
            focuser_core::BlockEngine::new(focuser_core::Database::open_in_memory().unwrap())
                .unwrap(),
        ));
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let api_state = Arc::clone(&state);
        std::thread::spawn(move || api::serve(server, api_state));
        RECEIVER.store(window.0 as isize, Ordering::Relaxed);
        let mut settings = None;
        #[cfg(not(feature = "native-slint"))]
        let mut override_dialog = None;
        for (request, is_get) in [
            ("GET /api/show HTTP/1.0\r\n\r\n", true),
            (
                "POST /api/show HTTP/1.1\r\nOrigin: chrome-extension://official\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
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
                    WindowRequest::Websites(action) => {
                        assert!(is_get);
                        assert_eq!(
                            action, click,
                            "existing-instance activation must match the tray click"
                        );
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
        // Exercise the classic editor directly in Slint builds. Hosted runners
        // without an unelevated shell cannot exercise the real Slint child here.
        #[cfg(feature = "native-slint")]
        {
            assert!(settings.is_none());
            open_websites(window, &state, &mut settings);
            verify_window(settings.as_ref().unwrap().hwnd(), window, branded);
        }

        RECEIVER.store(0, Ordering::Relaxed);
        drop(settings);
        #[cfg(not(feature = "native-slint"))]
        drop(override_dialog);
        // SAFETY: The test no longer uses the hidden owner.
        unsafe { DestroyWindow(window).unwrap() };
    }
}
