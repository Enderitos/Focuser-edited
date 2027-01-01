//! Per-popup styling using the documented owner-draw menu messages.
use std::cell::RefCell;

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE},
        Graphics::Gdi::*,
        UI::{
            Accessibility::{
                HCF_HIGHCONTRASTON, HIGHCONTRASTW, HIGHCONTRASTW_FLAGS, MSAA_MENU_SIG, MSAAMENUINFO,
            },
            Controls::{
                DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_SELECTED, ODT_MENU,
            },
            HiDpi::{
                GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI, SystemParametersInfoForDpi,
            },
            WindowsAndMessaging::*,
        },
    },
    core::PWSTR,
};

use super::{Action, Row};

const BACKGROUND: COLORREF = COLORREF(0x242424);
const HIGHLIGHT: COLORREF = COLORREF(0x383838);
const TEXT: COLORREF = COLORREF(0xf2f2f2);
const SECONDARY: COLORREF = COLORREF(0xa8a8a8);
const RULE: COLORREF = COLORREF(0x494949);

thread_local! {
    static ACTIVE: RefCell<Option<Style>> = const { RefCell::new(None) };
}

struct Object(HGDIOBJ);

impl Object {
    fn new(handle: HGDIOBJ) -> Option<Self> {
        (!handle.is_invalid()).then_some(Self(handle))
    }

    fn brush(color: COLORREF) -> Option<Self> {
        // SAFETY: CreateSolidBrush creates a private GDI resource.
        Self::new(unsafe { CreateSolidBrush(color) }.into())
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: This object is owned here and no longer selected into a DC.
            unsafe {
                #[cfg(test)]
                windows::Win32::Foundation::SetLastError(windows::Win32::Foundation::WIN32_ERROR(
                    0,
                ));
                let deleted = DeleteObject(self.0).as_bool();
                #[cfg(test)]
                {
                    // DeleteObject does not document an extended error. Log it only as a clue.
                    let error = (!deleted).then(|| windows::Win32::Foundation::GetLastError().0);
                    tests::record_deletion(self.0, deleted, error);
                }
                if !deleted {
                    tracing::warn!("Could not release a dark tray GDI object");
                }
            }
        }
    }
}

// Windows accessibility reads this header directly via dwItemData.
#[repr(C)]
struct Item {
    accessibility: MSAAMENUINFO,
    _accessible_label: Box<[u16]>,
    menu: HMENU,
    position: u32,
    label: RefCell<Vec<u16>>,
    mnemonic: Option<char>,
    suffix: Option<(usize, i32)>,
    width: u32,
    submenu: bool,
    separator: bool,
}

pub(super) struct Style {
    owner: HWND,
    font: Object,
    background: Object,
    highlight: Object,
    // Each allocation stays at a fixed address until the native menu is destroyed.
    items: Vec<Box<Item>>,
    height: u32,
    dpi: u32,
    width_limit: i32,
}

