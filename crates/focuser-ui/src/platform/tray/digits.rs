//! A small pixel font keeps the countdown readable at the 16 px tray size.
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, GetSystemMetrics, LR_DEFAULTCOLOR, SM_CXSMICON, SM_CYSMICON,
};

use super::{
    TrayIcon,
    countdown::{Digits, Tone},
};

const GLYPHS: [[u8; 5]; 13] = [
    [0b111, 0b101, 0b101, 0b101, 0b111], // 0
    [0b010, 0b110, 0b010, 0b010, 0b111], // 1
    [0b111, 0b001, 0b111, 0b100, 0b111], // 2
    [0b111, 0b001, 0b111, 0b001, 0b111], // 3
    [0b101, 0b101, 0b111, 0b001, 0b001], // 4
    [0b111, 0b100, 0b111, 0b001, 0b111], // 5
    [0b111, 0b100, 0b111, 0b101, 0b111], // 6
    [0b111, 0b001, 0b010, 0b010, 0b010], // 7
    [0b111, 0b101, 0b111, 0b101, 0b111], // 8
    [0b111, 0b101, 0b111, 0b001, 0b111], // 9
    [0b001, 0b001, 0b111, 0b101, 0b111], // d
    [0b100, 0b100, 0b111, 0b101, 0b101], // h
    [0b000, 0b010, 0b111, 0b010, 0b000], // +
];

impl TrayIcon {
    pub(super) fn countdown(digits: &Digits) -> windows::core::Result<Self> {
        // SAFETY: These metrics queries have no pointer arguments.
        let (width, height) = unsafe {
            (
                GetSystemMetrics(SM_CXSMICON).clamp(16, 64) as usize,
                GetSystemMetrics(SM_CYSMICON).clamp(16, 64) as usize,
            )
        };
        let background = match digits.tone {
            Tone::Purple => 0xff8b5cf6,
            Tone::Orange => 0xfffb923c,
            Tone::Red => 0xfff87171,
        };
        let mut resource = vec![0u32; 10 + width * height + width.div_ceil(32) * height];
        // BITMAPINFOHEADER followed by a bottom-up BGRA image and an opaque
        // 1-bit AND mask with DWORD-aligned rows.
        resource[..4].copy_from_slice(&[40, width as u32, (height * 2) as u32, 0x0020_0001]);
        let pixels = &mut resource[10..][..width * height];
        pixels.fill(background);

        let text_width = digits.text.len() * 4 - 1;
        let scale_x = (width - 1) / text_width;
        let scale_y = (height / 7).min(scale_x * 2);
        let left = (width - text_width * scale_x) / 2;
        let top = (height - 5 * scale_y) / 2;
        for (index, byte) in digits.text.bytes().enumerate() {
            let glyph = GLYPHS[match byte {
                b'0'..=b'9' => usize::from(byte - b'0'),
                b'd' => 10,
                b'h' => 11,
                b'+' => 12,
                _ => unreachable!("the countdown emits only digits, d, h and +"),
            }];
            for (row, bits) in glyph.into_iter().enumerate() {
                for col in 0..3 {
                    if bits & (0b100 >> col) != 0 {
                        let x = left + (index * 4 + col) * scale_x;
                        for y in top + row * scale_y..top + (row + 1) * scale_y {
                            let start = (height - 1 - y) * width + x;
                            pixels[start..start + scale_x].fill(0xff12121a);
                        }
                    }
                }
            }
        }

        // SAFETY: The initialized u32 allocation is DWORD-aligned and contains
        // a complete icon resource. The API copies it and, without LR_SHARED,
        // returns an owned handle that TrayIcon destroys.
        unsafe {
            let bytes = std::slice::from_raw_parts(
                resource.as_ptr().cast::<u8>(),
                resource.len() * size_of::<u32>(),
            );
            CreateIconFromResourceEx(
                bytes,
                true,
                0x0003_0000,
                width as i32,
                height as i32,
                LR_DEFAULTCOLOR,
            )
            .map(Self)
        }
    }
}
