//! Icons drawn for PodBridge, and the Windows theme they have to fit in.

use crate::protocol::mdns::AirPlayDevice;
use crate::ui::gfx::{Bitmap, Canvas, Color, Rect};
use crate::win::registry_dword;
use std::collections::BTreeMap;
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

/// A HomePod as premultiplied RGBA, written by tools/make-icons.py.
pub type Picture = &'static [u8];
const PICTURE_SIZE: usize = 96;

macro_rules! pictures {
    ($($color:literal: $file:literal),*) => { &[$(($color, include_bytes!(concat!("homepods/", $file, ".rgba")))),*] };
}

/// White and then midnight first, in every model.
static HOMEPOD: &[(&str, Picture)] = pictures!("white": "homepod-white", "midnight": "homepod-midnight");
static MINI: &[(&str, Picture)] = pictures!(
    "white": "homepod-mini-white", "midnight": "homepod-mini-midnight", "blue": "homepod-mini-blue",
    "orange": "homepod-mini-orange", "yellow": "homepod-mini-yellow"
);
static MINI_2: &[(&str, Picture)] = pictures!(
    "white": "homepod-mini-white", "midnight": "homepod-mini-midnight", "blue": "homepod-mini-2-blue",
    "green": "homepod-mini-2-green", "pink": "homepod-mini-2-pink", "red": "homepod-mini-2-red"
);

/// The colors a HomePod model was sold in.
pub fn colors(model: &str) -> &'static [(&'static str, Picture)] {
    let number = model.trim_start_matches(|c: char| !c.is_ascii_digit()).split(',').next();
    match number {
        Some("1" | "6") => HOMEPOD,
        Some("11") => MINI_2,
        _ => MINI,
    }
}

/// The picture of a HomePod, or of the first one of a pair, in the picked color or the one it announces.
pub fn picture(device: &AirPlayDevice, picked: &BTreeMap<String, String>) -> Picture {
    let device = device.members.first().map_or(device, |m| &m.device);
    let colors = colors(&device.model);
    let picked = picked.get(&device.id).and_then(|color| colors.iter().find(|(name, _)| name == color));
    // shortcut: only the numbers of midnight (or space gray) and white are known, add the others once they are seen.
    picked.unwrap_or(&colors[usize::from(device.color.as_deref() == Some("1"))]).1
}

/// One pixel of the picture scaled down to `size`: the average of the area it covers, as 0xAARRGGBB.
fn pixel(picture: Picture, size: usize, x: usize, y: usize) -> u32 {
    let step = PICTURE_SIZE as f32 / size as f32;
    // How much of each source row or column lies in the target one.
    let covered = |target: usize| {
        let (from, to) = (target as f32 * step, (target + 1) as f32 * step);
        (from as usize..(to.ceil() as usize).min(PICTURE_SIZE))
            .map(move |i| (i, to.min((i + 1) as f32) - from.max(i as f32)))
    };
    let mut sum = [0f32; 4];
    for (row, height) in covered(y) {
        for (column, width) in covered(x) {
            let at = (row * PICTURE_SIZE + column) * 4;
            for (total, &value) in sum.iter_mut().zip(&picture[at..at + 4]) {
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
pub fn draw_home_pod(canvas: &Canvas, picture: Picture, bounds: Rect) {
    let size = bounds.w.min(bounds.h).round().max(1.0) as usize;
    for (y, x) in (0..size).flat_map(|y| (0..size).map(move |x| (y, x))) {
        let argb = pixel(picture, size, x, y);
        if argb >> 24 != 0 {
            // GDI+ puts the center of a pixel at whole coordinates.
            let (left, top) = (bounds.x.round() + x as f32 - 0.5, bounds.y.round() + y as f32 - 0.5);
            canvas.fill_rect_argb(argb, Rect::new(left, top, 1.0, 1.0));
        }
    }
}

/// Tray icon: the HomePod in use with a colored status dot in the bottom right; without one, a HomePod that stands out
/// from the taskbar. The caller owns the icon.
pub fn tray_icon(picture: Option<Picture>, badge: Option<Color>) -> HICON {
    tray_bitmap(unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) }, picture, badge).to_icon()
}

fn tray_bitmap(size: i32, picture: Option<Picture>, badge: Option<Color>) -> Bitmap {
    let light = taskbar_uses_light_theme();
    let bitmap = Bitmap::new(size, size);
    let s = size as f32;
    {
        let canvas = bitmap.canvas();
        draw_home_pod(&canvas, picture.unwrap_or(HOMEPOD[usize::from(light)].1), Rect::new(0.0, 0.0, s, s));
        if let Some(color) = badge {
            let dot = Rect::new(s * 0.64, s * 0.64, s * 0.36, s * 0.36);
            canvas.fill_ellipse(Color(if light { 0xF3F3F3 } else { 0x202020 }), dot.inflate(s * 0.06, s * 0.06));
            canvas.fill_ellipse(color, dot);
        }
    }
    bitmap
}

/// Testing: draws the tray icon into an image.
pub fn render_tray_to(path: &str, size: i32, picture: Option<Picture>) -> bool {
    tray_bitmap(size, picture, picture.map(|_| Color(0x4CC2FF))).save_png(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_pod_at_every_size() {
        for (size, model) in [16, 22, 33, 44, 96].into_iter().flat_map(|s| [(s, HOMEPOD), (s, MINI)]) {
            assert_eq!(pixel(model[0].1, size, 0, 0) >> 24, 0, "the corner is see-through");
            let middle = pixel(model[0].1, size, size / 2, size / 2).to_be_bytes();
            assert!(middle[0] == 255 && middle[1..].iter().all(|c| *c > 200), "white and solid: {middle:?}");
        }
    }

    #[test]
    fn picture_follows_the_home_pod() {
        let pod = |model: &str, color: Option<&str>| AirPlayDevice {
            id: "A".into(),
            model: model.into(),
            color: color.map(Into::into),
            ..Default::default()
        };
        let none = BTreeMap::new();
        for (model, table) in [
            ("AudioAccessory1,2", HOMEPOD),
            ("AudioAccessory5,1", MINI),
            ("AudioAccessorySingle5,1", MINI),
            ("AudioAccessory6,1", HOMEPOD),
            ("AudioAccessory11,1", MINI_2),
            ("AudioAccessory99,1", MINI),
        ] {
            assert_eq!(colors(model).as_ptr(), table.as_ptr(), "{model}");
            assert_eq!(picture(&pod(model, Some("1")), &none), table[1].1);
            for white in [Some("2"), Some("12"), None] {
                assert_eq!(picture(&pod(model, white), &none), table[0].1);
            }
        }
        let picked = |color: &str| BTreeMap::from([("A".to_owned(), color.to_owned())]);
        assert_eq!(picture(&pod("AudioAccessory11,1", Some("1")), &picked("red")), MINI_2[5].1);
        assert_eq!(picture(&pod("AudioAccessory6,1", Some("1")), &picked("red")), HOMEPOD[1].1, "not sold in red");
    }
}
