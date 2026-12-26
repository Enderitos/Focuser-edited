//! Small native entry point for the existing website override workflow.
use focuser_common::types::EntityId;
use focuser_core::intentional_override::{OverrideReply, OverrideRequest};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_FMTLINES, EM_SETLIMITTEXT},
            Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_INSERT, VK_SHIFT},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use super::override_answer as answer;
use crate::AppState;

const CLASS: PCWSTR = w!("FocuserNativeOverride");
const ADVANCE: u32 = WM_APP + 3;
const CLOSE: u32 = WM_APP + 4;
const INPUT_ID: i32 = 100;
const LABEL_ID: i32 = 101;
const STATUS_ID: i32 = 102;
const INPUT_LIMIT: usize = 4096;

enum Stage {
    Site,
    Answer {
        url: String,
        list_id: EntityId,
    },
    Duration {
        url: String,
        list_id: EntityId,
        ticket: EntityId,
    },
}

pub struct OverrideWindow {
    window: HWND,
    label: HWND,
    input: HWND,
    answer: HWND,
    answer_rows: answer::Rows,
    button: HWND,
    status: HWND,
    stage: Stage,
}

pub fn register(instance: HINSTANCE) -> anyhow::Result<()> {
    let class = WNDCLASSW {
        hInstance: instance,
        hIcon: super::tray::window_icon(instance)?,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
            (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as _,
        ),
        lpszClassName: CLASS,
        lpfnWndProc: Some(window_proc),
        ..Default::default()
    };
    // SAFETY: The class and its static procedure are valid for this process.
    anyhow::ensure!(
        unsafe { RegisterClassW(&class) } != 0,
        "could not register override window"
    );
    Ok(())
}

#[cfg(test)]
pub(super) fn register_for_test(instance: HINSTANCE) {
    static REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    REGISTERED.get_or_init(|| register(instance).unwrap());
}

