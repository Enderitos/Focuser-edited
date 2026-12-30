//! The notification-area flyout owns its HWND and native accessibility controls
//! for one opening. DWM supplies the material; GDI paints just the foreground.
use std::{cell::Cell, ffi::c_void};

use windows::{
    UI::ViewManagement::{UIColorType, UISettings},
    Win32::{
        Foundation::{
            BOOL, COLORREF, E_FAIL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT,
            RPC_E_CHANGED_MODE, SIZE, WPARAM,
        },
        Graphics::{Dwm::*, Gdi::*},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
            Power::*,
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::*,
            HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use super::{Action, OPEN, PhysicalDpi, QUIT, Row};

const CLASS: PCWSTR = w!("FocuserTrayAcrylic");
const BUTTON_ID: usize = 100;

pub(super) fn acrylic_accent() -> Option<u32> {
    // SAFETY: These APIs write the initialized preference structures. Balance
    // the COM apartment so the WinRT binding cannot start a persistent MTA
    // on the first request. If already initialized, use the current apartment.
    unsafe {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let mut power = SYSTEM_POWER_STATUS::default();
        if SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
            Default::default(),
        )
        .is_err()
            || contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
            || GetSystemPowerStatus(&mut power).is_err()
            || power.SystemStatusFlag != 0
            || GetSystemMetrics(SM_REMOTESESSION) != 0
        {
            return None;
        }
        let apartment = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if apartment.is_err() && apartment != RPC_E_CHANGED_MODE {
            return None;
        }
        let accent = UISettings::new().ok().and_then(|settings| {
            if settings.AdvancedEffectsEnabled() != Ok(true) {
                return None;
            }
            let mut argb = 0xff4282ce;
            if let Ok(color) = settings.GetColorValue(UIColorType::Accent) {
                argb = u32::from_be_bytes([color.A, color.R, color.G, color.B]);
            } else {
                let _ = DwmGetColorizationColor(&mut argb, &mut BOOL::default());
            }
            Some(argb)
        });
        if apartment.is_ok() {
            CoUninitialize();
        }
        accent
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Command(usize),
    Page(usize),
    Separator,
}

struct Item {
    title: Vec<u16>,
    glyph: u16,
    choice: Choice,
}

impl Item {
    fn has_submenu(&self) -> bool {
        matches!(self.choice, Choice::Page(_)) && self.glyph != 0xe72b
    }

    fn new(title: &str, glyph: u16, choice: Choice) -> Self {
        Self {
            title: title
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect::<String>()
                .encode_utf16()
                .collect(),
            glyph,
            choice,
        }
    }
}

struct Page {
    items: Vec<Item>,
    back: Option<(usize, usize)>,
    width: i32,
}

fn add_page(pages: &mut Vec<Page>, rows: &[Row], back: Option<(usize, usize)>) -> usize {
    let index = pages.len();
    pages.push(Page {
        items: Vec::new(),
        back,
        width: 0,
    });
    let mut items = Vec::new();
    if let Some((parent, _)) = back {
        items.push(Item::new("Back", 0xe72b, Choice::Page(parent)));
    }
    for row in rows {
        let (glyph, choice) = match &row.action {
            Action::Command(OPEN) => (0xe80f, Choice::Command(OPEN)),
            Action::Command(QUIT) => (0xe8ac, Choice::Command(QUIT)),
            Action::Command(id) => (0xe823, Choice::Command(*id)),
            Action::Submenu(children) => (
                0xe823,
                Choice::Page(add_page(pages, children, Some((index, items.len())))),
            ),
            Action::Separator => (0, Choice::Separator),
        };
        items.push(Item::new(&row.label, glyph, choice));
    }
    pages[index].items = items;
    index
}

struct Metrics {
    font: HFONT,
    icons: HFONT,
    highlight: HBRUSH,
    dpi: i32,
    row: i32,
    inset: i32,
    separator: i32,
}

impl Metrics {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.dpi)
    }

    fn height(&self, page: &Page) -> i32 {
        self.inset * 2
            + page
                .items
                .iter()
                .map(|item| self.item_height(item))
                .sum::<i32>()
    }

    fn item_height(&self, item: &Item) -> i32 {
        if item.choice == Choice::Separator {
            self.separator
        } else {
            self.row
        }
    }

    fn label_padding(&self, item: &Item) -> i32 {
        self.px(if item.has_submenu() { 30 } else { 12 })
    }

    fn measure_pages(&self, pages: &mut [Page], work: RECT) -> Result<()> {
        let available = work.right - work.left - self.px(12);
        if available < self.px(120) {
            return Err(Error::from_hresult(E_FAIL));
        }
        // SAFETY: The measurement DC is private to this call. Restore its font
        // and destroy the DC even if text measurement fails.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.0.is_null() {
                return Err(Error::from_win32());
            }
            let previous = SelectObject(dc, self.font);
            let measured = pages.iter_mut().try_for_each(|page| {
                let mut width = self.px(120);
                for item in page
                    .items
                    .iter()
                    .filter(|item| item.choice != Choice::Separator)
                {
                    let mut text = SIZE::default();
                    GetTextExtentPoint32W(dc, &item.title, &mut text).ok()?;
                    width = width
                        .max(text.cx + self.px(38) + self.label_padding(item) + self.inset * 2);
                }
                page.width = width.min(available);
                Ok(())
            });
            SelectObject(dc, previous);
            let _ = DeleteDC(dc);
            measured
        }
    }

    fn new(dpi: u32, accent: u32) -> Result<Self> {
        // SAFETY: All native outputs are initialized. Each GDI handle is owned by Metrics.
        unsafe {
            let mut system = NONCLIENTMETRICSW {
                cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                system.cbSize,
                Some((&mut system as *mut NONCLIENTMETRICSW).cast()),
                0,
                dpi,
            )?;
            let dpi = dpi as i32;
            system.lfMenuFont.lfQuality = ANTIALIASED_QUALITY;
            let metrics = Self {
                font: CreateFontIndirectW(&system.lfMenuFont),
                icons: CreateFontW(
                    -scale(17, dpi),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.0 as u32,
                    OUT_DEFAULT_PRECIS.0 as u32,
                    CLIP_DEFAULT_PRECIS.0 as u32,
                    ANTIALIASED_QUALITY.0 as u32,
                    DEFAULT_PITCH.0 as u32,
                    w!("Segoe MDL2 Assets"),
                ),
                highlight: CreateSolidBrush(accent_fill(accent)),
                dpi,
                row: scale(32, dpi).max(system.lfMenuFont.lfHeight.abs() + scale(12, dpi)),
                inset: scale(5, dpi),
                separator: scale(7, dpi),
            };
            if metrics.font.0.is_null()
                || metrics.icons.0.is_null()
                || metrics.highlight.0.is_null()
            {
                return Err(Error::from_win32());
            }
            Ok(metrics)
        }
    }
}

