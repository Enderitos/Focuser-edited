//! Set an opaque client background before the Windows software surface maps.
use super::{Backend, win32_hwnd};
use slint::{Color, ComponentHandle, winit_030::WinitWindowAccessor};
use windows::Win32::{
    Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
        Gdi::{CreateSolidBrush, DeleteObject, FillRect, HDC},
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{GetClientRect, WM_ERASEBKGND, WM_NCDESTROY},
    },
};

const STARTUP_BACKGROUND: usize = 3;

pub(super) fn native(state: &Backend) -> bool {
    matches!(state, Backend::Child(_))
}

pub(super) fn show<C: ComponentHandle + 'static>(
    view: &C,
    canvas: Color,
    native: bool,
    show: impl FnOnce(C) -> anyhow::Result<()> + 'static,
    failed: impl FnOnce(anyhow::Error) + 'static,
) -> anyhow::Result<()> {
    let view = view.clone_strong();
    if !native {
        return show(view);
    }
    slint::spawn_local(async move {
        let result = async {
            // Slint creates the Winit HWND hidden. Wait for that creation
            // before calling show(), which maps it and requests the first frame.
            let window = view.window().winit_window().await?;
            if let Some(hwnd) = win32_hwnd(&window) {
                prepare(hwnd, canvas);
            }
            drop(window);
            show(view)
        }
        .await;
        if let Err(error) = result {
            failed(error);
        }
    })?;
    Ok(())
}

fn prepare(hwnd: HWND, canvas: Color) {
    let color = COLORREF(u32::from_le_bytes([
        canvas.red(),
        canvas.green(),
        canvas.blue(),
        0,
    ]));
    // SAFETY: The freshly created HWND belongs to this event thread. The
    // subclass data is a COLORREF value, so destruction needs no allocation.
    if unsafe { SetWindowSubclass(hwnd, Some(erase), STARTUP_BACKGROUND, color.0 as usize) }
        .as_bool()
    {
        // Keep composing the window while it is out of sight. If DWM refuses,
        // the themed erase handler still covers the native client background.
        set_cloak(hwnd, true);
    }
}

pub(super) fn reveal(window: &slint::Window) {
    if let Some(hwnd) = window.with_winit_window(win32_hwnd).flatten() {
        // SAFETY: The HWND still belongs to this UI thread. Remove our
        // startup erase handler before allowing normal Acrylic paints.
        if unsafe { RemoveWindowSubclass(hwnd, Some(erase), STARTUP_BACKGROUND) }.as_bool() {
            set_cloak(hwnd, false);
        }
    }
}

fn set_cloak(hwnd: HWND, hidden: bool) {
    let value = BOOL::from(hidden);
    // SAFETY: The HWND is live and DWM reads a BOOL from the supplied buffer.
    if let Err(error) = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        )
    } {
        tracing::debug!(%error, hidden, "Could not change startup window cloak");
    }
}

unsafe extern "system" fn erase(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    color: usize,
) -> LRESULT {
    // SAFETY: Windows supplies the live HWND and the paint DC for WM_ERASEBKGND.
    // The temporary brush is destroyed before returning and never selected into the DC.
    unsafe {
        if message == WM_ERASEBKGND && wparam.0 != 0 {
            let mut rect = RECT::default();
            if GetClientRect(hwnd, &mut rect).is_ok() {
                let brush = CreateSolidBrush(COLORREF(color as u32));
                if !brush.is_invalid() {
                    let painted = FillRect(HDC(wparam.0 as *mut _), &rect, brush) != 0;
                    let _ = DeleteObject(brush);
                    if painted {
                        return LRESULT(1);
                    }
                }
            }
        }
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(erase), id);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}
