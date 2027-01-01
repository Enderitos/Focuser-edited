use super::super::{Popup, track_dark};
use super::*;
use windows::{
    Win32::{
        Foundation::{HINSTANCE, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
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

#[test]
fn dark_menu_resources_accessible_names_and_dpi() {
    assert!(!supports_dark(HCF_HIGHCONTRASTON));
    assert!(supports_dark(HIGHCONTRASTW_FLAGS(0)));
    let rows = sample_rows();
    let mut previous_height = 0;
    for dpi in [96, 120, 144, 192] {
        for _ in 0..8 {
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
                for (name, object) in ["font", "background", "highlight"]
                    .into_iter()
                    .zip(resources)
                {
                    assert_eq!(GetObjectType(object), 0, "{name} at {dpi} DPI");
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Scenario {
    Escape,
    ClickOutside,
    Open,
    Capture,
}

#[derive(Clone, Copy)]
struct Run {
    scenario: Scenario,
    input_count: u32,
    expected_input_count: u32,
    observed_menu: bool,
    reached_nested_menu: bool,
    timed_out: bool,
    menus: [HMENU; 3],
    count: usize,
}

thread_local! {
    static RUN: std::cell::Cell<Option<Run>> = const { std::cell::Cell::new(None) };
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Preserves the original message and native structure pointers.
    if let Some(result) = unsafe { message(hwnd, msg, wp.0, lp) } {
        return result;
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
    let input: Vec<_> = keys
        .iter()
        .flat_map(|key| {
            [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP].map(|flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: *key,
                        dwFlags: flags,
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
                    capture(&run.menus[..run.count], "dark-tray-failure.ppm");
                }
                let _ = EndMenu();
                return;
            }
            if !owns_menu || GetWindowThreadProcessId(foreground, None) != thread {
                return;
            }
            run.observed_menu = true;
            if run.expected_input_count == 0 {
                (run.input_count, run.expected_input_count) = match run.scenario {
                    Scenario::Escape => keys(&[VK_ESCAPE]),
                    Scenario::Open => keys(&[VK_O]),
                    Scenario::Capture => keys(&[VK_HOME, VK_DOWN, VK_RIGHT, VK_HOME, VK_RIGHT]),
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
                        let sent = if SetCursorPos(30, 30).is_ok() {
                            SendInput(&mouse, size_of::<INPUT>() as i32)
                        } else {
                            0
                        };
                        (sent, mouse.len() as u32)
                    }
                };
            } else if matches!(run.scenario, Scenario::Capture)
                && run.count == run.menus.len()
                && !run.reached_nested_menu
            {
                capture(&run.menus, "dark-tray-submenus.ppm");
                run.reached_nested_menu = true;
                let (sent, expected) = keys(&[VK_ESCAPE, VK_ESCAPE, VK_ESCAPE]);
                run.input_count += sent;
                run.expected_input_count += expected;
            }
            slot.set(Some(run));
        }
    });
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
        let dpi_scope = super::super::PhysicalDpi::enter();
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
            let result = (|| -> Result<(), String> {
                for scenario in [
                    Scenario::Escape,
                    Scenario::ClickOutside,
                    Scenario::Escape,
                    Scenario::Escape,
                    Scenario::Open,
                    Scenario::Capture,
                ] {
                    eprintln!("Starting native dark tray scenario {scenario:?}");
                    TICKS.set(0);
                    RUN.set(Some(Run {
                        scenario,
                        input_count: 0,
                        expected_input_count: 0,
                        observed_menu: false,
                        timed_out: false,
                        reached_nested_menu: false,
                        menus: [HMENU::default(); 3],
                        count: 0,
                    }));
                    let timer = SetTimer(hwnd, 1, DRIVER_INTERVAL_MS, Some(drive_menu));
                    if timer == 0 {
                        return Err(format!(
                            "{scenario:?}: could not start the desktop input driver"
                        ));
                    }
                    let selected = track_dark(hwnd, anchor, &rows);
                    let _ = KillTimer(hwnd, timer);
                    let run = RUN.replace(None).expect("active fixture");
                    let expected = if matches!(scenario, Scenario::Open) {
                        1
                    } else {
                        0
                    };
                    if !run.observed_menu
                        || run.timed_out
                        || run.input_count == 0
                        || run.input_count != run.expected_input_count
                        || selected != Some(expected)
                        || !IsWindow(hwnd).as_bool()
                        || (matches!(scenario, Scenario::Capture) && !run.reached_nested_menu)
                    {
                        return Err(format!(
                            "{scenario:?}: selected={selected:?}, menu observed={}, input sent={}/{}, popup count={}, timeout={}",
                            run.observed_menu,
                            run.input_count,
                            run.expected_input_count,
                            run.count,
                            run.timed_out
                        ));
                    }
                }
                Ok(())
            })();
            drop(dpi_scope);
            DestroyWindow(hwnd).unwrap();
            UnregisterClassW(class, instance).unwrap();
            result.unwrap_or_else(|error| panic!("Native desktop scenario incomplete: {error}"));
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