impl Drop for Metrics {
    fn drop(&mut self) {
        // SAFETY: The controls and paint DCs are gone before their resources.
        unsafe {
            let deleted = [
                DeleteObject(self.font),
                DeleteObject(self.icons),
                DeleteObject(self.highlight),
            ];
            // Commit deferred GDI deletes before the resident goes idle.
            if !GdiFlush().as_bool() || deleted.iter().any(|result| !result.as_bool()) {
                tracing::debug!("A tray flyout GDI object could not be deleted");
            }
        }
    }
}

fn scale(value: i32, dpi: i32) -> i32 {
    (value * dpi + 48) / 96
}

fn accent_fill(argb: u32) -> COLORREF {
    let blend = |shift: u32| ((((argb >> shift) & 0xff) * 2 + 32 * 3) / 5).min(110);
    COLORREF(blend(16) | blend(8) << 8 | blend(0) << 16)
}

fn fits(pages: &[Page], metrics: &Metrics, work: RECT) -> bool {
    pages
        .iter()
        .all(|page| metrics.height(page) + metrics.px(12) <= work.bottom - work.top)
}

fn place(work: RECT, anchor: RECT, width: i32, height: i32, gap: i32) -> POINT {
    let left = (anchor.left + (anchor.right - anchor.left - width) / 2)
        .clamp(work.left, work.right - width);
    let above = anchor.top - gap - height;
    let below = anchor.bottom + gap;
    let top = if above >= work.top { above } else { below };
    POINT {
        x: left,
        y: top.clamp(work.top, work.bottom - height),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Activate(usize),
    Back,
    Dismiss,
    Escape,
    PaintFailed,
}

pub(in crate::platform::tray) enum Outcome {
    Command(usize),
    Dismissed,
    Escape,
    Fallback,
}

struct WindowData {
    owner: HWND,
    metrics: Metrics,
    pages: Vec<Page>,
    page: Cell<usize>,
    event: Cell<Option<Event>>,
    destroyed: Cell<bool>,
}

impl WindowData {
    fn enqueue(&self, event: Event) {
        let pending = self.event.get();
        if pending.is_none() || (event == Event::Dismiss && pending != Some(Event::Dismiss)) {
            self.event.set(Some(event));
            // SAFETY: Wake the existing tray loop after synchronous focus loss too.
            let _ = unsafe { PostMessageW(self.owner, WM_NULL, WPARAM(0), LPARAM(0)) };
        }
    }
}

struct Window {
    handle: HWND,
    instance: HINSTANCE,
    paint_initialized: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: The window, children and local window class belong to the tray thread.
        unsafe {
            if !self.handle.0.is_null() {
                // Unpublish the borrowed pointer even if native destruction fails.
                SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
                if let Err(error) = DestroyWindow(self.handle) {
                    let _ = ShowWindow(self.handle, SW_HIDE);
                    tracing::warn!(%error, "Could not destroy the tray flyout HWND");
                }
            }
            let _ = UnregisterClassW(CLASS, self.instance);
            if self.paint_initialized {
                let _ = BufferedPaintUnInit();
            }
        }
    }
}

