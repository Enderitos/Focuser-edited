use std::time::{Duration, Instant};

use super::super::{Popup, track, track_dark};
use super::*;
use windows::{
    Win32::{
        Foundation::{GetLastError, HINSTANCE, SetLastError, WIN32_ERROR, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources},
        },
        UI::Input::KeyboardAndMouse::*,
    },
    core::w,
};

fn sample_rows() -> Vec<Row> {
    vec![
        Row::command("Open Focuser", 1),
        Row {
            label: "Cancel override".into(),
            action: Action::Submenu(vec![
                Row {
                    label: "example.test".into(),
                    action: Action::Submenu(vec![Row::command(
                        "Étude العربية 日本語 (2m left)",
                        4,
                    )]),
                },
                Row::command("Cancel all overrides", 3),
            ]),
        },
        Row::separator(),
        Row::command("Quit", 2),
    ]
}

thread_local! {
    static DELETION_ATTEMPTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static FAILED_DELETIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(super) fn record_deletion(object: HGDIOBJ, success: bool, raw_last_error: Option<u32>) {
    eprintln!("DeleteObject({object:?}): success={success}, raw last error={raw_last_error:?}");
    DELETION_ATTEMPTS.set(DELETION_ATTEMPTS.get() + 1);
    if !success {
        FAILED_DELETIONS.set(FAILED_DELETIONS.get() + 1);
    }
}

fn gdi_count() -> u32 {
    // SAFETY: The current-process pseudohandle needs no cleanup.
    unsafe {
        SetLastError(WIN32_ERROR(0));
        let count = GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
        if count == 0 {
            let error = GetLastError();
            assert_eq!(error.0, 0, "GetGuiResources failed");
        }
        count
    }
}

fn inspect_font(font: HGDIOBJ) -> (u32, i32) {
    let mut info = LOGFONTW::default();
    // SAFETY: GetObjectW can write at most the size of the supplied LOGFONTW.
    unsafe {
        let kind = GetObjectType(font);
        let bytes = GetObjectW(
            font,
            size_of::<LOGFONTW>() as i32,
            Some((&raw mut info).cast()),
        );
        (kind, bytes)
    }
}

#[test]
fn dark_menu_resources_accessible_names_and_dpi() {
    assert!(!supports_dark(HCF_HIGHCONTRASTON));
    assert!(supports_dark(HIGHCONTRASTW_FLAGS(0)));
    let rows = sample_rows();
    let mut previous_height = 0;
    DELETION_ATTEMPTS.set(0);
    FAILED_DELETIONS.set(0);
    for dpi in [96, 120, 144, 192] {
        let baseline = gdi_count();
        let unselected = Style::for_dpi(HWND::default(), dpi, 1400).unwrap();
        let font = unselected.font.0;
        let before = inspect_font(font);
        drop(unselected);
        // SAFETY: A flush completes pending operations on this same GDI thread.
        assert!(unsafe { GdiFlush() }.as_bool());
        eprintln!(
            "{dpi} DPI, never selected: font={font:?}, before={before:?}, after={:?}, GDI {baseline}->{}",
            inspect_font(font),
            gdi_count()
        );
        let mut warmed_count = None;
        for cycle in 0..8 {
            let baseline = gdi_count();
            let mut style = Style::for_dpi(HWND::default(), dpi, 1400).unwrap();
            let menu = Popup::from_rows(&rows).unwrap();
            style.prepare(menu.0, &rows).unwrap();
            // SAFETY: The test owns this complete menu tree and all GDI handles below.
            unsafe {
                let submenu = GetSubMenu(menu.0, 1);
                let leaf = GetSubMenu(submenu, 0);
                assert_eq!(GetMenuItemID(leaf, 0), 4);
                assert_eq!(GetMenuItemID(submenu, 1), 3);
                let mut info = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_DATA | MIIM_FTYPE,
                    ..Default::default()
                };
                GetMenuItemInfoW(leaf, 0, true, &mut info).unwrap();
                assert!(info.fType.contains(MFT_OWNERDRAW));
                let item = style.item(info.dwItemData).unwrap();
                assert_eq!(item.accessibility.dwMSAASignature, MSAA_MENU_SIG as u32);
                assert_eq!(
                    String::from_utf16_lossy(
                        &item._accessible_label[..item.accessibility.cchWText as usize]
                    ),
                    "Étude العربية 日本語 (2m left)"
                );
                assert_eq!(style.key(menu.0, 'o'), Some(menu_char(0, MNC_EXECUTE)));
                assert_eq!(style.key(menu.0, 'c'), Some(menu_char(1, MNC_SELECT)));
                let resources = [style.font.0, style.background.0, style.highlight.0];
                let mut measure = MEASUREITEMSTRUCT {
                    CtlType: ODT_MENU,
                    itemData: info.dwItemData,
                    ..Default::default()
                };
                let owner = style.owner;
                let active = Active::enter(style).ok().unwrap();
                assert_eq!(
                    message(
                        owner,
                        WM_MEASUREITEM,
                        0,
                        LPARAM((&raw mut measure) as isize)
                    ),
                    Some(LRESULT(1))
                );
                assert!(measure.itemHeight >= scale(24, dpi) as u32);
                assert!(measure.itemHeight >= previous_height);
                previous_height = measure.itemHeight;
                let dc = CreateCompatibleDC(None);
                assert!(!dc.is_invalid());
                let initial_font = GetCurrentObject(dc, OBJ_FONT);
                let draw = DRAWITEMSTRUCT {
                    CtlType: ODT_MENU,
                    hwndItem: HWND(leaf.0),
                    hDC: dc,
                    rcItem: RECT {
                        right: measure.itemWidth as i32,
                        bottom: measure.itemHeight as i32,
                        ..Default::default()
                    },
                    itemData: info.dwItemData,
                    ..Default::default()
                };
                let painted = message(owner, WM_DRAWITEM, 0, LPARAM((&raw const draw) as isize));
                let final_font = GetCurrentObject(dc, OBJ_FONT);
                let deleted = DeleteDC(dc);
                assert_eq!(painted, Some(LRESULT(1)));
                assert_eq!(
                    final_font, initial_font,
                    "painting must restore the caller's font"
                );
                assert!(deleted.as_bool());
                drop(menu);
                drop(active);
                assert!(!IsMenu(submenu).as_bool());
                assert!(!IsMenu(leaf).as_bool());
                // DeleteObject can be batched on the calling thread. Inspect the
                // handles only after GDI has executed queued operations.
                assert!(GdiFlush().as_bool());
                eprintln!(
                    "{dpi} DPI cycle {cycle}: GDI {baseline}->{}, font={:?}, font (type, bytes)={:?}",
                    gdi_count(),
                    resources[0],
                    inspect_font(resources[0])
                );
                let after = gdi_count();
                if let Some(expected) = warmed_count {
                    assert_eq!(
                        after, expected,
                        "GDI count changed after warm-up at {dpi} DPI cycle {cycle}"
                    );
                } else {
                    warmed_count = Some(after);
                }
            }
        }
    }
    assert_eq!(
        DELETION_ATTEMPTS.get(),
        4 * 9 * 3,
        "each style must release its font and brushes"
    );
    assert_eq!(
        FAILED_DELETIONS.get(),
        0,
        "every DeleteObject call must succeed"
    );
}

