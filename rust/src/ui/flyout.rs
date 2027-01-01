//! Tray panel styled after the Windows 11 quick settings flyout. Drawn on a single surface; the clickable regions are
//! collected again on every paint.

use crate::engine::{BridgeState, Status};
use crate::lang::{self, Language};
use crate::protocol::mdns::AirPlayDevice;
use crate::settings::{LatencyMode, Settings};
use crate::t;
use crate::ui::app::{self, Action, App};
use crate::ui::gfx::{self, Bitmap, Canvas, Color, Font, Rect};
use crate::ui::{glyphs, shell};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const WIDTH: f32 = 340.0;
const PAD: f32 = 16.0;
const ROW: f32 = 44.0;
const MARGIN: f32 = 12.0;
/// Room for three more lines of status text: the reason of a failure is long.
const FAILED_EXTRA: f32 = 46.0;

/// Everything the panel shows.
pub struct View {
    pub devices: Vec<AirPlayDevice>,
    pub status: Status,
    pub settings: Settings,
    pub browsing: bool,
    pub auto_start: bool,
    /// The firewall rule or the audio driver is missing.
    pub needs_permission: bool,
}

#[derive(Default)]
struct Regions {
    actions: Vec<(Rect, Action)>,
    slider: Rect,
}

pub struct Flyout {
    hwnd: HWND,
    scale: Cell<f32>,
    regions: RefCell<Regions>,
    hover: RefCell<Option<Action>>,
    /// The slider's value while it is dragged.
    dragging: Cell<Option<f64>>,
    hidden_at: Cell<Option<Instant>>,
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(app) = app::current()
        && let Some(result) = app.flyout.handle(&app, message, w, l)
    {
        return result;
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

impl Flyout {
    pub fn new() -> Flyout {
        let hwnd = shell::create_window(
            w!("PodBridge.Panel"),
            procedure,
            "PodBridge",
            WS_POPUP,
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            true,
        );
        shell::set_dwm(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
        Flyout {
            hwnd,
            scale: Cell::new(1.0),
            regions: RefCell::default(),
            hover: RefCell::default(),
            dragging: Cell::default(),
            hidden_at: Cell::default(),
        }
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn show_near_tray(&self, app: &App) {
        let (area, scale) = shell::work_area(true);
        self.scale.set(scale);
        let (width, height) = ((WIDTH * scale) as i32, height(&app.view(), scale));
        let margin = (MARGIN * scale) as i32;
        unsafe {
            let (x, y) = (area.right - width - margin, area.bottom - height - margin);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.redraw();
        app.refresh_devices();
    }

    pub fn hide(&self) {
        if self.is_visible() {
            self.hidden_at.set(Some(Instant::now()));
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    /// A click on the tray icon. The click itself already took the focus away and closed an open panel; do not open it
    /// again then.
    pub fn toggle(&self, app: &App) {
        let just_closed = self.hidden_at.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300));
        if self.is_visible() {
            self.hide();
        } else if !just_closed {
            self.show_near_tray(app);
        }
    }

    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    /// Shows what changed; the height depends on the number of HomePods.
    pub fn sync(&self, app: &App) {
        if !self.is_visible() {
            return;
        }
        let (width, old) = gfx::client_size(self.hwnd);
        let new = height(&app.view(), self.scale.get());
        if new != old {
            let mut corner = POINT { x: 0, y: old };
            unsafe {
                let _ = ClientToScreen(self.hwnd, &mut corner);
                let _ =
                    SetWindowPos(self.hwnd, None, corner.x, corner.y - new, width, new, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        self.redraw();
    }

    /// Lower left corner of an action's region, for a menu that opens there.
    pub fn menu_anchor(&self, action: &Action) -> (HWND, i32, i32) {
        let regions = self.regions.borrow();
        let r = regions.actions.iter().find(|(_, a)| a == action).map_or(Rect::default(), |(r, _)| *r);
        let mut point = POINT { x: r.x as i32, y: (r.y + r.h) as i32 };
        let _ = unsafe { ClientToScreen(self.hwnd, &mut point) };
        (self.hwnd, point.x, point.y)
    }

    fn action_at(&self, x: f32, y: f32) -> Option<Action> {
        self.regions.borrow().actions.iter().find(|(r, _)| r.contains(x, y)).map(|(_, a)| a.clone())
    }

    fn drag_slider(&self, app: &App, x: f32) {
        let track = self.regions.borrow().slider;
        let value = ((x - track.x) / track.w * 100.0).clamp(0.0, 100.0) as f64;
        self.dragging.set(Some(value));
        app.engine.set_volume(value);
        self.redraw();
    }

    fn handle(&self, app: &App, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        // Coordinates are signed: a captured mouse can be left of or above the panel.
        let (x, y) = (l.0 as i16 as f32, (l.0 >> 16) as i16 as f32);
        match message {
            WM_PAINT => {
                let view = app.view();
                let hover = self.hover.borrow().clone();
                let mut regions = Regions::default();
                gfx::paint(self.hwnd, |canvas| {
                    regions = draw(canvas, &view, self.scale.get(), hover.as_ref(), self.dragging.get());
                });
                self.regions.replace(regions);
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_ACTIVATE if w.0 & 0xFFFF == WA_INACTIVE as usize => {
                if self.dragging.get().is_none() {
                    self.hide();
                }
            }
            WM_KEYDOWN if w.0 == VK_ESCAPE.0 as usize => self.hide(),
            WM_LBUTTONDOWN => {
                let grab = self.regions.borrow().slider.inflate(0.0, 10.0 * self.scale.get());
                if grab.contains(x, y) && app.engine.status().state == BridgeState::Streaming {
                    unsafe { SetCapture(self.hwnd) };
                    self.drag_slider(app, x);
                }
            }
            WM_MOUSEMOVE if self.dragging.get().is_some() => self.drag_slider(app, x),
            WM_MOUSEMOVE => {
                let action = self.action_at(x, y);
                if *self.hover.borrow() != action {
                    self.hover.replace(action);
                    self.redraw();
                }
                let cursor = if self.hover.borrow().is_some() { IDC_HAND } else { IDC_ARROW };
                unsafe { SetCursor(LoadCursorW(None, cursor).ok()) };
            }
            WM_LBUTTONUP if self.dragging.take().is_some() => {
                let _ = unsafe { ReleaseCapture() };
                self.redraw();
            }
            WM_LBUTTONUP => {
                if let Some(action) = self.action_at(x, y) {
                    app.perform(action);
                }
            }
            WM_RBUTTONUP => {
                if let Some(Action::ToggleDevice(id)) = self.action_at(x, y) {
                    app.perform(Action::ColorMenu(id));
                }
            }
            WM_CAPTURECHANGED => self.dragging.set(None),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

fn height(view: &View, scale: f32) -> i32 {
    let mut h = PAD + 44.0 + view.devices.len().max(1) as f32 * (ROW + 4.0);
    if view.needs_permission {
        h += 72.0;
    }
    if view.status.state == BridgeState::Failed {
        h += FAILED_EXTRA;
    }
    h += 58.0 + 8.0 + 70.0 + 2.0 * 36.0 + PAD;
    (h * scale) as i32
}

struct Colors {
    background: Color,
    card: Color,
    card_hover: Color,
    text: Color,
    subtext: Color,
    accent: Color,
    accent_text: Color,
    line: Color,
    warn: Color,
}

impl Colors {
    fn current() -> Colors {
        let light = glyphs::apps_use_light_theme();
        let pick = |on_light, on_dark| Color(if light { on_light } else { on_dark });
        Colors {
            background: pick(0xF3F3F3, 0x202020),
            card: pick(0xFBFBFB, 0x2D2D2D),
            card_hover: pick(0xF0F0F0, 0x383838),
            text: pick(0x1A1A1A, 0xFFFFFF),
            subtext: pick(0x606060, 0xAAAAAA),
            accent: pick(0x0067C0, 0x60CDFF),
            accent_text: pick(0xFFFFFF, 0x001E32),
            line: pick(0xE1E1E1, 0x3C3C3C),
            warn: pick(0x9D5D00, 0xFCE100),
        }
    }
}

fn status_text(view: &View) -> String {
    let detail = &view.status.detail;
    match view.status.state {
        BridgeState::Streaming => {
            // Without the name, which the highlighted card shows: there is only room for one line.
            let latency = view.settings.latency_label();
            t!("Playing · latency {latency}", "Çalıyor · gecikme {latency}", "播放中 · 延遲{latency}")
        }
        BridgeState::Connecting => t!("Connecting…", "Bağlanıyor…", "正在連線…"),
        BridgeState::Reconnecting => t!("Connection lost, {detail}", "Bağlantı koptu, {detail}", "連線中斷，{detail}"),
        BridgeState::NeedsFirewall => {
            t!("Permission needed", "İzin gerekiyor", "需要權限")
        }
        BridgeState::TakenOver | BridgeState::Failed => detail.clone(),
        BridgeState::Idle => t!("Pick a HomePod", "Bir HomePod seç", "選擇 HomePod"),
    }
}

fn draw(canvas: &Canvas, view: &View, scale: f32, hover: Option<&Action>, dragging: Option<f64>) -> Regions {
    let c = Colors::current();
    let s = |v: f32| v * scale;
    let mut regions = Regions::default();
    let status = &view.status;
    canvas.clear(c.background);

    // JhengHei UI has no semibold weight; its bold is the closest.
    let chinese = lang::current() == Language::TraditionalChinese;
    let big = Font::new(if chinese { lang::font_name() } else { "Segoe UI Semibold" }, s(15.0), chinese);
    let body = Font::new(lang::font_name(), s(14.0), false);
    let small = Font::new(lang::font_name(), s(12.0), false);

    let (x, w, mut y) = (s(PAD), s(WIDTH).floor() - 2.0 * s(PAD), s(PAD));
    let title = t!("Stream to HomePod", "Sesi HomePod'a aktar", "串流到 HomePod");
    canvas.text(&title, &big, c.text, x, y, w);
    y += s(24.0);

    // Small "Stereo…" link on the status line; it opens the left/right picker for two HomePods.
    let mut status_width = w;
    if !view.devices.is_empty() {
        let label = t!("Stereo…", "Stereo…", "立體聲…");
        let (lw, lh) = canvas.measure(&label, &small, 0.0);
        let link = Rect::new(x + w - lw, y, lw, lh);
        canvas.text(&label, &small, c.accent, link.x, link.y, lw + s(4.0));
        regions.actions.push((link, Action::StereoMenu));
        status_width = w - lw - s(8.0);
    }
    let problem = matches!(status.state, BridgeState::NeedsFirewall | BridgeState::Failed);
    let color = if problem { c.warn } else { c.subtext };
    let lines = if status.state == BridgeState::Failed { 4 } else { 1 };
    canvas.text_lines(&status_text(view), &small, color, Rect::new(x, y, status_width, 0.0), lines);
    y += s(26.0);
    if status.state == BridgeState::Failed {
        y += s(FAILED_EXTRA);
    }

    if view.devices.is_empty() {
        canvas.fill_round(c.card, Rect::new(x, y, w, s(ROW)), s(6.0));
        let text = if view.browsing {
            t!("Looking for HomePods…", "HomePod aranıyor…", "正在尋找 HomePod…")
        } else {
            t!("No HomePod found", "HomePod bulunamadı", "找不到 HomePod")
        };
        canvas.text(&text, &body, c.subtext, x + s(14.0), y + s(12.0), w - s(28.0));
        y += s(ROW + 4.0);
    }
    for device in &view.devices {
        let active = status.is_active_on(device);
        let action = Action::ToggleDevice(device.id.clone());
        let card = Rect::new(x, y, w, s(ROW));
        let fill = if active {
            c.accent
        } else if hover == Some(&action) {
            c.card_hover
        } else {
            c.card
        };
        let text = if active { c.accent_text } else { c.text };
        canvas.fill_round(fill, card, s(6.0));
        let pod = |device: &AirPlayDevice, dx: f32, dy: f32, size: f32| {
            let picture = glyphs::picture(device, &view.settings.pod_colors);
            glyphs::draw_home_pod(canvas, picture, Rect::new(x + s(dx), y + s(dy), s(size), s(size)))
        };
        if let [left, right] = device.members.as_slice() {
            // Two smaller HomePods side by side for a stereo pair.
            pod(&left.device, 10.0, 15.0, 15.0);
            pod(&right.device, 22.0, 15.0, 15.0);
        } else {
            pod(device, 12.0, 11.0, 22.0);
        }
        let mut name_width = w - s(54.0);
        if active && status.state == BridgeState::Streaming {
            let label = t!("Connected", "Bağlı", "已連線");
            let (lw, _) = canvas.measure(&label, &small, 0.0);
            canvas.text(&label, &small, text, x + w - s(10.0) - lw, y + s(14.0), lw + s(4.0));
            name_width -= lw + s(8.0);
        }
        canvas.text(&device.name, &body, text, x + s(40.0), y + s(12.0), name_width);
        regions.actions.push((card, action));
        y += s(ROW + 4.0);
    }

    if view.needs_permission {
        canvas.fill_round(c.card, Rect::new(x, y, w, s(66.0)), s(6.0));
        let text = t!(
            "HomePods need a one-time permission to work as speakers in Windows.",
            "HomePod'ların Windows'ta hoparlör olarak çalışması için tek seferlik izin gerekli.",
            "需要在 Windows 允許一次，才能把 HomePod 當成喇叭使用。"
        );
        canvas.text(&text, &small, c.text, x + s(12.0), y + s(6.0), w - s(24.0));
        let button = Rect::new(x + s(12.0), y + s(40.0), s(100.0), s(22.0));
        canvas.fill_round(c.accent, button, s(4.0));
        canvas.text_centered(&t!("Allow", "İzin ver", "允許"), &small, c.accent_text, button);
        regions.actions.push((button, Action::Allow));
        y += s(72.0);
    }

    y += s(6.0);
    canvas.text(&t!("Volume", "Ses seviyesi", "音量"), &small, c.subtext, x, y, w);
    let shown = dragging.unwrap_or(status.volume());
    let percent = t!("{shown:.0}%", "%{shown:.0}", "{shown:.0}%");
    let (pw, _) = canvas.measure(&percent, &small, 0.0);
    canvas.text(&percent, &small, c.subtext, x + w - pw, y, pw + s(4.0));
    y += s(22.0);
    let track = Rect::new(x + s(4.0), y + s(8.0), w - s(8.0), s(4.0));
    let level = if status.state == BridgeState::Streaming { c.accent } else { c.subtext };
    let knob = track.x + track.w * (shown / 100.0) as f32;
    canvas.fill_round(c.line, track, s(2.0));
    canvas.fill_round(level, Rect { w: knob - track.x, ..track }, s(2.0));
    canvas.fill_ellipse(level, Rect::new(knob - s(7.0), track.y - s(5.0), s(14.0), s(14.0)));
    regions.slider = track;
    y += s(36.0);

    canvas.line(c.line, 1.0, false, &[(x, y), (x + w, y)]);
    y += s(8.0);

    canvas.text(&t!("Latency", "Gecikme", "延遲"), &small, c.subtext, x, y, w);
    let edit = t!("Edit", "Düzenle", "編輯");
    let (ew, eh) = canvas.measure(&edit, &small, 0.0);
    canvas.text(&edit, &small, c.accent, x + w - ew, y, ew + s(4.0));
    regions.actions.push((Rect::new(x + w - ew, y, ew, eh), Action::EditPresets));
    y += s(20.0);
    let segment = w / 3.0;
    for (i, mode) in LatencyMode::ALL.into_iter().enumerate() {
        let gap = if i > 0 { s(2.0) } else { 0.0 };
        let r = Rect::new(x + i as f32 * segment + gap, y, segment - s(2.0), s(40.0));
        let on = view.settings.latency == mode;
        let action = Action::SetLatency(mode);
        let fill = if on {
            c.accent
        } else if hover == Some(&action) {
            c.card_hover
        } else {
            c.card
        };
        canvas.fill_round(fill, r, s(4.0));
        let text = if on { c.accent_text } else { c.text };
        canvas.text_centered(&preset_name(mode), &small, text, Rect { h: s(22.0), ..r });
        let buffer = format!("{} ms", view.settings.buffer_ms(mode));
        canvas.text_centered(&buffer, &small, text, Rect { y: r.y + s(17.0), h: s(22.0), ..r });
        regions.actions.push((r, action));
    }
    y += s(50.0);

    let options = [
        (
            t!("Volume keys control the HomePod", "Ses tuşları HomePod'u yönetsin", "用音量鍵控制 HomePod"),
            view.settings.volume_keys,
            Action::ToggleVolumeKeys,
        ),
        (t!("Start with Windows", "Windows ile başlat", "隨 Windows 啟動"), view.auto_start, Action::ToggleAutoStart),
    ];
    for (label, on, action) in options {
        let mark = Rect::new(x, y + s(6.0), s(18.0), s(18.0));
        canvas.fill_round(if on { c.accent } else { c.card }, mark, s(4.0));
        if on {
            let p = |dx: f32, dy: f32| (x + s(dx), y + s(dy));
            canvas.line(c.accent_text, s(2.0), false, &[p(4.0, 15.0), p(8.0, 19.0), p(14.0, 10.0)]);
        } else {
            canvas.stroke_round(c.subtext, 1.0, mark, s(4.0));
        }
        let color = if hover == Some(&action) { c.accent } else { c.text };
        canvas.text(&label, &small, color, x + s(26.0), y + s(6.0), w - s(26.0));
        regions.actions.push((Rect::new(x, y, w, s(30.0)), action));
        y += s(36.0);
    }
    regions
}

pub fn preset_name(mode: LatencyMode) -> String {
    match mode {
        LatencyMode::Low => t!("Low", "Düşük", "低延遲"),
        LatencyMode::Balanced => t!("Balanced", "Dengeli", "平衡"),
        LatencyMode::Stable => t!("Stable", "Kararlı", "穩定"),
    }
}

/// Testing: draws the panel into an image without showing it.
pub fn render_to(path: &str, view: &View, scale: f32) -> bool {
    let bitmap = Bitmap::new((WIDTH * scale) as i32, height(view, scale));
    draw(&bitmap.canvas(), view, scale, None, None);
    bitmap.save_png(path)
}