pub(in crate::platform::tray) struct Session {
    // Field order destroys the HWND and its children before releasing their data.
    window: Window,
    data: Box<WindowData>,
    anchor: RECT,
    work: RECT,
    buttons: Vec<(usize, HWND)>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.data.destroyed.get() {
            // Win32 may already have recycled this handle.
            self.window.handle = HWND::default();
        }
    }
}

impl Session {
    pub(super) fn open(owner: HWND, anchor: RECT, rows: &[Row], accent: u32) -> Result<Self> {
        let popup = Self::create(owner, anchor, rows, accent, compose)?;
        // SAFETY: Activation is restricted by Windows. Use the native fallback
        // if the current activation cannot support reliable outside dismissal.
        unsafe {
            let window = popup.window.handle;
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            if !SetForegroundWindow(window).as_bool() || GetForegroundWindow() != window {
                return Err(Error::from_win32());
            }
            popup.focus_first();
        }
        Ok(popup)
    }

    fn create(
        owner: HWND,
        anchor: RECT,
        rows: &[Row],
        accent: u32,
        composition: impl FnOnce(HWND) -> Result<()>,
    ) -> Result<Self> {
        let _dpi = PhysicalDpi::enter();
        // SAFETY: Creation and synchronous notifications stay on the tray thread.
        // The Box stays stable for the lifetime of the window and its controls.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            if RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: CLASS,
                ..Default::default()
            }) == 0
            {
                return Err(Error::from_win32());
            }
            let mut window = Window {
                handle: HWND::default(),
                instance,
                paint_initialized: false,
            };
            window.handle = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("Focuser tray menu"),
                WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
                anchor.left,
                anchor.top,
                1,
                1,
                owner,
                None,
                instance,
                None,
            )?;
            let monitor = MonitorFromWindow(window.handle, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return Err(Error::from_win32());
            }
            let metrics = Metrics::new(GetDpiForWindow(window.handle), accent)?;
            let mut pages = Vec::new();
            add_page(&mut pages, rows, None);
            metrics.measure_pages(&mut pages, info.rcWork)?;
            if !fits(&pages, &metrics, info.rcWork) {
                return Err(Error::from_win32());
            }
            composition(window.handle)?;
            BufferedPaintInit()?;
            window.paint_initialized = true;
            let data = Box::new(WindowData {
                owner,
                metrics,
                pages,
                page: Cell::new(0),
                event: Cell::new(None),
                destroyed: Cell::new(false),
            });
            let mut popup = Self {
                window,
                data,
                anchor,
                work: info.rcWork,
                buttons: Vec::new(),
            };
            SetWindowLongPtrW(
                popup.window.handle,
                GWLP_USERDATA,
                (&*popup.data as *const WindowData) as isize,
            );
            popup.show_page(0, None)?;
            Ok(popup)
        }
    }

    fn show_page(&mut self, index: usize, focus: Option<usize>) -> Result<()> {
        let _dpi = PhysicalDpi::enter();
        let window = self.window.handle;
        let metrics = &self.data.metrics;
        let page = &self.data.pages[index];
        let height = metrics.height(page);
        let point = place(self.work, self.anchor, page.width, height, metrics.px(5));
        // SAFETY: All controls are created, moved and destroyed on their own thread.
        unsafe {
            for (_, button) in self.buttons.drain(..) {
                DestroyWindow(button)?;
            }
            self.data.page.set(index);
            SetWindowPos(
                window,
                None,
                point.x,
                point.y,
                page.width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
            let mut y = metrics.inset;
            for (row, item) in page.items.iter().enumerate() {
                if item.choice != Choice::Separator {
                    // Escape the button's native mnemonic processing. The custom
                    // painting uses the original text with DT_NOPREFIX.
                    let title: Vec<_> = String::from_utf16_lossy(&item.title)
                        .replace('&', "&&")
                        .encode_utf16()
                        .chain([0])
                        .collect();
                    let button = CreateWindowExW(
                        Default::default(),
                        w!("BUTTON"),
                        PCWSTR(title.as_ptr()),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                        metrics.inset,
                        y,
                        page.width - metrics.inset * 2,
                        metrics.row,
                        window,
                        HMENU((BUTTON_ID + row) as *mut c_void),
                        self.window.instance,
                        None,
                    )?;
                    self.buttons.push((row, button));
                }
                y += metrics.item_height(item);
            }
            let _ = InvalidateRect(window, None, false);
            if GetForegroundWindow() == window {
                if let Some((_, button)) = self.buttons.iter().find(|(row, _)| Some(*row) == focus)
                {
                    let _ = SetFocus(*button);
                } else {
                    self.focus_first();
                }
            }
        }
        Ok(())
    }

    fn focus_first(&self) {
        if let Some((_, handle)) = self.buttons.first() {
            // SAFETY: This is a live child on the calling thread.
            let _ = unsafe { SetFocus(*handle) };
        }
    }

    pub(in crate::platform::tray) fn update(&mut self) -> Option<Outcome> {
        let event = self.data.event.take()?;
        let page = &self.data.pages[self.data.page.get()];
        let choice = match event {
            Event::Dismiss => return Some(Outcome::Dismissed),
            Event::Escape => return Some(Outcome::Escape),
            Event::PaintFailed => return Some(Outcome::Fallback),
            Event::Back => {
                let (parent, row) = page.back?;
                return self
                    .show_page(parent, Some(row))
                    .err()
                    .map(|_| Outcome::Fallback);
            }
            Event::Activate(row) => page.items.get(row)?.choice,
        };
        match choice {
            Choice::Command(id) => Some(Outcome::Command(id)),
            Choice::Page(next) => {
                let focus = page
                    .back
                    .filter(|(parent, _)| *parent == next)
                    .map(|(_, row)| row);
                self.show_page(next, focus).err().map(|_| Outcome::Fallback)
            }
            Choice::Separator => None,
        }
    }

    /// Keyboard input stays in native controls, with menu-style arrow navigation.
    pub(in crate::platform::tray) fn handle(&self, msg: &MSG) -> bool {
        let Some(index) = self
            .buttons
            .iter()
            .position(|(_, button)| *button == msg.hwnd)
        else {
            return false;
        };
        let row = self.buttons[index].0;
        let items = &self.data.pages[self.data.page.get()].items;
        // SAFETY: Focus is only assigned to a child window on this same thread.
        unsafe {
            if msg.message == WM_MOUSEMOVE {
                if GetFocus() != msg.hwnd {
                    let _ = SetFocus(msg.hwnd);
                }
                return false;
            }
            if msg.message != WM_KEYDOWN {
                return false;
            }
            let last = self.buttons.len() - 1;
            let key = VIRTUAL_KEY(msg.wParam.0 as u16);
            if msg.lParam.0 & (1 << 30) != 0
                && matches!(key, VK_RETURN | VK_RIGHT | VK_LEFT | VK_ESCAPE)
            {
                return true;
            }
            let next = match key {
                VK_ESCAPE => {
                    self.data.enqueue(Event::Escape);
                    return true;
                }
                VK_LEFT => {
                    self.data.enqueue(Event::Back);
                    return true;
                }
                VK_RIGHT => {
                    if matches!(items[row].choice, Choice::Page(_)) {
                        self.data.enqueue(Event::Activate(row));
                    }
                    return true;
                }
                VK_RETURN => {
                    self.data.enqueue(Event::Activate(row));
                    return true;
                }
                VK_UP => {
                    if index == 0 {
                        last
                    } else {
                        index - 1
                    }
                }
                VK_DOWN => {
                    if index == last {
                        0
                    } else {
                        index + 1
                    }
                }
                VK_TAB if GetKeyState(VK_SHIFT.0 as i32) < 0 => {
                    if index == 0 {
                        last
                    } else {
                        index - 1
                    }
                }
                VK_TAB => {
                    if index == last {
                        0
                    } else {
                        index + 1
                    }
                }
                VK_HOME => 0,
                VK_END => last,
                _ => return false,
            };
            let _ = SetFocus(self.buttons[next].1);
        }
        true
    }
}

