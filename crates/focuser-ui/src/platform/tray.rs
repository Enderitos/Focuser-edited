//! The hidden tray window owns the message loop. Enforcement workers share the
//! same app context and never depend on a settings window.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
};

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
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
const TRAY_RETRY_TIMER: usize = 1;
const TRAY_MENU: usize = 0;
const OPEN: usize = 1;
const QUIT: usize = 2;
const WEBSITES: usize = 3;
#[cfg(feature = "native-slint")]
const WEBSITES_PREVIEW: usize = 4;
static RECEIVER: AtomicIsize = AtomicIsize::new(0);
static SHOW_WEBSITES_REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn request_websites() {
    SHOW_WEBSITES_REQUESTED.store(true, Ordering::Relaxed);
    notify();
}

pub fn notify() {
    let window = RECEIVER.load(Ordering::Relaxed);
    if window != 0 {
        // SAFETY: The window belongs to this process. A late post may fail at shutdown.
        if let Err(error) = unsafe { PostMessageW(HWND(window as _), WORKER, WPARAM(0), LPARAM(0)) }
        {
            tracing::warn!(%error, "Could not notify the tray thread");
        }
    }
}

pub fn run(elevated: bool) -> anyhow::Result<()> {
    if elevated {
        machine_install::require_machine_binary(false)?;
    }

    let login = crate::launched_at_login(&std::env::args().collect::<Vec<_>>());
    // A legacy Run entry may race the protected scheduled task at sign-in.
    if login && !elevated && autostart::scheduled_start_enabled() {
        return Ok(());
    }

    let Some(listener) = super::instance::bind_api(login, elevated)? else {
        return Ok(());
    };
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
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: icon_handle,
            ..Default::default()
        };
        copy_wide(&mut icon.szTip, "Focuser");
        if !Shell_NotifyIconW(NIM_ADD, &icon).as_bool() {
            tracing::warn!("Tray is unavailable, waiting for Explorer");
            let _ = SetTimer(window, TRAY_RETRY_TIMER, 2_000, None);
        }
        RECEIVER.store(window.0 as isize, Ordering::Relaxed);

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

        let result = message_loop(window, &icon, &state);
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
    if message == TRAY {
        // Sent messages arrive directly here. Posted ones reach here via
        // DispatchMessageW. Defer actions in both cases to the outer loop.
        if wparam.0 == ICON_ID as usize {
            let action = match lparam.0 as u32 {
                WM_RBUTTONUP => TRAY_MENU,
                #[cfg(feature = "native-slint")]
                WM_LBUTTONUP => WEBSITES_PREVIEW,
                #[cfg(not(feature = "native-slint"))]
                WM_LBUTTONUP => WEBSITES,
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
    // SAFETY: Win32 supplies these arguments to the window procedure.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe fn message_loop(
    window: HWND,
    icon: &NOTIFYICONDATAW,
    state: &Arc<AppState>,
) -> anyhow::Result<()> {
    #[cfg(not(feature = "native-slint"))]
    let mut dialog = None::<super::website_override::OverrideWindow>;
    let mut websites = None::<super::website_settings::WebsiteWindow>;
    #[cfg(feature = "native-slint")]
    let mut preview = super::slint_websites::Preview::default();
    let mut message = MSG::default();
    // SAFETY: The window, icon descriptor and message storage stay live on
    // the GUI thread for the loop. The override window owns its controls.
    unsafe {
        loop {
            // A modal menu may dispatch the wake-up message itself. Service
            // pending opens once the outer UI loop regains control.
            show_requested_windows(window, state, &mut websites, || {
                #[cfg(feature = "native-slint")]
                preview.open_override(state, override_sites(state));
                #[cfg(not(feature = "native-slint"))]
                open_override(window, &mut dialog, override_sites(state));
            });
            #[cfg(feature = "native-slint")]
            {
                preview.poll(state);
                for (list, page) in preview.classic_requests() {
                    open_websites(window, state, &mut websites);
                    if let Some(classic) = &mut websites {
                        classic.open_from_modern(state, list, page);
                    }
                }
            }
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_win32().into()),
                0 => return Ok(()),
                _ => {}
            }
            match message.message {
                TRAY_ACTION if message.hwnd == window => {
                    let action = if message.wParam.0 == TRAY_MENU {
                        tray_menu(window)
                    } else {
                        message.wParam.0
                    };
                    match action {
                        #[cfg(not(feature = "native-slint"))]
                        OPEN => open_override(window, &mut dialog, override_sites(state)),
                        #[cfg(feature = "native-slint")]
                        OPEN => request_override_from_tray(state),
                        WEBSITES => open_websites(window, state, &mut websites),
                        #[cfg(feature = "native-slint")]
                        WEBSITES_PREVIEW => preview.open(state),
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
                RESTORE_TRAY | WM_TIMER
                    if message.hwnd == window
                        && (message.message == RESTORE_TRAY
                            || message.wParam.0 == TRAY_RETRY_TIMER) =>
                {
                    if Shell_NotifyIconW(NIM_ADD, icon).as_bool()
                        || Shell_NotifyIconW(NIM_MODIFY, icon).as_bool()
                    {
                        let _ = KillTimer(window, TRAY_RETRY_TIMER);
                    } else if message.message == RESTORE_TRAY {
                        let _ = SetTimer(window, TRAY_RETRY_TIMER, 2_000, None);
                    }
                }
                _ => {
                    if let Some(settings) = websites.as_mut()
                        && settings.handle(&message, state)
                    {
                        #[cfg(feature = "native-slint")]
                        if let Some(list) = settings.take_override_settings_request() {
                            preview.open_override_settings(state, list);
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

fn show_requested_windows(
    owner: HWND,
    state: &AppState,
    websites: &mut Option<super::website_settings::WebsiteWindow>,
    show_override: impl FnOnce(),
) {
    if SHOW_WEBSITES_REQUESTED.swap(false, Ordering::Relaxed) {
        open_websites(owner, state, websites);
    }
    if api::SHOW_WINDOW_REQUESTED.swap(false, Ordering::Relaxed) {
        show_override();
    }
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
        if !SetForegroundWindow(window).as_bool() {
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

#[cfg(feature = "native-slint")]
fn request_override_from_tray(state: &AppState) {
    state.request_website_override_offer();
    api::request_show();
}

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
    let limit = dest.len() - 1;
    for (slot, value) in dest[..limit].iter_mut().zip(text.encode_utf16()) {
        *slot = value;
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
    fn native_tray_dispatches_shell_and_http_events() {
        // SAFETY: The test registers and dispatches the test windows on this thread.
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let window = create_tray_window(instance).unwrap();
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
        #[cfg(feature = "native-slint")]
        let mut override_activations = Vec::new();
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
            show_requested_windows(window, &state, &mut settings, || {
                #[cfg(not(feature = "native-slint"))]
                open_override(window, &mut override_dialog, override_sites(&state));
                #[cfg(feature = "native-slint")]
                override_activations.push(override_sites(&state));
            });
            let hwnd = if is_get {
                #[cfg(not(feature = "native-slint"))]
                assert!(override_dialog.is_none());
                #[cfg(feature = "native-slint")]
                assert!(override_activations.is_empty());
                settings.as_ref().unwrap().hwnd()
            } else {
                #[cfg(feature = "native-slint")]
                {
                    assert_eq!(override_activations.len(), 1);
                    continue;
                }
                #[cfg(not(feature = "native-slint"))]
                override_dialog.as_ref().unwrap().hwnd()
            };
            // SAFETY: The on-demand window is alive and owned by this thread.
            unsafe {
                assert_eq!(
                    GetWindowThreadProcessId(hwnd, None),
                    GetWindowThreadProcessId(window, None)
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
        #[cfg(feature = "native-slint")]
        {
            request_override_from_tray(&state);
            next_message(window, WORKER);
            show_requested_windows(window, &state, &mut settings, || {
                override_activations.push(override_sites(&state));
            });
            assert_eq!(override_activations.len(), 2);
            assert!(override_activations.iter().all(Vec::is_empty));
        }
        RECEIVER.store(0, Ordering::Relaxed);
        drop(settings);
        #[cfg(not(feature = "native-slint"))]
        drop(override_dialog);
        // SAFETY: The test no longer uses the hidden owner.
        unsafe { DestroyWindow(window).unwrap() };
    }
}
