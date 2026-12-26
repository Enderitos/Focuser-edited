//! The classic Intentional Override answer edit keeps native wrapping and selection.
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{GetDC, GetTextMetricsW, HGDIOBJ, ReleaseDC, SelectObject, TEXTMETRICW},
    System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::{
        Controls::{EM_GETLINECOUNT, EM_REPLACESEL, EM_SCROLLCARET},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub(super) const ID: usize = 110;
pub(super) const TIMER: usize = 1;
pub(super) const LAYOUT: u32 = WM_APP + 39;
pub(super) const HEIGHT: i32 = 25;
const DURATION: Duration = Duration::from_millis(140);
const CF_UNICODETEXT: u32 = 13;

pub(super) struct Rows {
    height: i32,
    from: i32,
    target: i32,
    started: Instant,
    max_height: Option<i32>,
}

impl Rows {
    pub(super) fn new(control: HWND, max_height: Option<i32>) -> anyhow::Result<Self> {
        // SAFETY: The control is owned by this thread; the callback holds no references.
        anyhow::ensure!(
            unsafe { SetWindowSubclass(control, Some(single_line_edit), 1, 0) }.as_bool(),
            "could not initialize the Intentional Override answer field"
        );
        Ok(Self {
            height: HEIGHT,
            from: HEIGHT,
            target: HEIGHT,
            started: Instant::now(),
            max_height,
        })
    }

    pub(super) fn height(&self) -> i32 {
        self.height
    }

    pub(super) fn update(&mut self, window: HWND, control: HWND) {
        // SAFETY: The native edit returns its current number of visual rows.
        let lines = unsafe { SendMessageW(control, EM_GETLINECOUNT, WPARAM(0), LPARAM(0)) }.0;
        let row = line_height(control);
        let two_rows = row * 2 + 6;
        let target = if lines > 1 && self.max_height.is_none_or(|limit| two_rows <= limit) {
            two_rows.max(HEIGHT)
        } else {
            // The fixed settings layout may have room for just one full row.
            (row + 6).max(HEIGHT)
        };
        if self.target == target {
            return;
        }
        self.from = self.height;
        self.target = target;
        self.started = Instant::now();
        // SAFETY: The dialog owns this timer, and destruction also cancels it.
        if unsafe { SetTimer(window, TIMER, 15, None) } == 0 {
            self.started -= DURATION;
            self.tick(window, control);
        }
    }

    pub(super) fn tick(&mut self, window: HWND, control: HWND) {
        let progress = (self.started.elapsed().as_secs_f32() / DURATION.as_secs_f32()).min(1.0);
        let eased = 1.0 - (1.0 - progress).powi(2);
        let height = self.from + ((self.target - self.from) as f32 * eased).round() as i32;
        if height != self.height {
            let mut rect = RECT::default();
            // SAFETY: Resize the existing edit without moving it or changing focus/selection.
            unsafe {
                if GetWindowRect(control, &mut rect).is_ok()
                    && SetWindowPos(
                        control,
                        None,
                        0,
                        0,
                        rect.right - rect.left,
                        height,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .is_ok()
                {
                    self.height = height;
                    SendMessageW(control, EM_SCROLLCARET, WPARAM(0), LPARAM(0));
                }
            }
        }
        if progress == 1.0 {
            // SAFETY: No timer is needed once the field reaches its target.
            let _ = unsafe { KillTimer(window, TIMER) };
        }
    }
}

fn line_height(control: HWND) -> i32 {
    // SAFETY: Measure using the edit control's DC and current font. Restore
    // the original DC object before releasing it.
    unsafe {
        let dc = GetDC(control);
        if dc.is_invalid() {
            return 16;
        }
        let font = SendMessageW(control, WM_GETFONT, WPARAM(0), LPARAM(0));
        let previous = (font.0 != 0).then(|| SelectObject(dc, HGDIOBJ(font.0 as _)));
        let mut metrics = TEXTMETRICW::default();
        let measured = GetTextMetricsW(dc, &mut metrics).as_bool();
        if let Some(previous) = previous {
            SelectObject(dc, previous);
        }
        ReleaseDC(control, dc);
        if measured { metrics.tmHeight } else { 16 }
    }
}

fn single_line_prefix(text: &[u16]) -> &[u16] {
    let end = text
        .iter()
        .position(|&ch| matches!(ch, 0 | 10 | 13))
        .unwrap_or(text.len());
    &text[..end]
}

fn clipboard_line(control: HWND) -> Option<Vec<u16>> {
    // SAFETY: The clipboard handles remain valid while the clipboard is open
    // and their global memory is locked. Bound the copy by its allocation.
    unsafe {
        OpenClipboard(control).ok()?;
        let text = (|| {
            let handle = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
            let ptr = GlobalLock(handle).cast::<u16>();
            if ptr.is_null() {
                return None;
            }
            let len = GlobalSize(handle) / size_of::<u16>();
            let slice = std::slice::from_raw_parts(ptr, len);
            let value = single_line_prefix(slice)
                .iter()
                .copied()
                .chain([0])
                .collect();
            let _ = GlobalUnlock(handle);
            Some(value)
        })();
        let _ = CloseClipboard();
        text
    }
}

unsafe extern "system" fn single_line_edit(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            // SAFETY: This subclass is attached to the control on this thread.
            let _ = unsafe { RemoveWindowSubclass(control, Some(single_line_edit), id) };
        }
        WM_SIZE | WM_SETTEXT | WM_SETFONT => {
            // SAFETY: Reflow after the edit has processed its new client size.
            unsafe {
                if let Ok(parent) = GetParent(control) {
                    let _ = PostMessageW(parent, LAYOUT, WPARAM(0), LPARAM(0));
                }
            }
        }
        WM_CHAR if matches!(wparam.0, 10 | 13) => return LRESULT(0),
        WM_PASTE => {
            // SAFETY: Query the style on the live edit before inserting clipboard text.
            let style = unsafe { GetWindowLongW(control, GWL_STYLE) } as u32;
            if style & (WS_DISABLED.0 | ES_READONLY as u32) == 0
                && let Some(text) = clipboard_line(control)
            {
                // SAFETY: The edit consumes the string synchronously and manages undo/selection.
                unsafe {
                    SendMessageW(
                        control,
                        EM_REPLACESEL,
                        WPARAM(1),
                        LPARAM(text.as_ptr() as isize),
                    )
                };
            }
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: Forward the original window message to the next procedure.
    unsafe { DefSubclassProc(control, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::single_line_prefix;

    #[test]
    fn paste_keeps_whitespace_and_stops_at_a_real_line_end() {
        for (input, expected) in [
            ("  Long answer  ", "  Long answer  "),
            ("one\r\ntwo", "one"),
            ("é\ntwo", "é"),
        ] {
            let input = input.encode_utf16().chain([0]).collect::<Vec<_>>();
            assert_eq!(
                String::from_utf16(single_line_prefix(&input)).unwrap(),
                expected
            );
        }
    }
}