impl OverrideWindow {
    pub fn open(owner: HWND, sites: &[String]) -> anyhow::Result<Self> {
        // SAFETY: All native controls are created and used on the tray thread.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let window = CreateWindowExW(
                WS_EX_APPWINDOW,
                CLASS,
                w!("Focuser · Intentional Override"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                570,
                350,
                owner,
                None,
                instance,
                None,
            )?;
            let result = (|| -> anyhow::Result<Self> {
                let child = |class, ex, style, y, height, width, id| {
                    CreateWindowExW(
                        ex,
                        class,
                        w!(""),
                        style | WS_CHILD | WS_VISIBLE,
                        16,
                        y,
                        width,
                        height,
                        window,
                        HMENU(id as _),
                        instance,
                        None,
                    )
                };
                let label = child(
                    w!("STATIC"),
                    WINDOW_EX_STYLE::default(),
                    WS_GROUP,
                    16,
                    140,
                    522,
                    LABEL_ID,
                )?;
                let input = child(
                    w!("EDIT"),
                    WS_EX_CLIENTEDGE,
                    WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    159,
                    25,
                    522,
                    INPUT_ID,
                )?;
                let answer = child(
                    w!("EDIT"),
                    WS_EX_CLIENTEDGE,
                    WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32),
                    159,
                    answer::HEIGHT,
                    522,
                    answer::ID as i32,
                )?;
                let _ = ShowWindow(answer, SW_HIDE);
                // A zero limit uses the native multiline maximum. Soft wraps stay out of the answer.
                SendMessageW(answer, EM_SETLIMITTEXT, WPARAM(0), LPARAM(0));
                SendMessageW(answer, EM_FMTLINES, WPARAM(0), LPARAM(0));
                let answer_rows = answer::Rows::new(answer, None)?;
                anyhow::ensure!(
                    SetWindowSubclass(answer, Some(block_answer_paste), 1, 0).as_bool(),
                    "could not secure the Intentional Override answer field"
                );
                let button = child(
                    w!("BUTTON"),
                    WINDOW_EX_STYLE::default(),
                    WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    194,
                    30,
                    170,
                    IDOK.0,
                )?;
                let status = child(
                    w!("STATIC"),
                    WINDOW_EX_STYLE::default(),
                    WINDOW_STYLE::default(),
                    233,
                    42,
                    522,
                    STATUS_ID,
                )?;
                SendMessageW(input, EM_SETLIMITTEXT, WPARAM(INPUT_LIMIT), LPARAM(0));
                let dialog = Self {
                    window,
                    label,
                    input,
                    answer,
                    answer_rows,
                    button,
                    status,
                    stage: Stage::Site,
                };
                let mut prompt = String::from("Enter the blocked website or full address.");
                if !sites.is_empty() {
                    prompt.push_str("\r\n\r\nRecent blocked sites: ");
                    prompt.push_str(&sites.join(", "));
                }
                dialog.display(&prompt, "Confirm website");
                dialog.focus();
                Ok(dialog)
            })();
            if result.is_err() {
                let _ = DestroyWindow(window);
            }
            result
        }
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> HWND {
        self.window
    }

    pub fn is_open(&self) -> bool {
        self.window != HWND::default()
    }

    pub fn focus(&self) {
        // SAFETY: The window and input are owned by the tray thread.
        super::tray::activate_window(self.window);
        unsafe {
            let _ = SetFocus(self.active_input());
        }
    }

    pub fn handle(&mut self, message: &MSG, state: &AppState) -> bool {
        if !self.is_open() {
            return false;
        }
        if message.hwnd == self.window {
            match message.message {
                CLOSE => {
                    self.close();
                    return true;
                }
                answer::LAYOUT => {
                    self.answer_rows.update(self.window, self.answer);
                    return true;
                }
                WM_TIMER if message.wParam.0 == answer::TIMER => {
                    self.answer_rows.tick(self.window, self.answer);
                    self.layout_actions();
                    return true;
                }
                ADVANCE => {
                    self.advance(state);
                    return true;
                }
                _ => {}
            }
        }
        // SAFETY: Only route messages for this window and its own children.
        unsafe {
            (message.hwnd == self.window || IsChild(self.window, message.hwnd).as_bool())
                && IsDialogMessageW(self.window, message).as_bool()
        }
    }

    fn advance(&mut self, state: &AppState) {
        let value = read_text(self.active_input());
        let url = match &self.stage {
            Stage::Site => {
                let site = value.trim();
                if site.is_empty() {
                    set_text(self.status, "Enter a website address.");
                    return;
                }
                if site.contains("://") {
                    site.to_owned()
                } else {
                    format!("https://{site}")
                }
            }
            Stage::Answer { url, .. } | Stage::Duration { url, .. } => url.clone(),
        };
        let request = match &self.stage {
            Stage::Site => OverrideRequest::question(url.clone()),
            Stage::Answer { list_id, .. } => OverrideRequest::answer(url.clone(), *list_id, value),
            Stage::Duration {
                list_id, ticket, ..
            } => OverrideRequest::grant(url.clone(), *list_id, *ticket, value),
        };
        let reply = state.website_override(request).ok();
        match reply {
            Some(OverrideReply::Question {
                list_id,
                list_name,
                question,
            }) => {
                self.stage = Stage::Answer {
                    url: url.clone(),
                    list_id,
                };
                self.display(
                    &format!("{url} · {list_name}\r\n\r\n{question}"),
                    "Continue",
                );
            }
            Some(OverrideReply::Verified { ticket }) => {
                if let Stage::Answer { list_id, .. } = self.stage {
                    let prompt = format!("{url}\r\n\r\nEnter the duration in minutes.");
                    self.stage = Stage::Duration {
                        url,
                        list_id,
                        ticket,
                    };
                    self.display(&prompt, "Start override");
                }
            }
            Some(OverrideReply::Granted) => {
                crate::platform::tray::notify_overrides_changed();
                self.close();
            }
            Some(OverrideReply::IncorrectAnswer) => {
                set_text(self.status, "That answer does not match.")
            }
            Some(OverrideReply::InvalidDuration) => {
                set_text(self.status, "Enter a positive whole number of minutes.")
            }
            Some(OverrideReply::Unavailable | OverrideReply::AlreadyActive { .. }) => {
                self.stage = Stage::Site;
                self.display(
                    "Enter the blocked website or full address.",
                    "Confirm website",
                );
                set_text(self.input, &url);
                set_text(self.status, "This address has no eligible override.");
            }
            None => set_text(self.status, "Could not check the override. Try again."),
        }
    }

    fn close(&mut self) {
        // SAFETY: The dialog is live and owned by the current thread.
        let _ = unsafe { DestroyWindow(self.window) };
        self.window = HWND::default();
    }

    fn active_input(&self) -> HWND {
        if matches!(self.stage, Stage::Answer { .. }) {
            self.answer
        } else {
            self.input
        }
    }

    fn layout_actions(&self) {
        let extra = if matches!(self.stage, Stage::Answer { .. }) {
            self.answer_rows.height() - answer::HEIGHT
        } else {
            0
        };
        // SAFETY: These child controls belong to this dialog and thread.
        unsafe {
            let _ = MoveWindow(self.button, 16, 194 + extra, 170, 30, true);
            let _ = MoveWindow(
                self.status,
                16,
                233 + extra,
                client_width(self.window),
                42,
                true,
            );
        }
    }

    fn display(&self, prompt: &str, button: &str) {
        set_text(self.label, prompt);
        set_text(self.input, "");
        set_text(self.answer, "");
        set_text(self.button, button);
        set_text(self.status, "");
        let answering = matches!(self.stage, Stage::Answer { .. });
        // SAFETY: The handles belong to the GUI thread.
        unsafe {
            let _ = ShowWindow(self.input, if answering { SW_HIDE } else { SW_SHOW });
            let _ = ShowWindow(self.answer, if answering { SW_SHOW } else { SW_HIDE });
            let _ = SetFocus(self.active_input());
        }
        self.layout_actions();
    }
}