impl Style {
    pub(super) fn new(owner: HWND, anchor: RECT) -> Option<Self> {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: Win32 writes to initialized structures and supplies the monitor handle.
        unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&raw mut contrast).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
            )
            .ok()?;
            if !supports_dark(contrast.dwFlags) {
                return None;
            }
            let monitor = MonitorFromPoint(
                POINT {
                    x: (anchor.left + anchor.right) / 2,
                    y: anchor.top,
                },
                MONITOR_DEFAULTTONEAREST,
            );
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return None;
            }
            // The taskbar window at the icon carries Explorer's monitor DPI.
            // If the shell could only provide a cursor point, use the monitor query.
            let mut dpi = if anchor.right > anchor.left && anchor.bottom > anchor.top {
                GetDpiForWindow(WindowFromPoint(POINT {
                    x: (anchor.left + anchor.right) / 2,
                    y: (anchor.top + anchor.bottom) / 2,
                }))
            } else {
                0
            };
            if dpi == 0 {
                let mut x = 0;
                GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut dpi).ok()?;
            }
            Self::for_dpi(owner, dpi, info.rcWork.right - info.rcWork.left)
        }
    }

    fn for_dpi(owner: HWND, dpi: u32, work_width: i32) -> Option<Self> {
        if dpi == 0 {
            return None;
        }
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: The initialized metrics and resulting log font are valid for these calls.
        let font = unsafe {
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&raw mut metrics).cast()),
                0,
                dpi,
            )
            .ok()?;
            Object::new(CreateFontIndirectW(&metrics.lfMenuFont).into())?
        };
        Some(Self {
            owner,
            font,
            background: Object::brush(BACKGROUND)?,
            highlight: Object::brush(HIGHLIGHT)?,
            items: Vec::new(),
            height: scale(24, dpi)
                .max(metrics.lfMenuFont.lfHeight.unsigned_abs() as i32 + scale(8, dpi))
                as u32,
            dpi,
            width_limit: scale(560, dpi).min(work_width - scale(48, dpi)).max(1),
        })
    }

    pub(super) fn prepare(&mut self, menu: HMENU, rows: &[Row]) -> Option<()> {
        // SAFETY: A private memory DC is destroyed on this thread before the menu
        // is tracked. The selected font cannot outlive this DC's preparation scope.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let old = SelectObject(dc, self.font.0);
            let result = if old.is_invalid() {
                None
            } else {
                let result = self.style_rows(menu, rows, dc);
                let restored = SelectObject(dc, old);
                #[cfg(not(test))]
                let _ = restored;
                #[cfg(test)]
                if restored != self.font.0 {
                    eprintln!(
                        "prepare: font restore returned {restored:?}; expected {:?}",
                        self.font.0
                    );
                }
                result
            };
            if !DeleteDC(dc).as_bool() {
                #[cfg(test)]
                eprintln!("prepare: DeleteDC failed for {dc:?}");
                return None;
            }
            result
        }
    }

    fn style_rows(&mut self, menu: HMENU, rows: &[Row], dc: HDC) -> Option<()> {
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: HBRUSH(self.background.0.0),
            ..Default::default()
        };
        // SAFETY: The menu tree and the selected GDI font live throughout preparation.
        unsafe {
            SetMenuInfo(menu, &info).ok()?;
            for (position, row) in rows.iter().enumerate() {
                let separator = matches!(row.action, Action::Separator);
                let submenu = matches!(row.action, Action::Submenu(_));
                let label: Vec<_> = row
                    .label
                    .chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect::<String>()
                    .encode_utf16()
                    .collect();
                let mut extent = SIZE::default();
                if !separator && !GetTextExtentPoint32W(dc, &label, &mut extent).as_bool() {
                    return None;
                }
                let suffix = label
                    .windows(2)
                    .rposition(|pair| pair == [32, 40])
                    .and_then(|offset| {
                        let mut size = SIZE::default();
                        GetTextExtentPoint32W(dc, &label[offset + 1..], &mut size)
                            .as_bool()
                            .then_some((offset, size.cx))
                    });
                let mut accessible_label: Box<[u16]> = label.iter().copied().chain([0]).collect();
                let item = Box::new(Item {
                    accessibility: MSAAMENUINFO {
                        dwMSAASignature: MSAA_MENU_SIG as u32,
                        cchWText: label.len() as u32,
                        pszWText: PWSTR(accessible_label.as_mut_ptr()),
                    },
                    _accessible_label: accessible_label,
                    menu,
                    position: position as u32,
                    label: RefCell::new(label),
                    mnemonic: row
                        .label
                        .chars()
                        .find(|ch| ch.is_alphanumeric())
                        .and_then(|ch| ch.to_lowercase().next()),
                    suffix,
                    width: (extent.cx + scale(42, self.dpi)).min(self.width_limit) as u32,
                    submenu,
                    separator,
                });
                let item_data = (&raw const *item) as usize;
                self.items.push(item);
                // Preserve the original command and submenu link. Our callbacks
                // validate this address against the session before using the item.
                let data = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_DATA,
                    fType: if separator {
                        MFT_SEPARATOR | MFT_OWNERDRAW
                    } else {
                        MFT_OWNERDRAW
                    },
                    dwItemData: item_data,
                    ..Default::default()
                };
                SetMenuItemInfoW(menu, position as u32, true, &data).ok()?;
                if let Action::Submenu(children) = &row.action {
                    let child = GetSubMenu(menu, position as i32);
                    if child.is_invalid() {
                        return None;
                    }
                    self.style_rows(child, children, dc)?;
                }
            }
        }
        Some(())
    }

    fn item(&self, data: usize) -> Option<&Item> {
        self.items
            .iter()
            .map(Box::as_ref)
            .find(|item| (*item as *const Item) as usize == data)
    }

    fn key(&self, menu: HMENU, key: char) -> Option<LRESULT> {
        let key = key.to_lowercase().next()?;
        let mut matches = self
            .items
            .iter()
            .map(Box::as_ref)
            .filter(|item| item.menu == menu && item.mnemonic == Some(key));
        let first = matches.next()?;
        let Some(second) = matches.next() else {
            return Some(menu_char(
                first.position,
                if first.submenu {
                    MNC_SELECT
                } else {
                    MNC_EXECUTE
                },
            ));
        };
        // SAFETY: The active tracked menu is owned by this same thread.
        let highlighted = |item: &&Item| unsafe {
            GetMenuState(menu, item.position, MF_BYPOSITION) & MF_HILITE.0 != 0
        };
        let next = if highlighted(&first) {
            second
        } else {
            std::iter::once(second)
                .chain(matches)
                .skip_while(|item| !highlighted(item))
                .nth(1)
                .unwrap_or(first)
        };
        Some(menu_char(next.position, MNC_SELECT))
    }

    fn paint(&self, item: &Item, draw: &DRAWITEMSTRUCT) {
        let dc = draw.hDC;
        let rect = draw.rcItem;
        let pad = scale(10, self.dpi);
        // SAFETY: The DRAWITEM DC and rectangle are valid for this dispatch. Only use
        // stock objects and the session-owned font/brushes, restoring all DC state.
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            let brush = if draw.itemState.0 & ODS_SELECTED.0 != 0 {
                &self.highlight
            } else {
                &self.background
            };
            FillRect(dc, &rect, HBRUSH(brush.0.0));
            if item.separator {
                let middle = rect.top + (rect.bottom - rect.top) / 2;
                SetDCBrushColor(dc, RULE);
                FillRect(
                    dc,
                    &RECT {
                        left: rect.left + pad,
                        right: rect.right - pad,
                        top: middle,
                        bottom: middle + 1,
                    },
                    HBRUSH(GetStockObject(DC_BRUSH).0),
                );
            } else {
                let previous_font = SelectObject(dc, self.font.0);
                #[cfg(not(test))]
                let _ = previous_font;
                #[cfg(test)]
                if previous_font.is_invalid() {
                    eprintln!("paint: SelectObject(font) failed for {dc:?}");
                }
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(
                    dc,
                    if draw.itemState.0 & (ODS_DISABLED.0 | ODS_GRAYED.0) != 0 {
                        SECONDARY
                    } else {
                        TEXT
                    },
                );
                let mut label = RECT {
                    left: rect.left + pad,
                    right: rect.right - scale(22, self.dpi),
                    ..rect
                };
                let mut text = item.label.borrow_mut();
                let format = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
                if let Some((offset, width)) = item.suffix
                    && width < (label.right - label.left) / 2
                {
                    let (main, suffix) = text.split_at_mut(offset);
                    let mut end = label;
                    end.left = end.right - width;
                    label.right = end.left - scale(6, self.dpi);
                    DrawTextW(dc, main, &mut label, format);
                    SetTextColor(dc, SECONDARY);
                    DrawTextW(dc, &mut suffix[1..], &mut end, format);
                } else {
                    DrawTextW(dc, &mut text, &mut label, format);
                }
                if item.submenu {
                    let x = rect.right - scale(12, self.dpi);
                    let y = rect.top + (rect.bottom - rect.top) / 2;
                    let half = scale(4, self.dpi);
                    SelectObject(dc, GetStockObject(NULL_PEN));
                    SelectObject(dc, GetStockObject(DC_BRUSH));
                    SetDCBrushColor(dc, SECONDARY);
                    let _ = Polygon(
                        dc,
                        &[
                            POINT {
                                x: x - half,
                                y: y - half,
                            },
                            POINT { x, y },
                            POINT {
                                x: x - half,
                                y: y + half,
                            },
                        ],
                    );
                }
            }
            let restored = RestoreDC(dc, saved);
            #[cfg(not(test))]
            let _ = restored;
            #[cfg(test)]
            if !restored.as_bool() {
                eprintln!("paint: RestoreDC failed for {dc:?}, saved={saved}");
            }
        }
    }
}

