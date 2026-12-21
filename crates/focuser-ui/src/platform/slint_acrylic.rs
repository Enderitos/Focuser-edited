use super::{Theme, WebsitesWindow, win32_hwnd};
use slint::{ComponentHandle, winit_030::WinitWindowAccessor};
use std::cell::OnceCell;
use windows::{
    UI::ViewManagement::{AccessibilitySettings, UISettings},
    Win32::{
        Foundation::HWND,
        Graphics::Dwm::{
            DWM_SYSTEMBACKDROP_TYPE, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
            DWMWA_SYSTEMBACKDROP_TYPE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        },
        System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        UI::Controls::MARGINS,
    },
};

pub(super) fn refresh(view: &WebsitesWindow, request: &OnceCell<bool>) {
    let enabled = view
        .window()
        .with_winit_window(|window| {
            win32_hwnd(window).is_some_and(|hwnd| {
                select_acrylic(request, effects_allowed, || request_acrylic(hwnd))
            })
        })
        .unwrap_or(false);
    view.global::<Theme>().set_desktop_acrylic(enabled);
}

fn select_acrylic(
    request: &OnceCell<bool>,
    effects_allowed: impl FnOnce() -> bool,
    apply: impl FnOnce() -> bool,
) -> bool {
    request.get() != Some(&false) && effects_allowed() && *request.get_or_init(apply)
}

fn effects_allowed() -> bool {
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: GetSystemPowerStatus writes one SYSTEM_POWER_STATUS to this buffer.
    let power_allows_effects =
        unsafe { GetSystemPowerStatus(&mut power) }.is_ok() && power.SystemStatusFlag == 0;
    power_allows_effects
        && AccessibilitySettings::new().and_then(|settings| settings.HighContrast()) == Ok(false)
        && UISettings::new().and_then(|settings| settings.AdvancedEffectsEnabled()) == Ok(true)
}

fn request_acrylic(hwnd: HWND) -> bool {
    // The documented attribute is supported from Windows 11 build 22621.
    if let Err(error) = set_backdrop(hwnd, DWMSBT_TRANSIENTWINDOW) {
        tracing::debug!(%error, "Desktop Acrylic backdrop unavailable");
        return false;
    }

    let full_client = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: Winit owns the live HWND, and DWM reads the margins during the call.
    if let Err(error) = unsafe { DwmExtendFrameIntoClientArea(hwnd, &full_client) } {
        let _ = set_backdrop(hwnd, DWMSBT_NONE);
        tracing::debug!(%error, "Desktop Acrylic client frame unavailable");
        return false;
    }
    true
}

fn set_backdrop(hwnd: HWND, kind: DWM_SYSTEMBACKDROP_TYPE) -> windows::core::Result<()> {
    // SAFETY: Winit owns the HWND, and kind has the type and size required by this attribute.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&kind as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acrylic_follows_effects_preferences_without_reapplying_the_backdrop() {
        let request = OnceCell::new();
        assert!(!select_acrylic(
            &request,
            || false,
            || panic!("effects disabled")
        ));
        assert!(select_acrylic(&request, || true, || true));
        assert!(!select_acrylic(
            &request,
            || false,
            || panic!("effects disabled")
        ));
        assert!(select_acrylic(
            &request,
            || true,
            || panic!("already applied")
        ));
    }

    #[test]
    fn rejected_backdrop_keeps_the_solid_palette() {
        let request = OnceCell::new();
        assert!(!select_acrylic(&request, || true, || false));
        assert!(!select_acrylic(
            &request,
            || true,
            || panic!("already rejected")
        ));
    }
}