#[derive(Clone, Copy, Debug)]
enum Scenario {
    Escape,
    ClickOutside,
    Open,
    LegacySequence,
    Capture,
    SelectNested,
}

#[derive(Clone, Copy, Debug)]
enum MenuKind {
    Plain,
    Dark,
}

#[derive(Clone, Copy)]
struct Run {
    kind: MenuKind,
    scenario: Scenario,
    first: bool,
    input_count: u32,
    expected_input_count: u32,
    observed_menu: bool,
    reached_nested_menu: bool,
    last_navigation: Option<(usize, Option<u32>)>,
    timed_out: bool,
    menus: [HMENU; 3],
    count: usize,
}

thread_local! {
    static RUN: std::cell::Cell<Option<Run>> = const { std::cell::Cell::new(None) };
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(
        msg,
        WM_INITMENUPOPUP | WM_UNINITMENUPOPUP | WM_MENUSELECT | WM_MENUCHAR
    ) {
        eprintln!(
            "menu message {msg:#06x}: wparam={:#x}, lparam={:#x}",
            wp.0, lp.0
        );
    }
    // SAFETY: Preserves the original message and native structure pointers.
    if let Some(result) = unsafe { message(hwnd, msg, wp.0, lp) } {
        if msg == WM_MENUCHAR {
            eprintln!("owner-draw WM_MENUCHAR result={:#x}", result.0);
        }
        return result;
    }
    if matches!(
        msg,
        WM_NULL
            | WM_ACTIVATE
            | WM_CANCELMODE
            | WM_CAPTURECHANGED
            | WM_ENTERMENULOOP
            | WM_EXITMENULOOP
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_NCLBUTTONDOWN
            | WM_NCLBUTTONUP
            | WM_KEYDOWN
            | WM_KEYUP
    ) {
        eprintln!(
            "owner message {msg:#06x}: wparam={:#x}, lparam={:#x}",
            wp.0, lp.0
        );
    }
    RUN.with(|slot| {
        if let Some(mut run) = slot.get() {
            if msg == WM_INITMENUPOPUP && run.count < run.menus.len() {
                let menu = HMENU(wp.0 as *mut _);
                if !run.menus.contains(&menu) {
                    run.menus[run.count] = menu;
                    run.count += 1;
                    slot.set(Some(run));
                }
            }
        }
    });
    // SAFETY: Standard default handling for the temporary fixture.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn keys(keys: &[VIRTUAL_KEY]) -> (u32, u32) {
    send_keys(keys, true)
}