fn compose(hwnd: HWND) -> Result<()> {
    fn attribute<T>(hwnd: HWND, name: DWMWINDOWATTRIBUTE, value: T) -> Result<()> {
        // SAFETY: The live HWND and typed attributes match the DWM API.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                name,
                (&value as *const T).cast(),
                size_of::<T>() as u32,
            )
        }
    }
    // The transient backdrop was introduced in Windows 11 build 22621.
    // Keep its normal DWM border and extend the frame over the alpha-cleared client.
    // SAFETY: Read composition state and apply documented attributes to this HWND.
    unsafe {
        DwmIsCompositionEnabled()?.ok()?;
    }
    attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL(1))?;
    attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND)?;
    attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW)?;
    // SAFETY: Negative margins extend the documented DWM sheet over the client area.
    unsafe {
        DwmExtendFrameIntoClientArea(
            hwnd,
            &MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            },
        )?;
    }
    if backdrop_type(hwnd)? != DWMSBT_TRANSIENTWINDOW {
        return Err(Error::from_hresult(E_FAIL));
    }
    tracing::debug!("DWM reported DWMSBT_TRANSIENTWINDOW for the tray flyout");
    Ok(())
}

fn backdrop_type(hwnd: HWND) -> Result<DWM_SYSTEMBACKDROP_TYPE> {
    let mut applied = DWMSBT_AUTO;
    // SAFETY: The HWND is live and DWM writes the documented attribute type.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw mut applied).cast(),
            size_of_val(&applied) as u32,
        )?;
    }
    Ok(applied)
}

