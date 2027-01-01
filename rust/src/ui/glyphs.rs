//! Icons drawn for PodBridge, and the Windows theme they have to fit in.

use crate::ui::gfx::{Bitmap, Canvas, Color, Rect};
use crate::win::registry_dword;
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{HICON, SM_CXSMICON};

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// 0: follow Windows, 1: light, 2: dark. For rendering previews.
static OVERRIDE: AtomicU8 = AtomicU8::new(0);

pub fn override_theme(light: bool) {
    OVERRIDE.store(if light { 1 } else { 2 }, Ordering::Relaxed);
}

fn light_theme(value: &str, default: bool) -> bool {
    match OVERRIDE.load(Ordering::Relaxed) {
        0 => registry_dword(PERSONALIZE, value).map_or(default, |v| v != 0),
        forced => forced == 1,
    }
}

pub fn apps_use_light_theme() -> bool {
    light_theme("AppsUseLightTheme", true)
}

pub fn taskbar_uses_light_theme() -> bool {
    light_theme("SystemUsesLightTheme", false)
}

/// The HomePod mini as premultiplied RGBA, written by tools/make-icons.py.
static HOME_POD: &[u8] = include_bytes!("homepod.rgba");
const HOME_POD_SIZE: usize = 96;

/// One pixel of the picture scaled down to `size`: the average of the area it covers, as 0xAARRGGBB.
fn home_pod_pixel(size: usize, x: usize, y: usize) -> u32 {
    let step = HOME_POD_SIZE as f32 / size as f32;
    // How much of each source row or column lies in the target one.
    let covered = |target: usize| {
        let (from, to) = (target as f32 * step, (target + 1) as f32 * step);
        (from as usize..(to.ceil() as usize).min(HOME_POD_SIZE))
            .map(move |i| (i, to.min((i + 1) as f32) - from.max(i as f32)))
    };
    let mut sum = [0f32; 4];
    for (row, height) in covered(y) {
        for (column, width) in covered(x) {
            let at = (row * HOME_POD_SIZE + column) * 4;
            for (total, &value) in sum.iter_mut().zip(&HOME_POD[at..at + 4]) {
                *total += value as f32 * width * height;
            }
        }
    }
    let alpha = sum[3].max(f32::EPSILON);
    let [r, g, b] = [sum[0], sum[1], sum[2]].map(|v| (v / alpha * 255.0).round() as u32);
    let a = (sum[3] / (step * step)).round() as u32;
    a << 24 | r << 16 | g << 8 | b
}

/// Draws the picture pixel by pixel, which keeps it sharp at every scale; it is only some 20 to 50 pixels wide.
pub fn draw_home_pod(canvas: &Canvas, bounds: Rect) {
    let size = bounds.w.min(bounds.h).round().max(1.0) as usize;
    for (y, x) in (0..size).flat_map(|y| (0..size).map(move |x| (y, x))) {
        let argb = home_pod_pixel(size, x, y);
        if argb >> 24 != 0 {
            // GDI+ puts the center of a pixel at whole coordinates.
            let (left, top) = (bounds.x.round() + x as f32 - 0.5, bounds.y.round() + y as f32 - 0.5);
            canvas.fill_rect_argb(argb, Rect::new(left, top, 1.0, 1.0));
        }
    }
}

/// Tray icon: the HomePod with a colored status dot in the bottom right. The caller owns the icon.
pub fn tray_icon(badge: Option<Color>) -> HICON {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
    let light = taskbar_uses_light_theme();
    let bitmap = Bitmap::new(size, size);
    let s = size as f32;
    {
        let canvas = bitmap.canvas();
        draw_home_pod(&canvas, Rect::new(0.0, 0.0, s, s));
        if let Some(color) = badge {
            let dot = Rect::new(s * 0.64, s * 0.64, s * 0.36, s * 0.36);
            canvas.fill_ellipse(Color(if light { 0xF3F3F3 } else { 0x202020 }), dot.inflate(s * 0.06, s * 0.06));
            canvas.fill_ellipse(color, dot);
        }
    }
    bitmap.to_icon()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_pod_at_every_size() {
        for size in [16, 22, 33, 44, 96] {
            assert_eq!(home_pod_pixel(size, 0, 0) >> 24, 0, "the corner is see-through");
            let middle = home_pod_pixel(size, size / 2, size / 2).to_be_bytes();
            assert!(middle[0] == 255 && middle[1..].iter().all(|c| *c > 200), "white and solid: {middle:?}");
        }
    }
}
