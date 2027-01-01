//! Rasterize Segoe UI offscreen and composite it into a small, rounded tray icon.
use windows::{
    Win32::{
        Foundation::COLORREF,
        Graphics::Gdi::*,
        UI::{
            HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi},
            WindowsAndMessaging::{
                CreateIconFromResourceEx, FindWindowW, LR_DEFAULTCOLOR, SM_CXSMICON, SM_CYSMICON,
            },
        },
    },
    core::{Error, Result, w},
};

use super::{
    TrayIcon,
    countdown::{Digits, Tone},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct IconSize {
    width: usize,
    height: usize,
}

impl IconSize {
    pub(super) fn for_taskbar() -> Self {
        // SAFETY: These queries use a top-level window handle from User32 and no output pointers.
        let dpi = unsafe {
            let dpi = FindWindowW(w!("Shell_TrayWnd"), None)
                .ok()
                .map_or(0, |taskbar| GetDpiForWindow(taskbar));
            if dpi == 0 { GetDpiForSystem() } else { dpi }
        };
        Self::for_dpi(dpi)
    }

    fn for_dpi(dpi: u32) -> Self {
        // SAFETY: No pointers are involved. The dimensions are bounded before allocation.
        unsafe {
            Self {
                width: GetSystemMetricsForDpi(SM_CXSMICON, dpi).clamp(16, 64) as usize,
                height: GetSystemMetricsForDpi(SM_CYSMICON, dpi).clamp(16, 64) as usize,
            }
        }
    }
}

impl TrayIcon {
    pub(super) fn countdown(digits: &Digits, size: IconSize) -> Result<Self> {
        let resource = icon_resource(digits, size)?;
        // SAFETY: The u32 allocation is DWORD-aligned and contains a complete
        // icon resource. Win32 copies it and returns an owned handle.
        unsafe {
            let bytes = std::slice::from_raw_parts(
                resource.as_ptr().cast::<u8>(),
                resource.len() * size_of::<u32>(),
            );
            CreateIconFromResourceEx(
                bytes,
                true,
                0x0003_0000,
                size.width as i32,
                size.height as i32,
                LR_DEFAULTCOLOR,
            )
            .map(Self)
        }
    }
}

fn icon_resource(digits: &Digits, size: IconSize) -> Result<Vec<u32>> {
    let mask = TextMask::new(&digits.text)?;
    let pixels = mask.pixels();
    let mut left = MASK_WIDTH;
    let mut right = 0;
    let mut top = MASK_HEIGHT;
    let mut bottom = 0;
    for (y, row) in pixels.chunks_exact(MASK_WIDTH).enumerate() {
        for (x, &pixel) in row.iter().enumerate() {
            if pixel & 0xff != 0 {
                left = left.min(x);
                right = right.max(x + 1);
                top = top.min(y);
                bottom = bottom.max(y + 1);
            }
        }
    }
    if right == 0 {
        return Err(Error::from_hresult(windows::Win32::Foundation::E_FAIL));
    }

    let (width, height) = (size.width as f32, size.height as f32);
    let short_side = width.min(height);
    let ink_width = (right - left) as f32;
    let ink_height = (bottom - top) as f32;
    let text_height = height * 0.62;
    let text_width = (ink_width * text_height / ink_height).min(width * 0.82);
    let text_left = (width - text_width) * 0.5;
    let text_top = (height - text_height) * 0.5;
    let radius = short_side * 0.31;
    let pad = short_side * 0.035;
    let background: [u32; 3] = match digits.tone {
        Tone::Purple => [139, 92, 246],
        Tone::Orange => [251, 146, 60],
        Tone::Red => [248, 113, 113],
        Tone::Focus(accent) => accent.map(u32::from),
        Tone::ShortBreak => [65, 218, 145],
        Tone::LongBreak => [255, 195, 77],
    };
    let ink = if matches!(digits.tone, Tone::Focus(_)) {
        let [red, green, blue] = background.map(|channel| {
            let value = f64::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        });
        if 0.2126 * red + 0.7152 * green + 0.0722 * blue < 0.179 {
            [255; 3]
        } else {
            [18, 18, 26]
        }
    } else {
        [18, 18, 26]
    };

    // BITMAPINFOHEADER, bottom-up premultiplied BGRA, and a 1-bit AND mask.
    let stride = size.width.div_ceil(32);
    let mut resource = vec![0; 10 + (size.width + stride) * size.height];
    resource[..4].copy_from_slice(&[40, size.width as u32, (size.height * 2) as u32, 0x0020_0001]);
    let (color, and_mask) = resource[10..].split_at_mut(size.width * size.height);
    const SAMPLES: u32 = 4;
    const AREA: u32 = SAMPLES * SAMPLES;
    for y in 0..size.height {
        let row = size.height - y - 1;
        for x in 0..size.width {
            let mut alpha = 0;
            let mut channels = [0; 3];
            for dy in 0..SAMPLES {
                for dx in 0..SAMPLES {
                    let sx = x as f32 + (dx as f32 + 0.5) / SAMPLES as f32;
                    let sy = y as f32 + (dy as f32 + 0.5) / SAMPLES as f32;
                    let edge_x = sx.min(width - sx) - pad;
                    let edge_y = sy.min(height - sy) - pad;
                    let cx = (radius - edge_x).max(0.0);
                    let cy = (radius - edge_y).max(0.0);
                    if cx * cx + cy * cy > radius * radius {
                        continue;
                    }
                    let tx = (sx - text_left) / text_width;
                    let ty = (sy - text_top) / text_height;
                    let coverage = if (0.0..1.0).contains(&tx) && (0.0..1.0).contains(&ty) {
                        let ix = left + (tx * ink_width) as usize;
                        let iy = top + (ty * ink_height) as usize;
                        pixels[iy * MASK_WIDTH + ix] & 0xff
                    } else {
                        0
                    };
                    alpha += 255;
                    for (channel, (bg, fg)) in
                        channels.iter_mut().zip(background.into_iter().zip(ink))
                    {
                        *channel += (bg * (255 - coverage) + fg * coverage + 127) / 255;
                    }
                }
            }
            let [r, g, b] = channels.map(|value| (value + AREA / 2) / AREA);
            color[row * size.width + x] = ((alpha + AREA / 2) / AREA) << 24 | r << 16 | g << 8 | b;
            if alpha == 0 {
                and_mask[row * stride + x / 32] |= (0x80 >> (x % 8)) << ((x % 32) / 8 * 8);
            }
        }
    }
    Ok(resource)
}

const MASK_WIDTH: usize = 192;
const MASK_HEIGHT: usize = 80;

struct TextMask {
    dc: HDC,
    bitmap: HBITMAP,
    font: HFONT,
    bits: *mut u32,
}

impl TextMask {
    fn new(text: &str) -> Result<Self> {
        // SAFETY: The memory DC, font and top-down DIB are private to this call
        // and owned by TextMask. GdiFlush completes drawing before the DIB is read.
        unsafe {
            let mut mask = Self {
                dc: CreateCompatibleDC(None),
                bitmap: HBITMAP::default(),
                font: HFONT::default(),
                bits: std::ptr::null_mut(),
            };
            if mask.dc.is_invalid() {
                return Err(Error::from_win32());
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: MASK_WIDTH as i32,
                    biHeight: -(MASK_HEIGHT as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            mask.bitmap = CreateDIBSection(mask.dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            mask.bits = bits.cast();
            mask.bits.write_bytes(0, MASK_WIDTH * MASK_HEIGHT);
            mask.font = CreateFontW(
                -48,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                u32::from(DEFAULT_CHARSET.0),
                0,
                0,
                u32::from(ANTIALIASED_QUALITY.0),
                0,
                w!("Segoe UI"),
            );
            if mask.font.is_invalid()
                || SelectObject(mask.dc, mask.bitmap).is_invalid()
                || SelectObject(mask.dc, mask.font).is_invalid()
            {
                return Err(Error::from_win32());
            }
            SetBkMode(mask.dc, TRANSPARENT);
            SetTextColor(mask.dc, COLORREF(0x00ff_ffff));
            let text: Vec<_> = text.encode_utf16().collect();
            TextOutW(mask.dc, 4, 4, &text).ok()?;
            GdiFlush().ok()?;
            Ok(mask)
        }
    }

    fn pixels(&self) -> &[u32] {
        // SAFETY: The initialized DIB has this size and remains owned by self.
        unsafe { std::slice::from_raw_parts(self.bits, MASK_WIDTH * MASK_HEIGHT) }
    }
}

impl Drop for TextMask {
    fn drop(&mut self) {
        // SAFETY: These are private GDI handles. Deleting the DC first releases
        // its selections before the owned bitmap and font are deleted.
        unsafe {
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap);
            }
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_icon_has_rounded_alpha_and_antialiased_digits_at_tray_sizes() {
        let digits = Digits {
            text: "70".into(),
            tone: Tone::Purple,
        };
        let small = IconSize::for_dpi(96);
        let scaled = IconSize::for_dpi(192);
        assert!(scaled.width > small.width && scaled.height > small.height);
        for size in [small, scaled] {
            let resource = icon_resource(&digits, size).unwrap();
            let pixels = &resource[10..][..size.width * size.height];
            assert_eq!(pixels[0], 0);
            assert!(pixels.iter().any(|p| matches!(p >> 24, 1..=254)));
            assert!(pixels.contains(&0xff8b5cf6));
            assert!(
                pixels
                    .iter()
                    .any(|p| (p >> 24) == 255 && (0x12121b..0x8b5cf6).contains(&(p & 0xffffff)))
            );
        }
    }
}