unsafe extern "system" fn wndproc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: The private class uses an address owned by the Session. The
    // address stays live through destruction, and Win32 supplies paint data.
    unsafe {
        // Keep a frame style for DWM corner rounding, with a full-size client.
        if message == WM_NCCALCSIZE {
            return LRESULT(0);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowData;
        if let Some(data) = pointer.as_ref() {
            match message {
                WM_NCDESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    data.destroyed.set(true);
                    data.enqueue(Event::Dismiss);
                }
                WM_ACTIVATE if wp.0 as u16 == WA_INACTIVE as u16 => data.enqueue(Event::Dismiss),
                WM_CLOSE => {
                    data.enqueue(Event::Dismiss);
                    return LRESULT(0);
                }
                WM_CANCELMODE
                | WM_DISPLAYCHANGE
                | WM_DPICHANGED
                | WM_SETTINGCHANGE
                | WM_DWMCOMPOSITIONCHANGED => data.enqueue(Event::Dismiss),
                WM_COMMAND if wp.0 >> 16 == 0 && lp.0 != 0 => {
                    let id = wp.0 & 0xffff;
                    let source = HWND(lp.0 as *mut c_void);
                    if id >= BUTTON_ID && GetDlgItem(hwnd, id as i32) == Ok(source) {
                        data.enqueue(Event::Activate(id - BUTTON_ID));
                    }
                }
                WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
                WM_DRAWITEM if lp.0 != 0 => {
                    let item = &*(lp.0 as *const DRAWITEMSTRUCT);
                    let page = &data.pages[data.page.get()];
                    if item.CtlType == ODT_BUTTON
                        && let Some(row) = (item.CtlID as usize)
                            .checked_sub(BUTTON_ID)
                            .and_then(|id| page.items.get(id))
                    {
                        if !paint_button(item, row, &data.metrics) {
                            data.enqueue(Event::PaintFailed);
                        }
                        return LRESULT(1);
                    }
                }
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    let page = &data.pages[data.page.get()];
                    if !paint_background(dc, paint.rcPaint, page, &data.metrics) {
                        data.enqueue(Event::PaintFailed);
                    }
                    let _ = EndPaint(hwnd, &paint);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, message, wp, lp)
    }
}