fn supports_dark(flags: HIGHCONTRASTW_FLAGS) -> bool {
    !flags.contains(HCF_HIGHCONTRASTON)
}

fn scale(value: i32, dpi: u32) -> i32 {
    ((value as i64 * i64::from(dpi) + 48) / 96) as i32
}

fn menu_char(position: u32, action: u32) -> LRESULT {
    LRESULT(((action << 16) | (position & 0xffff)) as isize)
}

pub(super) struct Active;

impl Active {
    pub(super) fn enter(style: Style) -> Result<Self, Style> {
        ACTIVE.with_borrow_mut(|active| {
            if active.is_some() {
                return Err(style);
            }
            *active = Some(style);
            Ok(Self)
        })
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.with_borrow_mut(|active| {
            active.take();
        });
    }
}

/// Receives the Win32-provided menu message and synchronous structure pointer.
pub(in crate::platform::tray) unsafe fn message(
    owner: HWND,
    message: u32,
    wparam: usize,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if !matches!(message, WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    ACTIVE.with(|active| {
        let active = active.try_borrow_mut().ok()?;
        let style = active.as_ref().filter(|style| style.owner == owner)?;
        match message {
            WM_MEASUREITEM if wparam == 0 && lparam.0 != 0 => {
                // SAFETY: WM_MEASUREITEM supplies a mutable pointer for the duration of this message.
                let measure = unsafe { &mut *(lparam.0 as *mut MEASUREITEMSTRUCT) };
                if measure.CtlType != ODT_MENU {
                    return None;
                }
                let item = style.item(measure.itemData)?;
                measure.itemWidth = item.width;
                measure.itemHeight = if item.separator {
                    scale(9, style.dpi) as u32
                } else {
                    style.height
                };
                Some(LRESULT(1))
            }
            WM_DRAWITEM if wparam == 0 && lparam.0 != 0 => {
                // SAFETY: WM_DRAWITEM supplies a valid structure for this dispatch.
                let draw = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                if draw.CtlType != ODT_MENU {
                    return None;
                }
                let item = style.item(draw.itemData)?;
                if item.menu.0 != draw.hwndItem.0 {
                    return None;
                }
                style.paint(item, draw);
                Some(LRESULT(1))
            }
            WM_MENUCHAR => style.key(
                HMENU(lparam.0 as *mut _),
                char::from_u32((wparam & 0xffff) as u32)?,
            ),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests;