fn send_keys(keys: &[VIRTUAL_KEY], extended_arrows: bool) -> (u32, u32) {
    let input: Vec<_> = keys
        .iter()
        .flat_map(|key| {
            [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP].map(|flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: *key,
                        dwFlags: if extended_arrows && matches!(*key, VK_DOWN | VK_RIGHT) {
                            flags | KEYEVENTF_EXTENDEDKEY
                        } else {
                            flags
                        },
                        ..Default::default()
                    },
                },
            })
        })
        .collect();
    // SAFETY: The input array lives through the call and is only used by this opt-in fixture.
    (
        unsafe { SendInput(&input, size_of::<INPUT>() as i32) },
        input.len() as u32,
    )
}

// Wait for the native selection or submenu to change before issuing the next
// arrow. The old batch assumed Home highlights the first item at each depth.
fn navigate_nested(run: &mut Run) {
    if run.count == 0 || run.reached_nested_menu {
        return;
    }
    let menu = run.menus[run.count - 1];
    // SAFETY: The fixture recorded these live menus from WM_INITMENUPOPUP.
    unsafe {
        let highlighted = (0..GetMenuItemCount(menu).max(0) as u32).find(|&item| {
            let state = GetMenuState(menu, item, MF_BYPOSITION);
            state != u32::MAX && state & MF_HILITE.0 != 0
        });
        let state = (run.count, highlighted);
        if run.last_navigation == Some(state) {
            return;
        }
        let target = if run.count == 1 { 1 } else { 0 };
        let key = if highlighted != Some(target) {
            VK_DOWN
        } else if run.count < run.menus.len() {
            VK_RIGHT
        } else {
            let mut bounds = RECT::default();
            if GetMenuItemRect(None, menu, target, &mut bounds).is_err() {
                return;
            }
            if matches!(run.scenario, Scenario::Capture) {
                let filename = match run.kind {
                    MenuKind::Plain => "plain-tray-submenus.ppm",
                    MenuKind::Dark => "dark-tray-submenus.ppm",
                };
                capture(&run.menus, filename);
            }
            run.reached_nested_menu = true;
            match run.scenario {
                Scenario::SelectNested => VK_RETURN,
                _ => VK_ESCAPE,
            }
        };
        eprintln!(
            "{:?} {:?}: depth={}, highlighted={highlighted:?}, key={key:?}",
            run.kind, run.scenario, run.count
        );
        let (sent, expected) = if key == VK_ESCAPE {
            keys(&[VK_ESCAPE, VK_ESCAPE, VK_ESCAPE])
        } else {
            keys(&[key])
        };
        run.input_count += sent;
        run.expected_input_count += expected;
        run.last_navigation = Some(state);
    }
}