fn paint_background(target: HDC, bounds: RECT, page: &Page, metrics: &Metrics) -> bool {
    if bounds.left >= bounds.right || bounds.top >= bounds.bottom {
        return true;
    }
    // SAFETY: The buffer starts with explicit zero alpha so the client exposes
    // the DWM sheet. Only the separators update that alpha before compositing.
    unsafe {
        let mut dc = HDC::default();
        let params = BP_PAINTPARAMS {
            cbSize: size_of::<BP_PAINTPARAMS>() as u32,
            dwFlags: BPPF_ERASE,
            ..Default::default()
        };
        let buffer = BeginBufferedPaint(target, &bounds, BPBF_TOPDOWNDIB, Some(&params), &mut dc);
        if buffer == 0 {
            return false;
        }
        let mut y = metrics.inset;
        let mut painted = true;
        for item in &page.items {
            if item.choice == Choice::Separator {
                let inset = metrics.inset + metrics.px(6);
                let top = y + metrics.separator / 2;
                let line = RECT {
                    left: inset.max(bounds.left),
                    right: (page.width - inset).min(bounds.right),
                    top,
                    bottom: top + 1,
                };
                if top >= bounds.top && top < bounds.bottom && line.left < line.right {
                    painted &= FillRect(dc, &line, HBRUSH(GetStockObject(GRAY_BRUSH).0)) != 0;
                    painted &= BufferedPaintSetAlpha(buffer, Some(&line), 255).is_ok();
                }
            }
            y += metrics.item_height(item);
        }
        EndBufferedPaint(buffer, painted).is_ok() && painted
    }
}