unsafe extern "system" fn block_answer_paste(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: This callback is attached to the control on its UI thread.
        let _ = unsafe { RemoveWindowSubclass(control, Some(block_answer_paste), id) };
    }
    // SAFETY: GetKeyState reads modifier state on the current UI thread.
    let (ctrl, shift) = unsafe {
        (
            GetKeyState(i32::from(VK_CONTROL.0)) < 0,
            GetKeyState(i32::from(VK_SHIFT.0)) < 0,
        )
    };
    if matches!(message, WM_PASTE | WM_CONTEXTMENU | WM_DROPFILES)
        || (message == WM_KEYDOWN
            && ((ctrl && wparam.0 == 0x56) || (shift && wparam.0 == usize::from(VK_INSERT.0))))
        || (message == WM_CHAR && wparam.0 == 22)
    {
        return LRESULT(0);
    }
    // SAFETY: Forward the original message to the subclass chain.
    unsafe { DefSubclassProc(control, message, wparam, lparam) }
}

fn client_width(window: HWND) -> i32 {
    let mut rect = RECT::default();
    // SAFETY: The dialog and rectangle are live on the current thread.
    let _ = unsafe { GetClientRect(window, &mut rect) };
    (rect.right - 32).max(1)
}

fn resize_fields(window: HWND) {
    let width = client_width(window);
    // SAFETY: Resize only existing children of this dialog on their owning thread.
    unsafe {
        for id in [LABEL_ID, INPUT_ID, answer::ID as i32, STATUS_ID] {
            let Ok(control) = GetDlgItem(window, id) else {
                continue;
            };
            let mut rect = RECT::default();
            if GetWindowRect(control, &mut rect).is_ok() {
                let _ = SetWindowPos(
                    control,
                    None,
                    0,
                    0,
                    width,
                    rect.bottom - rect.top,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
}

fn read_text(window: HWND) -> String {
    // SAFETY: The edit belongs to this thread and cannot change between these calls.
    unsafe {
        let mut buffer = vec![0; GetWindowTextLengthW(window) as usize + 1];
        let length = GetWindowTextW(window, &mut buffer) as usize;
        String::from_utf16_lossy(&buffer[..length])
    }
}

fn set_text(window: HWND, text: &str) {
    let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
    // SAFETY: The string is terminated and remains live for the call.
    let _ = unsafe { SetWindowTextW(window, PCWSTR(wide.as_ptr())) };
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let next = match message {
        WM_CLOSE => CLOSE,
        WM_SIZE if wparam.0 != SIZE_MINIMIZED as usize => {
            // In a native resize loop, posted messages can be dispatched before
            // the outer tray loop resumes. Apply width here and settle rows on exit.
            resize_fields(window);
            return LRESULT(0);
        }
        WM_EXITSIZEMOVE => answer::LAYOUT,
        WM_GETMINMAXINFO => {
            // SAFETY: This message supplies a writable MINMAXINFO for the duration of the call.
            let limits = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            limits.ptMinTrackSize.x = limits.ptMinTrackSize.x.max(390);
            limits.ptMinTrackSize.y = limits.ptMinTrackSize.y.max(350);
            return LRESULT(0);
        }
        WM_COMMAND if wparam.0 & 0xffff == answer::ID && wparam.0 >> 16 == EN_CHANGE as usize => {
            answer::LAYOUT
        }
        WM_COMMAND if wparam.0 & 0xffff == IDOK.0 as usize => ADVANCE,
        WM_COMMAND if wparam.0 & 0xffff == IDCANCEL.0 as usize => CLOSE,
        _ => {
            // SAFETY: Windows supplies these parameters to the callback.
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
    };
    // SAFETY: Post the action so the Rust state is accessed only in the outer message loop.
    let _ = unsafe { PostMessageW(window, next, WPARAM(0), LPARAM(0)) };
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
    use focuser_core::{BlockEngine, Database};
    use windows::Win32::UI::{
        Controls::{EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_GETSEL, EM_SCROLLCARET, EM_SETSEL},
        Input::KeyboardAndMouse::GetFocus,
    };

    #[test]
    fn native_challenge_wraps_and_submits_exactly_what_was_typed() {
        let db = Database::open_in_memory().unwrap();
        let expected = "Planned research with an exact answer and interior spaces. ".repeat(9);
        let expected = expected.trim_end();
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("example.test"));
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Read the prompt".into(),
            answer_hash: IntentionalOverride::hash_answer(expected).unwrap(),
        });
        db.create_block_list(&list).unwrap();
        let state = AppState::new_headless(BlockEngine::new(db).unwrap());
        state.note_website_block("example.test");
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        register_for_test(instance);
        let mut dialog = OverrideWindow::open(HWND::default(), &[]).unwrap();
        set_text(dialog.input, "example.test/watch");
        dialog.advance(&state);
        assert!(matches!(dialog.stage, Stage::Answer { .. }));
        let edit = dialog.active_input();
        let send = |msg, wparam, lparam| unsafe {
            SendMessageW(edit, msg, WPARAM(wparam), LPARAM(lparam)).0
        };
        let settle = |dialog: &mut OverrideWindow| {
            dialog.answer_rows.update(dialog.window, edit);
            std::thread::sleep(std::time::Duration::from_millis(150));
            dialog.answer_rows.tick(dialog.window, edit);
            dialog.layout_actions();
            dialog.answer_rows.height()
        };
        let one_row = settle(&mut dialog);
        let typed = expected.to_ascii_uppercase();
        set_text(edit, &typed);
        assert!(send(EM_GETLINECOUNT, 0, 0) > 2);
        assert!(settle(&mut dialog) > one_row);
        assert_eq!(read_text(edit), typed);
        send(EM_SETSEL, typed.len(), typed.len() as isize);
        send(EM_SCROLLCARET, 0, 0);
        assert!(send(EM_GETFIRSTVISIBLELINE, 0, 0) > 0);
        let medium =
            "An answer long enough to wrap at a narrow width and fit again in a wider window.";
        let hwnd = dialog.window;
        let resize = |width| unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                width,
                350,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        };
        resize(390);
        set_text(edit, medium);
        assert!(settle(&mut dialog) > one_row);
        send(EM_SETSEL, 1, 6);
        let selection = send(EM_GETSEL, 0, 0);
        resize(1000);
        assert_eq!(send(EM_GETLINECOUNT, 0, 0), 1);
        assert_eq!(settle(&mut dialog), one_row);
        assert_eq!(send(EM_GETSEL, 0, 0), selection);
        assert_eq!(unsafe { GetFocus() }, edit);
        assert_eq!(read_text(edit), medium);
        resize(390);
        assert!(settle(&mut dialog) > one_row);

        send(WM_CHAR, 13, 0);
        assert_eq!(read_text(edit), medium);
        set_text(edit, "Wrong");
        assert_eq!(settle(&mut dialog), one_row);
        dialog.advance(&state);
        assert!(matches!(dialog.stage, Stage::Answer { .. }));
        assert!(read_text(dialog.status).contains("does not match"));
        set_text(edit, &typed);
        dialog.advance(&state);
        assert!(matches!(dialog.stage, Stage::Duration { .. }));
        assert_eq!(dialog.active_input(), dialog.input);
        dialog.close();
    }
}