const DRIVER_INTERVAL_MS: u32 = 25;
const DRIVER_TIMEOUT_TICKS: u32 = 80;
thread_local! {
    static TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

unsafe extern "system" fn drive_menu(hwnd: HWND, _: u32, _: usize, _: u32) {
    // Timer messages are serviced by the native tracking loop. WM_ENTERIDLE is
    // only an idle notification, and a popup may leave focus on a menu window.
    RUN.with(|slot| {
        let Some(mut run) = slot.get() else { return };
        let ticks = TICKS.get() + 1;
        TICKS.set(ticks);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The current foreground window and its thread ID are queried
        // synchronously. Only inject input while our fixture owns the active menu.
        unsafe {
            let foreground = GetForegroundWindow();
            let thread = GetWindowThreadProcessId(hwnd, None);
            let owns_menu = GetGUIThreadInfo(thread, &mut info).is_ok()
                && info.hwndMenuOwner == hwnd
                && info.flags.0 & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0) != 0;
            if ticks >= DRIVER_TIMEOUT_TICKS {
                run.timed_out = true;
                slot.set(Some(run));
                if owns_menu {
                    let filename = match run.kind {
                        MenuKind::Plain => "plain-tray-failure.ppm",
                        MenuKind::Dark => "dark-tray-failure.ppm",
                    };
                    capture(&run.menus[..run.count], filename);
                }
                let _ = EndMenu();
                return;
            }
            if !owns_menu || GetWindowThreadProcessId(foreground, None) != thread {
                return;
            }
            run.observed_menu = true;
            if matches!(run.scenario, Scenario::Capture | Scenario::SelectNested) {
                navigate_nested(&mut run);
            } else if run.expected_input_count == 0 {
                if run.first {
                    let filename = match run.kind {
                        MenuKind::Plain => "plain-tray-root.ppm",
                        MenuKind::Dark => "dark-tray-root.ppm",
                    };
                    capture(&run.menus[..run.count], filename);
                }
                (run.input_count, run.expected_input_count) = match run.scenario {
                    Scenario::Escape => keys(&[VK_ESCAPE]),
                    Scenario::Open => keys(&[VK_O]),
                    Scenario::LegacySequence => {
                        send_keys(&[VK_HOME, VK_DOWN, VK_RIGHT, VK_HOME, VK_RIGHT], false)
                    }
                    Scenario::Capture | Scenario::SelectNested => unreachable!(),
                    Scenario::ClickOutside => {
                        // The fixture is above and to the left of the popup anchor.
                        let mouse = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP].map(|flags| INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dwFlags: flags,
                                    ..Default::default()
                                },
                            },
                        });
                        let mut rect = RECT::default();
                        let sent = if GetClientRect(hwnd, &mut rect).is_ok() {
                            let mut point = POINT {
                                x: rect.right / 2,
                                y: rect.bottom - 24,
                            };
                            // The point must be inside the owner client area and outside the popup.
                            if ClientToScreen(hwnd, &mut point).as_bool()
                                && WindowFromPoint(point) == hwnd
                                && SetCursorPos(point.x, point.y).is_ok()
                            {
                                SendInput(&mouse, size_of::<INPUT>() as i32)
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                        (sent, mouse.len() as u32)
                    }
                };
            } else if matches!(run.scenario, Scenario::LegacySequence)
                && run.count == run.menus.len()
                && !run.reached_nested_menu
            {
                run.reached_nested_menu = true;
                let (sent, expected) = keys(&[VK_ESCAPE, VK_ESCAPE, VK_ESCAPE]);
                run.input_count += sent;
                run.expected_input_count += expected;
            }
            slot.set(Some(run));
        }
    });
}