fn paint_button(item: &DRAWITEMSTRUCT, row: &Item, metrics: &Metrics) -> bool {
    // SAFETY: The paint buffer and DC are valid for this call. Restore selected
    // objects before ending the buffer. Black/zero alpha leaves DWM visible.
    unsafe {
        let mut dc = HDC::default();
        let params = BP_PAINTPARAMS {
            cbSize: size_of::<BP_PAINTPARAMS>() as u32,
            dwFlags: BPPF_ERASE,
            ..Default::default()
        };
        let buffer = BeginBufferedPaint(
            item.hDC,
            &item.rcItem,
            BPBF_TOPDOWNDIB,
            Some(&params),
            &mut dc,
        );
        if buffer == 0 {
            return false;
        }
        let rect = item.rcItem;
        let saved = SaveDC(dc);
        if saved != 0 {
            if item.itemState.0 & (ODS_FOCUS.0 | ODS_SELECTED.0) != 0 {
                SelectObject(dc, metrics.highlight);
                SelectObject(dc, GetStockObject(NULL_PEN));
                let radius = metrics.px(13);
                let _ = RoundRect(
                    dc,
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    radius,
                    radius,
                );
            }
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0xf7f2ee));
            SelectObject(dc, metrics.icons);
            let mut icon_rect = RECT {
                left: rect.left + metrics.px(11),
                ..rect
            };
            let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
            DrawTextW(dc, &mut [row.glyph], &mut icon_rect, flags);
            if row.has_submenu() {
                icon_rect.left = rect.right - metrics.px(22);
                DrawTextW(dc, &mut [0xe76c], &mut icon_rect, flags);
            }
            SelectObject(dc, metrics.font);
            let mut text_rect = RECT {
                left: rect.left + metrics.px(38),
                right: rect.right - metrics.label_padding(row),
                ..rect
            };
            DrawTextW(
                dc,
                &mut row.title.clone(),
                &mut text_rect,
                flags | DT_END_ELLIPSIS,
            );
            let _ = RestoreDC(dc, saved);
        }
        let mut bits = std::ptr::null_mut();
        let mut stride = 0;
        let painted = saved != 0
            && GetBufferedPaintBits(buffer, &mut bits, &mut stride).is_ok()
            && !bits.is_null()
            && stride >= rect.right - rect.left;
        if painted {
            for y in 0..rect.bottom - rect.top {
                for x in 0..rect.right - rect.left {
                    let pixel = &mut *bits.add((y * stride + x) as usize);
                    pixel.rgbReserved = if pixel.rgbBlue | pixel.rgbGreen | pixel.rgbRed == 0 {
                        0
                    } else {
                        255
                    };
                }
            }
        }
        EndBufferedPaint(buffer, painted).is_ok() && painted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_stays_on_the_icon_monitor_and_flips_at_the_top() {
        let work = RECT {
            left: -1600,
            top: 28,
            right: 0,
            bottom: 900,
        };
        let icon = RECT {
            left: -25,
            top: 904,
            right: -1,
            bottom: 928,
        };
        assert_eq!(place(work, icon, 420, 200, 6), POINT { x: -420, y: 698 });
        let icon = RECT {
            left: -1600,
            top: 2,
            right: -1576,
            bottom: 26,
        };
        assert_eq!(place(work, icon, 420, 200, 6), POINT { x: -1600, y: 32 });
        assert_eq!(scale(36, 144), 54);
    }

    #[test]
    fn native_controls_dispatch_and_release_the_flyout_on_dismissal_or_setup_failure() {
        let rows = [
            Row::command("Open Focuser", OPEN),
            Row {
                label: "Cancel override".into(),
                action: Action::Submenu(vec![Row::command(
                    "Cancel override for a-longer-example-hostname.test",
                    super::super::FIRST_GRANT,
                )]),
            },
            Row::separator(),
            Row::command("Quit", QUIT),
        ];
        let anchor = RECT {
            left: 16,
            top: 32,
            right: 36,
            bottom: 52,
        };
        // Use an unshown window for deterministic message and lifetime checks.
        // Production still requires the real DWM composition function.
        let create =
            || Session::create(HWND::default(), anchor, &rows, 0xff4282ce, |_| Ok(())).unwrap();
        use windows::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };
        // Warm up the process's GDI caches; a deleted handle can still report its type.
        drop(create());
        // SAFETY: This queries the current process's resource accounting.
        let gdi_objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let initial_gdi_objects = gdi_objects();
        for event in [WM_CLOSE, WM_ACTIVATE] {
            let mut popup = create();
            let window = popup.window.handle;
            let first = popup.buttons[0].1;
            let submenu = popup.buttons[1].1;
            assert_eq!(popup.buttons.len(), 3);
            let root_width = popup.data.pages[0].width;
            assert!(popup.handle(&MSG {
                hwnd: submenu,
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_RIGHT.0 as usize),
                ..Default::default()
            }));
            assert!(popup.update().is_none());
            assert_eq!(popup.data.page.get(), 1);
            assert!(popup.data.pages[1].width > root_width);
            let (row, item) = popup.buttons[1];
            assert!(popup.handle(&MSG {
                hwnd: item,
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_RETURN.0 as usize),
                lParam: LPARAM(1 << 30),
                ..Default::default()
            }));
            assert!(
                popup.update().is_none(),
                "key repeat cannot activate a new page"
            );
            // SAFETY: All HWNDs belong to this test thread. Only scalar control
            // notifications are sent, and no native command handler is invoked.
            unsafe {
                assert!(!IsWindow(first).as_bool());
                SendMessageW(
                    window,
                    WM_COMMAND,
                    WPARAM(BUTTON_ID + row),
                    LPARAM(window.0 as isize),
                );
                assert!(
                    popup.update().is_none(),
                    "wrong control cannot activate a row"
                );
                SendMessageW(
                    window,
                    WM_COMMAND,
                    WPARAM(BUTTON_ID + row),
                    LPARAM(item.0 as isize),
                );
                assert!(
                    matches!(popup.update(), Some(Outcome::Command(id)) if id == super::super::FIRST_GRANT)
                );
                assert!(popup.handle(&MSG {
                    hwnd: item,
                    message: WM_KEYDOWN,
                    wParam: WPARAM(VK_LEFT.0 as usize),
                    ..Default::default()
                }));
                assert!(popup.update().is_none());
                assert_eq!(popup.data.page.get(), 0);
                let quit = popup.buttons[2];
                SendMessageW(
                    window,
                    WM_COMMAND,
                    WPARAM(BUTTON_ID + quit.0),
                    LPARAM(quit.1.0 as isize),
                );
                SendMessageW(window, event, WPARAM(0), LPARAM(0));
                assert!(matches!(popup.update(), Some(Outcome::Dismissed)));
                assert!(IsWindow(window).as_bool(), "Session owns final destruction");
                drop(popup);
                assert!(!IsWindow(item).as_bool());
                assert!(!IsWindow(window).as_bool());
            }
        }
        for _ in 0..16 {
            drop(create());
        }
        let final_gdi_objects = gdi_objects();
        assert!(
            final_gdi_objects <= initial_gdi_objects + 4,
            "GDI objects accumulated across popup sessions: {initial_gdi_objects} → {final_gdi_objects}"
        );
        let failed = Cell::new(HWND::default());
        assert!(
            Session::create(HWND::default(), anchor, &rows, 0xff4282ce, |window| {
                failed.set(window);
                Err(Error::from_hresult(E_FAIL))
            })
            .is_err()
        );
        assert!(!failed.get().0.is_null());
        // SAFETY: Query only; the failed initialization must have dropped the HWND.
        assert!(!unsafe { IsWindow(failed.get()) }.as_bool());
        let mut popup = Session::create(
            HWND::default(),
            anchor,
            &[
                Row::command("Open Focuser", OPEN),
                Row::separator(),
                Row::command("Quit", QUIT),
            ],
            0xff4282ce,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(popup.buttons.len(), 2);
        assert!(popup.data.pages[0].width < popup.data.metrics.px(200));
        let button = popup.buttons[0].1;
        assert!(popup.handle(&MSG {
            hwnd: button,
            message: WM_KEYDOWN,
            wParam: WPARAM(VK_ESCAPE.0 as usize),
            ..Default::default()
        }));
        assert!(matches!(popup.update(), Some(Outcome::Escape)));
        drop(popup);

        let Some(accent) = acrylic_accent() else {
            println!("DWM tray smoke test: Windows preferences select the native menu");
            return;
        };
        let support = Cell::new(false);
        let _popup = Session::create(HWND::default(), anchor, &rows, accent, |window| {
            support.set(backdrop_type(window).is_ok());
            if support.get() {
                compose(window)?;
                assert_eq!(backdrop_type(window)?, DWMSBT_TRANSIENTWINDOW);
            }
            Ok(())
        })
        .unwrap();
        if support.get() {
            println!("DWM tray smoke test: Desktop Acrylic attribute applied and read back");
        } else {
            println!("DWM tray smoke test: transient system backdrop attribute unavailable");
        }
    }
}
