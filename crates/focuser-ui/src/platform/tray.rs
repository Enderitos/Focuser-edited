//! The hidden tray window owns the message loop. Enforcement workers share the
//! same app context and never depend on a settings window.
use std::{
    io::{ErrorKind, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
    },
    time::Duration,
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
const WORKER: u32 = WM_APP + 2;
const RESTORE_TRAY: u32 = WM_APP + 5;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
const TRAY_RETRY_TIMER: usize = 1;
const OPEN: usize = 1;
const QUIT: usize = 2;
const WEBSITES: usize = 3;
static RECEIVER: AtomicIsize = AtomicIsize::new(0);

pub fn notify() {
    let window = RECEIVER.load(Ordering::Relaxed);
    if window != 0 {
        // SAFETY: The window belongs to this process. A late post may fail at shutdown.
        let _ = unsafe { PostMessageW(HWND(window as _), WORKER, WPARAM(0), LPARAM(0)) };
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

    // Reserve the existing API port before opening the DB or starting workers.
    // A second launch uses the existing show route, including across UAC levels.
    let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, api::API_PORT));
    let listener = match TcpListener::bind(endpoint) {
        Ok(listener) => listener,
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            if !login {
                let mut stream = TcpStream::connect_timeout(&endpoint, Duration::from_secs(1))?;
                stream.set_write_timeout(Some(Duration::from_secs(1)))?;
                stream.write_all(b"GET /api/show HTTP/1.0\r\n\r\n")?;
            }
            return Ok(());
        }
        Err(error) => return Err(error.into()),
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
        super::website_override::register(instance)?;
        super::website_settings::register(instance)?;
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );
        let window = CreateWindowExW(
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
        )?;
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: LoadIconW(None, IDI_APPLICATION)?,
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
    use super::website_override::OverrideWindow;

    let mut dialog = None::<OverrideWindow>;
    let mut websites = None::<super::website_settings::WebsiteWindow>;
    let mut message = MSG::default();
    // SAFETY: The window, icon descriptor and message storage stay live on
    // the GUI thread for the loop. The override window owns its controls.
    unsafe {
        loop {
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_win32().into()),
                0 => return Ok(()),
                _ => {}
            }
            match message.message {
                TRAY if message.hwnd == window => match message.lParam.0 as u32 {
                    WM_RBUTTONUP => match tray_menu(window) {
                        OPEN => open_override(window, state, &mut dialog),
                        WEBSITES => open_websites(window, state, &mut websites),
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
                    },
                    WM_LBUTTONDBLCLK | WM_LBUTTONUP => open_websites(window, state, &mut websites),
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
                    if api::SHOW_WINDOW_REQUESTED.swap(false, Ordering::Relaxed) {
                        open_override(window, state, &mut dialog);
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
                        if !settings.is_open() {
                            websites = None;
                        }
                        continue;
                    }
                    if let Some(dialog) = dialog.as_mut()
                        && dialog.handle(&message, state)
                    {
                        continue;
                    }
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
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

fn open_override(
    window: HWND,
    state: &Arc<AppState>,
    dialog: &mut Option<super::website_override::OverrideWindow>,
) {
    let sites = match state.take_website_override_offer() {
        Ok(sites) => sites.unwrap_or_default(),
        Err(error) => {
            tracing::warn!(%error, "Could not load recent blocked sites");
            Vec::new()
        }
    };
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

fn copy_wide(dest: &mut [u16], text: &str) {
    let limit = dest.len() - 1;
    for (slot, value) in dest[..limit].iter_mut().zip(text.encode_utf16()) {
        *slot = value;
    }
}
