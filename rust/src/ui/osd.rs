//! Volume pop-up in the style of the Windows 11 one, shown when the volume or mute keys change the HomePod. Windows
//! cannot be asked to show its own pop-up without also changing (and unmuting) the computer's volume, so PodBridge draws
//! this one. It never takes focus and lets the mouse pass through.

use crate::ui::gfx::{self, Bitmap, Canvas, Color, Font, Rect};
use crate::ui::glyphs::{self, Picture};
use crate::ui::shell;
use std::cell::Cell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const WIDTH: f32 = 204.0;
const HEIGHT: f32 = 48.0;
const BOTTOM_GAP: f32 = 40.0;
const VISIBLE_MS: u32 = 1800;
const FADE_MS: u32 = 25;
const FADE_STEP: u8 = 32;
const HIDE_TIMER: usize = 1;
const FADE_TIMER: usize = 2;

#[derive(Clone, Copy, Default)]
struct Shown {
    percent: f64,
    muted: bool,
    picture: Picture,
    scale: f32,
}

pub struct VolumeOsd {
    hwnd: HWND,
    shown: Cell<Shown>,
    opacity: Cell<u8>,
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(app) = crate::ui::app::current()
        && app.osd.handle(hwnd, message, w)
    {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

impl VolumeOsd {
    pub fn new() -> VolumeOsd {
        let extended = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        let hwnd = shell::create_window(w!("PodBridge.Osd"), procedure, "", WS_POPUP, extended, true);
        shell::set_dwm(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
        VolumeOsd { hwnd, shown: Cell::default(), opacity: Cell::new(0) }
    }

    /// Shows or refreshes the pop-up at the bottom center of the primary screen.
    pub fn show(&self, percent: f64, muted: bool, picture: Picture) {
        let (area, scale) = shell::work_area(false);
        self.shown.set(Shown { percent, muted, picture, scale });
        let (width, height) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
        let x = area.left + (area.right - area.left - width) / 2;
        let y = area.bottom - height - (BOTTOM_GAP * scale) as i32;
        self.set_opacity(255);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FADE_TIMER);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            SetTimer(Some(self.hwnd), HIDE_TIMER, VISIBLE_MS, None);
        }
    }

    fn set_opacity(&self, opacity: u8) {
        self.opacity.set(opacity);
        let _ = unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), opacity, LWA_ALPHA) };
    }

    fn handle(&self, hwnd: HWND, message: u32, w: WPARAM) -> bool {
        match message {
            WM_PAINT => gfx::paint(hwnd, |canvas| draw(canvas, self.shown.get())),
            WM_ERASEBKGND => {}
            WM_TIMER if w.0 == HIDE_TIMER => unsafe {
                let _ = KillTimer(Some(hwnd), HIDE_TIMER);
                SetTimer(Some(hwnd), FADE_TIMER, FADE_MS, None);
            },
            WM_TIMER if w.0 == FADE_TIMER => {
                self.set_opacity(self.opacity.get().saturating_sub(FADE_STEP));
                if self.opacity.get() == 0 {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), FADE_TIMER);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

fn draw(canvas: &Canvas, Shown { percent, muted, picture, scale }: Shown) {
    // The Windows pop-up follows the taskbar (system) theme, not the app theme.
    let light = glyphs::taskbar_uses_light_theme();
    let pick = |on_light, on_dark| Color(if light { on_light } else { on_dark });
    let (background, border) = (pick(0xF9F9F9, 0x2C2C2C), pick(0xDEDEDE, 0x404040));
    let (text, track_color) = (pick(0x1A1A1A, 0xFFFFFF), pick(0x8A8A8A, 0x9E9E9E));
    let (accent, thumb_ring) = (pick(0x005FB8, 0x60CDFF), pick(0xFFFFFF, 0x454545));

    let s = |v: f32| v * scale;
    let (width, height) = ((WIDTH * scale).floor(), (HEIGHT * scale).floor());
    let middle = height / 2.0;
    canvas.clear(background);
    canvas.stroke_rect(border, Rect::new(0.0, 0.0, width - 1.0, height - 1.0));

    // HomePod glyph instead of the speaker, so it is clear which device the keys control.
    let icon = Rect::new(s(16.0), middle - s(10.0), s(20.0), s(20.0));
    glyphs::draw_home_pod(canvas, picture, icon);
    if muted {
        let (far, out) = (icon.inflate(s(1.0), s(1.0)), icon);
        canvas.line(background, s(4.5), true, &[(far.x, far.y), (far.right(), far.y + far.h)]);
        canvas.line(text, s(1.6), true, &[(out.x, out.y), (out.right(), out.y + out.h)]);
    }

    // Value on the right, slider in between, as in the Windows pop-up.
    let font = Font::new("Segoe UI", s(13.0), false);
    let label = format!("{percent:.0}");
    let (label_width, label_height) = canvas.measure(&label, &font, 0.0);
    let label_right = width - s(16.0);
    canvas.text(&label, &font, text, label_right - label_width, middle - label_height / 2.0, label_width + 1.0);

    let (left, right) = (s(50.0), label_right - s(30.0));
    let x = left + (right - left) * (percent / 100.0) as f32;
    let level = if muted { track_color } else { accent };
    let track = Rect::new(left, middle - s(2.0), right - left, s(4.0));
    canvas.fill_round(track_color, track, s(2.0));
    canvas.fill_round(level, Rect { w: x - left, ..track }, s(2.0));
    let circle = |diameter: f32| Rect::new(x - diameter / 2.0, middle - diameter / 2.0, diameter, diameter);
    canvas.fill_ellipse(thumb_ring, circle(s(20.0)));
    canvas.stroke_ellipse(border, circle(s(20.0)));
    canvas.fill_ellipse(level, circle(s(12.0)));
}

/// Testing: draws the pop-up into an image without showing it.
pub fn render_to(path: &str, percent: f64, muted: bool, picture: Picture, scale: f32) -> bool {
    let bitmap = Bitmap::new((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
    draw(&bitmap.canvas(), Shown { percent, muted, picture, scale });
    bitmap.save_png(path)
}