fn between_scenarios(hwnd: HWND) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(250);
    // SAFETY: This runs on the fixture's window thread, outside TrackPopupMenuEx.
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd, None);
        loop {
            let mut msg = MSG::default();
            while Instant::now() < deadline
                && PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool()
            {
                if msg.message == WM_QUIT {
                    return Err("unexpected WM_QUIT between popup invocations".into());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(thread, &mut gui).map_err(|error| error.to_string())?;
            let foreground = GetForegroundWindow();
            let queued = GetQueueStatus(QS_MOUSE | QS_KEY) >> 16;
            let down =
                [VK_LBUTTON, VK_RBUTTON, VK_ESCAPE].map(|key| GetAsyncKeyState(key.0.into()) < 0);
            let in_menu = gui.flags.0 & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0) != 0;
            eprintln!(
                "between popups: foreground={foreground:?}, active={:?}, focus={:?}, capture={:?}, menu={:?}, flags={:?}, queued={queued:#x}, down={down:?}",
                gui.hwndActive, gui.hwndFocus, gui.hwndCapture, gui.hwndMenuOwner, gui.flags
            );
            if queued == 0 && !down.contains(&true) && !in_menu && gui.hwndCapture.is_invalid() {
                return if foreground == hwnd {
                    Ok(())
                } else {
                    Err("fixture lost foreground ownership between popup invocations".into())
                };
            }
            if Instant::now() >= deadline {
                return Err(
                    "input, capture, or menu mode did not settle between popup invocations".into(),
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

struct RestoreCursor(POINT);

impl Drop for RestoreCursor {
    fn drop(&mut self) {
        // SAFETY: Restore the position saved on entry, including after a failed assertion.
        unsafe {
            let _ = SetCursorPos(self.0.x, self.0.y);
        }
    }
}

#[test]
#[ignore = "requires the dedicated foreground Windows desktop fixture"]
fn interactive_dark_menu_tracking() {
    // SAFETY: All window, timer and menu objects in this fixture are local to the test thread.
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
        let class = w!("FocuserDarkNativeMenuTest");
        let definition = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&definition), 0);
        let dpi_scope = super::super::PhysicalDpi::enter();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Focuser tray validation"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            15,
            15,
            820,
            640,
            None,
            None,
            instance,
            None,
        )
        .unwrap();
        let mut original_cursor = POINT::default();
        if SetForegroundWindow(hwnd).as_bool()
            && GetForegroundWindow() == hwnd
            && GetCursorPos(&mut original_cursor).is_ok()
        {
            let _restore_cursor = RestoreCursor(original_cursor);
            let anchor = RECT {
                left: 150,
                right: 160,
                top: 300,
                bottom: 310,
            };
            let rows = sample_rows();
            // Run the same dismissal sequence on the same owner and anchor.
            // The plain control uses the dark path's notification flags so the
            // fixture can observe popup initialization in both cases.
            let dismissals = [Scenario::Escape, Scenario::ClickOutside, Scenario::Escape];
            let run_cases = |kind, extra: &[Scenario]| -> Result<(), String> {
                SetCursorPos(original_cursor.x, original_cursor.y)
                    .map_err(|error| error.to_string())?;
                let mut failures = Vec::new();
                for (index, scenario) in dismissals
                    .into_iter()
                    .chain(extra.iter().copied())
                    .enumerate()
                {
                    eprintln!("{kind:?} scenario {}: {scenario:?}", index + 1);
                    between_scenarios(hwnd).map_err(|error| {
                        format!(
                            "scenario {} {scenario:?}: {error}; prior failures: {failures:?}",
                            index + 1
                        )
                    })?;
                    let baseline = gdi_count();
                    TICKS.set(0);
                    RUN.set(Some(Run {
                        kind,
                        scenario,
                        first: index == 0,
                        input_count: 0,
                        expected_input_count: 0,
                        observed_menu: false,
                        timed_out: false,
                        reached_nested_menu: false,
                        last_navigation: None,
                        menus: [HMENU::default(); 3],
                        count: 0,
                    }));
                    let timer = SetTimer(hwnd, 1, DRIVER_INTERVAL_MS, Some(drive_menu));
                    if timer == 0 {
                        return Err(format!(
                            "{scenario:?}: could not start the desktop input driver"
                        ));
                    }
                    let selected = match kind {
                        MenuKind::Plain => Popup::from_rows(&rows)
                            .ok()
                            .map(|menu| track(hwnd, anchor, &menu, TRACK_POPUP_MENU_FLAGS(0))),
                        MenuKind::Dark => track_dark(hwnd, anchor, &rows),
                    };
                    let _ = KillTimer(hwnd, timer);
                    let run = RUN.replace(None).expect("active fixture");
                    assert!(GdiFlush().as_bool());
                    eprintln!("{kind:?} {scenario:?}: GDI {baseline}->{}", gdi_count());
                    let expected = match scenario {
                        Scenario::Open => 1,
                        Scenario::SelectNested => 4,
                        _ => 0,
                    };
                    if matches!(scenario, Scenario::LegacySequence) {
                        eprintln!(
                            "{kind:?} legacy sequence: selected={selected:?}, input={}/{}, popup count={}, timeout={}",
                            run.input_count, run.expected_input_count, run.count, run.timed_out
                        );
                        continue;
                    }
                    if !run.observed_menu
                        || run.timed_out
                        || run.input_count == 0
                        || run.input_count != run.expected_input_count
                        || selected != Some(expected)
                        || !IsWindow(hwnd).as_bool()
                        || (matches!(scenario, Scenario::Capture | Scenario::SelectNested)
                            && !run.reached_nested_menu)
                    {
                        failures.push(format!(
                            "scenario {} {scenario:?}: selected={selected:?}, menu observed={}, input sent={}/{}, popup count={}, timeout={}",
                            index + 1,
                            run.observed_menu,
                            run.input_count,
                            run.expected_input_count,
                            run.count,
                            run.timed_out
                        ));
                        eprintln!("{kind:?} failure: {}", failures.last().unwrap());
                    } else {
                        eprintln!("{kind:?} scenario {} passed", index + 1);
                    }
                }
                if failures.is_empty() {
                    Ok(())
                } else {
                    Err(failures.join("\n"))
                }
            };
            let nested_cases = [
                Scenario::LegacySequence,
                Scenario::Capture,
                Scenario::SelectNested,
            ];
            let plain = run_cases(MenuKind::Plain, &nested_cases);
            let dark = run_cases(
                MenuKind::Dark,
                &[&nested_cases[..], &[Scenario::Escape, Scenario::Open]].concat(),
            );
            drop(dpi_scope);
            DestroyWindow(hwnd).unwrap();
            UnregisterClassW(class, instance).unwrap();
            assert!(
                plain.is_ok() && dark.is_ok(),
                "Native desktop scenarios incomplete:\nplain={plain:?}\ndark={dark:?}"
            );
            return;
        }

        drop(dpi_scope);
        DestroyWindow(hwnd).unwrap();
        UnregisterClassW(class, instance).unwrap();
        panic!(
            "Interactive scenarios were not executed: the fixture could not obtain the foreground desktop"
        );
    }
}

