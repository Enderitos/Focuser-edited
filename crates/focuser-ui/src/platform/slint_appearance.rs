//! Windows appearance preferences for the temporary Slint windows.
use super::Theme;
use slint::Color;
use std::sync::Arc;
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::{
    Foundation::{BOOL, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Dwm::DwmGetColorizationColor,
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SPI_SETCLIENTAREAANIMATION,
            SPI_SETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
            WM_DWMCOLORIZATIONCOLORCHANGED, WM_NCDESTROY, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE,
            WM_THEMECHANGED,
        },
    },
};

const FALLBACK_ACCENT: u32 = 0xff60a5fa;
const APPEARANCE_SUBCLASS: usize = 2;

#[derive(Clone, Copy)]
struct Preferences {
    accent: u32,
    reduced_motion: bool,
}

impl Preferences {
    fn new(argb: Option<u32>, animations_allowed: bool) -> Self {
        Self {
            // Colorization alpha is a compositor setting. Controls need opaque fills.
            accent: argb.map_or(FALLBACK_ACCENT, |value| value | 0xff00_0000),
            reduced_motion: !animations_allowed,
        }
    }

    fn read() -> Self {
        let accent = read_accent();
        let mut animations = BOOL::default();
        // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL.
        let allowed = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&raw mut animations).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
            )
        }
        .is_ok()
            && animations.as_bool();
        let mut contrast = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: SPI_GETHIGHCONTRAST fills the initialized HIGHCONTRASTW.
        let can_animate = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&raw mut contrast).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
            )
        }
        .is_ok()
            && !contrast.dwFlags.contains(HCF_HIGHCONTRASTON);
        Self::new(accent, allowed && can_animate)
    }

    fn apply(self, theme: &Theme<'_>) {
        let accent = Color::from_argb_encoded(self.accent);
        theme.set_accent(accent);
        theme.set_accent_foreground(foreground(accent));
        theme.set_reduced_motion(self.reduced_motion);
    }
}

fn read_accent() -> Option<u32> {
    let settings_accent = UISettings::new()
        .and_then(|settings| settings.GetColorValue(UIColorType::Accent))
        .ok()
        .map(|color| u32::from_be_bytes([color.A, color.R, color.G, color.B]));
    settings_accent.or_else(|| {
        let mut argb = 0;
        let mut opaque = BOOL::default();
        // SAFETY: DWM writes synchronously to these two valid outputs.
        unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }
            .ok()
            .map(|()| argb)
    })
}

pub(in crate::platform) fn accent_rgb() -> [u8; 3] {
    let [_, red, green, blue] = read_accent().unwrap_or(FALLBACK_ACCENT).to_be_bytes();
    [red, green, blue]
}

fn luminance(color: Color) -> f64 {
    let linear = |channel| {
        let v = f64::from(channel) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.red()) + 0.7152 * linear(color.green()) + 0.0722 * linear(color.blue())
}

fn foreground(accent: Color) -> Color {
    // The crossover for black and white contrast on an opaque WCAG surface.
    let channel = if luminance(accent) > 0.179 { 0 } else { 255 };
    Color::from_rgb_u8(channel, channel, channel)
}

pub(super) fn refresh(theme: &Theme<'_>) {
    Preferences::read().apply(theme);
}

fn appearance_changed(message: u32, setting: WPARAM) -> bool {
    matches!(
        message,
        WM_DWMCOLORIZATIONCOLORCHANGED | WM_SYSCOLORCHANGE | WM_THEMECHANGED
    ) || (message == WM_SETTINGCHANGE
        && (setting.0 == SPI_SETCLIENTAREAANIMATION.0 as usize
            || setting.0 == SPI_SETHIGHCONTRAST.0 as usize
            || setting.0 == 0))
}

struct Listener {
    refresh: Arc<dyn Fn() + Send + Sync>,
    color_subscription: Option<(UISettings, EventRegistrationToken)>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some((settings, token)) = self.color_subscription.take() {
            let _ = settings.RemoveColorValuesChanged(token);
        }
    }
}

pub(in crate::platform) fn listen(hwnd: HWND, schedule_refresh: impl Fn() + Send + Sync + 'static) {
    let refresh: Arc<dyn Fn() + Send + Sync> = Arc::new(schedule_refresh);
    let color_subscription = UISettings::new().ok().and_then(|settings| {
        let notify = refresh.clone();
        let handler = TypedEventHandler::new(move |_, _| {
            notify();
            Ok(())
        });
        let token = settings.ColorValuesChanged(&handler).ok()?;
        Some((settings, token))
    });
    let data = Box::into_raw(Box::new(Listener {
        refresh,
        color_subscription,
    }));
    // SAFETY: The caller owns this live HWND on the Slint event thread.
    // The subclass owns the callback until WM_NCDESTROY if registration succeeds.
    if !unsafe { SetWindowSubclass(hwnd, Some(window_proc), APPEARANCE_SUBCLASS, data as usize) }
        .as_bool()
    {
        // SAFETY: Registration failed, so the subclass never took ownership.
        drop(unsafe { Box::from_raw(data) });
        tracing::warn!("Could not watch Windows appearance changes");
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let listener = data as *mut Listener;
    if appearance_changed(message, wparam) {
        // SAFETY: The callback remains owned by this subclass until destruction.
        // It only queues an update via a weak Slint handle.
        unsafe { ((*listener).refresh)() };
    }
    if message == WM_NCDESTROY {
        // SAFETY: This subclass owns the callback, removed and freed once here.
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(window_proc), id);
            drop(Box::from_raw(listener));
        }
    }
    // SAFETY: Forward the original message to the window's subclass chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshed_preferences_update_the_live_theme() {
        use super::super::VisualTestWindow;
        use slint::{
            ComponentHandle, PlatformError,
            platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow},
        };
        use std::rc::Rc;

        struct Offscreen;
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let view = VisualTestWindow::new().unwrap();
        let theme = view.global::<Theme>();
        let warning = theme.get_warning();
        let success = theme.get_success();
        let error = theme.get_error();
        Preferences::new(None, true).apply(&theme);
        assert_eq!(
            theme.get_accent(),
            Color::from_argb_encoded(FALLBACK_ACCENT)
        );
        let before = theme.get_accent_surface();
        Preferences::new(Some(0x503ad15c), false).apply(&theme);
        assert_eq!(theme.get_accent(), Color::from_argb_encoded(0xff3ad15c));
        assert_ne!(theme.get_accent_surface(), before);
        assert!(theme.get_reduced_motion());
        assert_eq!(
            (theme.get_warning(), theme.get_success(), theme.get_error()),
            (warning, success, error)
        );
    }

    #[test]
    fn windows_events_and_fallback_preserve_accessible_colors() {
        let fallback = Preferences::new(None, false);
        assert_eq!(fallback.accent, FALLBACK_ACCENT);
        assert!(fallback.reduced_motion);
        let changed = Preferences::new(Some(0x50256940), true);
        assert_eq!(changed.accent, 0xff25_6940);
        assert!(!changed.reduced_motion);
        assert!(appearance_changed(
            WM_DWMCOLORIZATIONCOLORCHANGED,
            WPARAM(0)
        ));
        assert!(appearance_changed(WM_SETTINGCHANGE, WPARAM(0x1043)));
        assert!(!appearance_changed(WM_SETTINGCHANGE, WPARAM(0x002f)));

        for argb in [
            0xff000000,
            0xffffffff,
            0xff757575,
            fallback.accent,
            changed.accent,
        ] {
            let accent = Color::from_argb_encoded(argb);
            let a = luminance(accent);
            let b = luminance(foreground(accent));
            assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
        }
    }
}
