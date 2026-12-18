//! Small native entry point for the existing website override workflow.
use focuser_common::types::EntityId;
use focuser_core::intentional_override::{OverrideReply, OverrideRequest};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::EM_SETLIMITTEXT,
            Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_INSERT, VK_SHIFT},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::AppState;

const CLASS: PCWSTR = w!("FocuserNativeOverride");
const ADVANCE: u32 = WM_APP + 3;
const CLOSE: u32 = WM_APP + 4;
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
    Granted,
}

pub struct OverrideWindow {
    window: HWND,
    label: HWND,
    input: HWND,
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

impl OverrideWindow {
    pub fn open(owner: HWND, sites: &[String]) -> anyhow::Result<Self> {
        // SAFETY: All native controls are created and used on the tray thread.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let window = CreateWindowExW(
                WS_EX_APPWINDOW,
                CLASS,
                w!("Focuser · Intentional Override"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                570,
                325,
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
                    0,
                )?;
                let input = child(
                    w!("EDIT"),
                    WS_EX_CLIENTEDGE,
                    WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    159,
                    25,
                    522,
                    100,
                )?;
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
                    0,
                )?;
                SendMessageW(input, EM_SETLIMITTEXT, WPARAM(INPUT_LIMIT), LPARAM(0));
                let dialog = Self {
                    window,
                    label,
                    input,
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
            let _ = SetFocus(self.input);
        }
    }

    pub fn handle(&mut self, message: &MSG, state: &AppState) -> bool {
        if !self.is_open() {
            return false;
        }
        if message.hwnd == self.window {
            match message.message {
                CLOSE => {
                    // SAFETY: Only the owner thread destroys this window.
                    let _ = unsafe { DestroyWindow(self.window) };
                    self.window = HWND::default();
                    return true;
                }
                ADVANCE if matches!(self.stage, Stage::Granted) => {
                    let _ = unsafe { DestroyWindow(self.window) };
                    self.window = HWND::default();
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
        let mut buffer = [0; INPUT_LIMIT + 1];
        // SAFETY: Win32 writes at most the length of the supplied buffer.
        let length = unsafe { GetWindowTextW(self.input, &mut buffer) } as usize;
        let value = String::from_utf16_lossy(&buffer[..length]);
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
            Stage::Granted => return,
        };
        let request = match &self.stage {
            Stage::Site => OverrideRequest::question(url.clone()),
            Stage::Answer { list_id, .. } => OverrideRequest::answer(url.clone(), *list_id, value),
            Stage::Duration {
                list_id, ticket, ..
            } => OverrideRequest::grant(url.clone(), *list_id, *ticket, value),
            Stage::Granted => return,
        };
        let reply = state.website_override(request).ok();
        match reply {
            Some(OverrideReply::Question {
                list_id,
                list_name,
                question,
            }) => {
                self.display(
                    &format!("{url} · {list_name}\r\n\r\n{question}"),
                    "Continue",
                );
                // SAFETY: The input is owned by this thread. The subclass is removed
                // before the field is reused for the duration.
                if !unsafe { SetWindowSubclass(self.input, Some(block_answer_paste), 1, 0) }
                    .as_bool()
                {
                    set_text(self.status, "Could not secure the answer field.");
                    self.stage = Stage::Site;
                    return;
                }
                self.stage = Stage::Answer { url, list_id };
            }
            Some(OverrideReply::Verified { ticket }) => {
                if let Stage::Answer { list_id, .. } = self.stage {
                    // SAFETY: The subclass belongs to this input on the current thread.
                    unsafe {
                        let _ = RemoveWindowSubclass(self.input, Some(block_answer_paste), 1);
                    }
                    self.display(
                        &format!("{url}\r\n\r\nEnter the duration in minutes."),
                        "Start override",
                    );
                    self.stage = Stage::Duration {
                        url,
                        list_id,
                        ticket,
                    };
                }
            }
            Some(OverrideReply::Granted) => {
                crate::platform::tray::notify_overrides_changed();
                self.display(
                    "Override granted for this list. Reload the site if needed.",
                    "Close",
                );
                // SAFETY: The input is still owned by this window.
                unsafe {
                    let _ = ShowWindow(self.input, SW_HIDE);
                }
                self.stage = Stage::Granted;
            }
            Some(OverrideReply::IncorrectAnswer) => {
                set_text(self.status, "That answer does not match.")
            }
            Some(OverrideReply::InvalidDuration) => {
                set_text(self.status, "Enter a positive whole number of minutes.")
            }
            Some(OverrideReply::Unavailable | OverrideReply::AlreadyActive { .. }) => {
                // SAFETY: Removing a subclass that is not installed is harmless.
                unsafe {
                    let _ = RemoveWindowSubclass(self.input, Some(block_answer_paste), 1);
                }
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

    fn display(&self, prompt: &str, button: &str) {
        set_text(self.label, prompt);
        set_text(self.input, "");
        set_text(self.button, button);
        set_text(self.status, "");
        // SAFETY: The handles belong to the GUI thread.
        unsafe {
            let _ = SetFocus(self.input);
        }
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
