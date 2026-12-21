//! Use Win32's popup tracking and paint the two menu rows in Focuser's colors.
use std::cell::Cell;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, POINT, SIZE, WPARAM},
        Graphics::Gdi::*,
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED, ODT_MENU},
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
                SetThreadDpiAwarenessContext, SystemParametersInfoForDpi,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, Result, w},
};

use super::{OPEN, QUIT};

const ITEMS: [(usize, PCWSTR); 2] = [(OPEN, w!("Open Focuser")), (QUIT, w!("Quit"))];

struct Popup(HMENU);

impl Popup {
    fn new() -> Result<Self> {
        // SAFETY: The menu is private to this thread and owns copied labels.
        unsafe {
            let menu = Self(CreatePopupMenu()?);
            for (command, label) in ITEMS {
                AppendMenuW(menu.0, MF_STRING, command, label)?;
            }
            Ok(menu)
        }
    }

    fn style(&self, style: &Style) -> Result<()> {
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: style.background,
            ..Default::default()
        };
        let item = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE,
            fType: MFT_OWNERDRAW,
            ..Default::default()
        };
        // SAFETY: Win32 copies the descriptors. The brushes outlive the menu.
        unsafe {
            SetMenuInfo(self.0, &info)?;
            for (command, _) in ITEMS {
                // Keep the string already associated with the item for accessibility.
                SetMenuItemInfoW(self.0, command as u32, false, &item)?;
            }
        }
        Ok(())
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: This is the menu returned by CreatePopupMenu.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

struct Style {
    background: HBRUSH,
    selected: HBRUSH,
    font: HFONT,
    padding: i32,
    row_height: u32,
    row_width: u32,
}

thread_local! {
    static STYLE: Cell<Option<Style>> = const { Cell::new(None) };
}

impl Style {
    fn new(window: HWND, point: POINT) -> Result<Option<Self>> {
        // SAFETY: All structures are initialized, and the borrowed screen DC
        // and its previous font are restored before returning.
        unsafe {
            let mut contrast = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
                Default::default(),
            )?;
            if contrast.dwFlags.contains(HCF_HIGHCONTRASTON) {
                return Ok(None);
            }
            let dpi = GetDpiForWindow(WindowFromPoint(point));
            let dpi = if dpi == 0 { GetDpiForSystem() } else { dpi };
            let scale = |pixels: u32| (pixels * dpi + 48) / 96;
            let mut metrics = NONCLIENTMETRICSW {
                cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()),
                0,
                dpi,
            )?;
            let mut style = Self {
                background: CreateSolidBrush(COLORREF(0x2b1d21)),
                selected: CreateSolidBrush(COLORREF(0x873e60)),
                font: CreateFontIndirectW(&metrics.lfMenuFont),
                padding: scale(12) as i32,
                row_height: scale(32),
                row_width: scale(148),
            };
            if style.background.0.is_null() || style.selected.0.is_null() || style.font.0.is_null()
            {
                return Err(windows::core::Error::from_win32());
            }
            let dc = GetDC(window);
            if dc.0.is_null() {
                return Err(windows::core::Error::from_win32());
            }
            let previous = SelectObject(dc, style.font);
            for (_, label) in ITEMS {
                let mut size = SIZE::default();
                if GetTextExtentPoint32W(dc, label.as_wide(), &mut size).as_bool() {
                    style.row_width = style.row_width.max((size.cx + style.padding * 2) as u32);
                    style.row_height = style.row_height.max((size.cy + scale(12) as i32) as u32);
                }
            }
            SelectObject(dc, previous);
            ReleaseDC(window, dc);
            Ok(Some(style))
        }
    }
}

impl Drop for Style {
    fn drop(&mut self) {
        // SAFETY: The menu is closed and these objects are no longer selected in any DC.
        unsafe {
            let _ = DeleteObject(self.font);
            let _ = DeleteObject(self.background);
            let _ = DeleteObject(self.selected);
        }
    }
}