unsafe fn capture(menus: &[HMENU], filename: &str) {
    let Some(dir) = std::env::var_os("FOCUSER_TRAY_CAPTURE") else {
        return;
    };
    let mut bounds = RECT {
        left: i32::MAX,
        top: i32::MAX,
        right: i32::MIN,
        bottom: i32::MIN,
    };
    // SAFETY: Live menu handles and screen DC are used synchronously. The bitmap is deselected
    // before cleanup and its pixel buffer is read only while the bitmap remains alive.
    unsafe {
        for &menu in menus {
            for index in 0..GetMenuItemCount(menu).max(0) as u32 {
                let mut rect = RECT::default();
                if GetMenuItemRect(None, menu, index, &mut rect).is_ok() {
                    bounds.left = bounds.left.min(rect.left);
                    bounds.top = bounds.top.min(rect.top);
                    bounds.right = bounds.right.max(rect.right);
                    bounds.bottom = bounds.bottom.max(rect.bottom);
                }
            }
        }
        let Some(width) = bounds
            .right
            .checked_sub(bounds.left)
            .filter(|w| (1..=1600).contains(w))
        else {
            return;
        };
        let Some(height) = bounds
            .bottom
            .checked_sub(bounds.top)
            .filter(|h| (1..=1000).contains(h))
        else {
            return;
        };
        let screen = GetDC(None);
        if screen.is_invalid() {
            return;
        }
        let memory = CreateCompatibleDC(screen);
        if !memory.is_invalid() {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            if let Ok(bitmap) =
                CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut pixels, None, 0)
            {
                let old = SelectObject(memory, bitmap);
                if !old.is_invalid() {
                    if BitBlt(
                        memory,
                        0,
                        0,
                        width,
                        height,
                        screen,
                        bounds.left,
                        bounds.top,
                        SRCCOPY,
                    )
                    .is_ok()
                    {
                        let _ = GdiFlush();
                        let pixels = std::slice::from_raw_parts(
                            pixels.cast::<u8>(),
                            (width * height * 4) as usize,
                        );
                        let mut frame = format!("P6\n{width} {height}\n255\n").into_bytes();
                        frame.extend(
                            pixels
                                .chunks_exact(4)
                                .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]]),
                        );
                        let dir = std::path::PathBuf::from(dir);
                        let _ = std::fs::create_dir_all(&dir)
                            .and_then(|()| std::fs::write(dir.join(filename), frame));
                    }
                    SelectObject(memory, old);
                }
                let _ = DeleteObject(bitmap);
            }
            let _ = DeleteDC(memory);
        }
        ReleaseDC(None, screen);
    }
}