pub(super) fn track(window: HWND) -> usize {
    // SAFETY: This runs on the tray thread. The temporary thread context uses
    // physical cursor coordinates and is restored after tracking.
    unsafe {
        let old_context = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = track_popup(window);
        if !old_context.0.is_null() {
            SetThreadDpiAwarenessContext(old_context);
        }
        result.unwrap_or_else(|error| {
            tracing::warn!(%error, "Could not open the Focuser tray menu");
            0
        })
    }
}

unsafe fn track_popup(window: HWND) -> Result<usize> {
    // SAFETY: The menu and all of its drawing resources stay alive through the
    // synchronous tracking call.
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point)?;
        let style = Style::new(window, point).unwrap_or_else(|error| {
            tracing::debug!(%error, "Using the system tray menu appearance");
            None
        });
        let mut menu = Popup::new()?;
        let style = match style {
            Some(style) if menu.style(&style).is_ok() => Some(style),
            Some(style) => {
                drop(menu);
                drop(style);
                menu = Popup::new()?;
                None
            }
            None => None,
        };
        STYLE.set(style);
        let _ = SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            window,
            None,
        );
        let _ = PostMessageW(window, WM_NULL, WPARAM(0), LPARAM(0));
        drop(menu);
        STYLE.set(None);
        Ok(selected.0 as usize)
    }
}

pub(super) unsafe fn handle_draw_message(message: u32, data: LPARAM) -> bool {
    if data.0 == 0 {
        return false;
    }
    let Some(style) = STYLE.take() else {
        return false;
    };
    // SAFETY: The caller forwards Win32's synchronous WM_MEASUREITEM or
    // WM_DRAWITEM. Item data is used only while the corresponding menu is open.
    let handled = unsafe {
        if message == WM_MEASUREITEM {
            let item = &mut *(data.0 as *mut MEASUREITEMSTRUCT);
            if item.CtlType == ODT_MENU {
                item.itemWidth = style.row_width;
                item.itemHeight = style.row_height;
            }
            item.CtlType == ODT_MENU
        } else {
            let item = &*(data.0 as *const DRAWITEMSTRUCT);
            if item.CtlType == ODT_MENU {
                if let Some((_, label)) = ITEMS.iter().find(|(id, _)| *id == item.itemID as usize) {
                    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
                    let brush = if selected {
                        style.selected
                    } else {
                        style.background
                    };
                    FillRect(item.hDC, &item.rcItem, brush);
                    let saved = SaveDC(item.hDC);
                    if saved != 0 {
                        SelectObject(item.hDC, style.font);
                        SetTextColor(item.hDC, COLORREF(0xf7f2f2));
                        SetBkMode(item.hDC, TRANSPARENT);
                        let mut label = label.as_wide().to_vec();
                        let mut rect = item.rcItem;
                        rect.left += style.padding;
                        DrawTextW(
                            item.hDC,
                            &mut label,
                            &mut rect,
                            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                        );
                        let _ = RestoreDC(item.hDC, saved);
                    }
                }
            }
            item.CtlType == ODT_MENU
        }
    };
    STYLE.set(Some(style));
    handled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_contains_only_open_focuser_and_quit() {
        let menu = Popup::new().unwrap();
        // SAFETY: The popup is alive and Win32 copies its strings into the provided buffer.
        unsafe {
            assert_eq!(GetMenuItemCount(menu.0), 2);
            for (index, (command, label)) in [(OPEN, "Open Focuser"), (QUIT, "Quit")]
                .into_iter()
                .enumerate()
            {
                assert_eq!(GetMenuItemID(menu.0, index as i32), command as u32);
                let mut buffer = [0; 32];
                let length = GetMenuStringW(menu.0, index as u32, Some(&mut buffer), MF_BYPOSITION);
                assert_eq!(String::from_utf16_lossy(&buffer[..length as usize]), label);
            }
        }
    }
}
