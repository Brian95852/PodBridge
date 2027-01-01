//! Edits the buffer length of the Low, Balanced and Stable presets. Drawn in the Windows 11 style, light or dark with the
//! Windows app theme. The fields and buttons are real controls, so Tab, Enter, Escape and screen readers work.

use crate::settings::*;
use crate::t;
use crate::ui::flyout::preset_name;
use crate::ui::gfx::{self, Bitmap, Canvas, Color, Font, Rect};
use crate::ui::{glyphs, shell};
use crate::{lang, win::wide};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETSEL, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED};
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_DOWN, VK_UP};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CRACKLE_RISK_BELOW_MS: u32 = 100;
const STEP: u32 = 10;
const FIRST_FIELD: i32 = 100;
const RESET: i32 = 200;

const PAD_X: f32 = 20.0;
const PAD_Y: f32 = 16.0;
const CONTENT: f32 = 380.0;
const ROW: f32 = 40.0;
const FIELD: (f32, f32) = (78.0, 32.0);

pub struct Presets {
    pub low: u32,
    pub balanced: u32,
    pub stable: u32,
}

type OnSave = Box<dyn FnOnce(Presets)>;

struct Editor {
    hwnd: HWND,
    scale: f32,
    fields: [HWND; 3],
    edit_font: HFONT,
    edit_background: HBRUSH,
    layout: Layout,
    on_save: RefCell<Option<OnSave>>,
}

/// Vertical positions, in pixels.
struct Layout {
    rows: f32,
    label_width: f32,
    warning: f32,
    buttons: f32,
}

thread_local! {
    static EDITOR: RefCell<Option<Rc<Editor>>> = const { RefCell::new(None) };
}

fn editor() -> Option<Rc<Editor>> {
    EDITOR.with_borrow(Clone::clone)
}

/// For the message loop: Tab, Enter and Escape are handled by Windows if this returns true.
pub fn dialog_message(message: &MSG) -> bool {
    editor().is_some_and(|e| unsafe { IsDialogMessageW(e.hwnd, message).as_bool() })
}

struct Colors {
    background: Color,
    surface: Color,
    pressed: Color,
    text: Color,
    subtext: Color,
    border: Color,
    accent: Color,
    accent_pressed: Color,
    accent_text: Color,
    warn: Color,
}

impl Colors {
    fn current() -> Colors {
        let light = glyphs::apps_use_light_theme();
        let pick = |on_light, on_dark| Color(if light { on_light } else { on_dark });
        Colors {
            background: pick(0xF3F3F3, 0x202020),
            surface: pick(0xFBFBFB, 0x2D2D2D),
            pressed: pick(0xF0F0F0, 0x272727),
            text: pick(0x1A1A1A, 0xFFFFFF),
            subtext: pick(0x606060, 0xC8C8C8),
            border: pick(0xDCDCDC, 0x404040),
            accent: pick(0x005FB8, 0x60CDFF),
            accent_pressed: pick(0x3183CA, 0x54A7CD),
            accent_text: pick(0xFFFFFF, 0x001E32),
            warn: pick(0x9D5D00, 0xFFC850),
        }
    }
}

fn font(scale: f32) -> Font {
    Font::new(lang::font_name(), 12.67 * scale, false)
}

fn intro() -> String {
    t!(
        "A smaller buffer means less latency, but audio may break up when Wi-Fi is jittery.",
        "Tampon küçüldükçe gecikme azalır, ama Wi-Fi dalgalanmasında ses bozulabilir.",
        "緩衝越小，延遲越低；但 Wi-Fi 不穩時，聲音可能會斷續。"
    )
}

fn warning(risky: bool) -> String {
    const MS: u32 = CRACKLE_RISK_BELOW_MS;
    if risky {
        t!(
            "Crackling is likely below {MS} ms. The HomePod wants packets 70 ms ahead; crackling was heard at 50 ms.",
            "{MS} ms altında cızırtı riski yüksek. HomePod paketleri 70 ms önceden istiyor; 50 ms'de cızırtı duyuldu.",
            "低於 {MS} 毫秒時容易出現爆音。HomePod 需要提前 70 毫秒收到封包；實測 50 毫秒時聽得到爆音。"
        )
    } else {
        t!(
            "Latency values are estimates based on measurements.",
            "Gecikme değerleri ölçümlerden tahmindir.",
            "延遲數值是依實測結果估算。"
        )
    }
}

/// Opens the editor, or brings it to the front. `on_save` is called if the user saves.
pub fn open(settings: &Settings, on_save: impl FnOnce(Presets) + 'static) {
    if let Some(editor) = editor() {
        let _ = unsafe { SetForegroundWindow(editor.hwnd) };
        return;
    }
    let (area, scale) = shell::work_area(true);
    let editor = create(settings, scale, Some(Box::new(on_save)));
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(editor.hwnd, &mut rect);
        let x = (area.left + area.right - (rect.right - rect.left)) / 2;
        let y = (area.top + area.bottom - (rect.bottom - rect.top)) / 2;
        let _ = SetWindowPos(editor.hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(editor.hwnd);
        let _ = SetFocus(Some(editor.fields[0]));
        SendMessageW(editor.fields[0], EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

fn create(settings: &Settings, scale: f32, on_save: Option<OnSave>) -> Rc<Editor> {
    let s = |v: f32| v * scale;
    let (style, extended) =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU, WS_EX_DLGMODALFRAME | WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT);
    let title = t!("Latency presets", "Gecikme ön ayarları", "延遲預設值");
    let hwnd = shell::create_window(w!("PodBridge.Presets"), procedure, &title, style, extended, false);

    let colors = Colors::current();
    shell::set_dwm(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, !glyphs::apps_use_light_theme() as u32);
    shell::set_dwm(hwnd, DWMWA_CAPTION_COLOR, colors.background.colorref());
    shell::set_dwm(hwnd, DWMWA_TEXT_COLOR, colors.text.colorref());

    let measuring = Bitmap::new(1, 1);
    let canvas = measuring.canvas();
    let font = font(scale);
    let height_of = |text: &str| canvas.measure(text, &font, s(CONTENT)).1.ceil();
    let rows = s(PAD_Y) + height_of(&intro()) + s(12.0);
    let label_width =
        LatencyMode::ALL.map(|m| canvas.measure(&preset_name(m), &font, 0.0).0).into_iter().fold(0.0, f32::max);
    let warning_y = rows + 3.0 * s(ROW) + s(10.0);
    let buttons = warning_y + height_of(&warning(true)) + s(14.0);
    let layout = Layout { rows, label_width: label_width + s(18.0), warning: warning_y, buttons };

    let child = |class: PCWSTR, text: &str, style: u32, id: i32, r: Rect| unsafe {
        let text = wide(text);
        let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style);
        let (x, y, w, h) = (r.x as i32, r.y as i32, r.w.ceil() as i32, r.h.ceil() as i32);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(text.as_ptr()),
            style,
            x,
            y,
            w,
            h,
            Some(hwnd),
            Some(HMENU(id as _)),
            None,
            None,
        )
        .unwrap_or_default()
    };
    let edit_font = unsafe {
        let name = wide(lang::font_name());
        let height = -(12.67 * scale).round() as i32;
        CreateFontW(
            height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(name.as_ptr()),
        )
    };
    let fields = [0, 1, 2].map(|i| {
        let r = field_rect(&layout, scale, i).inflate(-s(10.0), -s(7.0));
        let text = settings.buffer_ms(LatencyMode::ALL[i]).to_string();
        let field = child(w!("EDIT"), &text, (ES_RIGHT | ES_NUMBER | ES_AUTOHSCROLL) as u32, FIRST_FIELD + i as i32, r);
        unsafe {
            SendMessageW(field, WM_SETFONT, Some(WPARAM(edit_font.0 as usize)), None);
            let _ = SetWindowSubclass(field, Some(field_procedure), 1, 0);
        }
        field
    });

    // Right-aligned, laid out from the right; created from the left so that Tab follows the reading order.
    let labels = [
        (RESET, t!("Defaults", "Varsayılanlar", "還原預設值")),
        (IDOK.0, t!("Save", "Kaydet", "儲存")),
        (IDCANCEL.0, t!("Cancel", "İptal", "取消")),
    ];
    let widths = [0, 1, 2].map(|i| (canvas.measure(&labels[i].1, &font, 0.0).0 + s(28.0)).max(s(84.0)).ceil());
    let mut x = s(PAD_X + CONTENT) - widths.iter().sum::<f32>() - 2.0 * s(8.0);
    for ((id, label), width) in labels.iter().zip(widths) {
        child(w!("BUTTON"), label, BS_OWNERDRAW as u32, *id, Rect::new(x, layout.buttons, width, s(32.0)));
        x += width + s(8.0);
    }

    let client_height = layout.buttons + s(32.0 + PAD_Y);
    let mut frame = RECT { left: 0, top: 0, right: s(CONTENT + 2.0 * PAD_X) as i32, bottom: client_height as i32 };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut frame, style, false, extended, (96.0 * scale) as u32);
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    let edit_background = unsafe { CreateSolidBrush(COLORREF(colors.surface.colorref())) };
    let editor =
        Rc::new(Editor { hwnd, scale, fields, edit_font, edit_background, layout, on_save: RefCell::new(on_save) });
    EDITOR.set(Some(editor.clone()));
    editor
}

fn field_rect(layout: &Layout, scale: f32, row: usize) -> Rect {
    let y = layout.rows + (row as f32 * ROW + 4.0) * scale;
    Rect::new(PAD_X * scale + layout.label_width, y, FIELD.0 * scale, FIELD.1 * scale)
}

fn window_text(hwnd: HWND) -> String {
    let mut text = [0; 64];
    let length = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
    String::from_utf16_lossy(&text[..length])
}

fn value(field: HWND) -> u32 {
    window_text(field).parse().unwrap_or(MIN_BUFFER_MS).clamp(MIN_BUFFER_MS, MAX_BUFFER_MS)
}

fn set_value(field: HWND, value: u32) {
    let text = wide(&value.clamp(MIN_BUFFER_MS, MAX_BUFFER_MS).to_string());
    unsafe {
        let _ = SetWindowTextW(field, PCWSTR(text.as_ptr()));
        SendMessageW(field, EM_SETSEL, Some(WPARAM(text.len())), Some(LPARAM(text.len() as isize)));
    }
}

/// Up and Down change a field by 10 ms.
unsafe extern "system" fn field_procedure(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if message == WM_KEYDOWN {
        let up = w.0 == VK_UP.0 as usize;
        if up || w.0 == VK_DOWN.0 as usize {
            set_value(hwnd, if up { value(hwnd) + STEP } else { value(hwnd) - STEP });
            return LRESULT(0);
        }
    }
    unsafe { DefSubclassProc(hwnd, message, w, l) }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(editor) = editor()
        && let Some(result) = editor.handle(message, w, l)
    {
        return result;
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

impl Editor {
    fn values(&self) -> Presets {
        let [low, balanced, stable] = self.fields.map(value);
        Presets { low, balanced, stable }
    }

    fn handle(&self, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        match message {
            WM_PAINT => gfx::paint(self.hwnd, |canvas| self.draw(canvas)),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_CTLCOLOREDIT => {
                let colors = Colors::current();
                let hdc = HDC(w.0 as _);
                unsafe {
                    SetTextColor(hdc, COLORREF(colors.text.colorref()));
                    SetBkColor(hdc, COLORREF(colors.surface.colorref()));
                }
                return Some(LRESULT(self.edit_background.0 as isize));
            }
            WM_DRAWITEM => {
                // Windows passes a valid pointer with this message.
                if let Some(item) = unsafe { (l.0 as *const DRAWITEMSTRUCT).as_ref() } {
                    self.draw_button(item);
                }
                return Some(LRESULT(1));
            }
            WM_COMMAND => self.command((w.0 & 0xFFFF) as i32, (w.0 >> 16) as u32),
            WM_CLOSE => self.close(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn command(&self, id: i32, notification: u32) {
        match id {
            _ if id == IDOK.0 => {
                let on_save = self.on_save.take();
                let values = self.values();
                self.close();
                if let Some(on_save) = on_save {
                    on_save(values);
                }
            }
            _ if id == IDCANCEL.0 => self.close(),
            RESET => {
                let defaults = [DEFAULT_LOW_BUFFER_MS, DEFAULT_BALANCED_BUFFER_MS, DEFAULT_STABLE_BUFFER_MS];
                self.fields.into_iter().zip(defaults).for_each(|(field, default)| set_value(field, default));
            }
            _ => {
                if let Some(&field) = self.fields.get((id - FIRST_FIELD) as usize) {
                    if notification == EN_KILLFOCUS {
                        set_value(field, value(field));
                    }
                    let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
                }
            }
        }
    }

    fn close(&self) {
        EDITOR.set(None);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(self.edit_font.into());
            let _ = DeleteObject(self.edit_background.into());
        }
    }

    fn draw(&self, canvas: &Canvas) {
        let c = Colors::current();
        let s = |v: f32| v * self.scale;
        let font = font(self.scale);
        canvas.clear(c.background);
        canvas.text(&intro(), &font, c.subtext, s(PAD_X), s(PAD_Y), s(CONTENT));

        let focus = unsafe { GetFocus() };
        for (i, mode) in LatencyMode::ALL.into_iter().enumerate() {
            let field = field_rect(&self.layout, self.scale, i);
            let (_, text_height) = canvas.measure("0", &font, 0.0);
            let text_y = field.y + (field.h - text_height) / 2.0;
            canvas.text(&preset_name(mode), &font, c.text, s(PAD_X), text_y, self.layout.label_width);
            let edge = Rect::new(field.x + 0.5, field.y + 0.5, field.w - 1.0, field.h - 1.0);
            canvas.fill_round(c.surface, edge, s(4.0));
            canvas.stroke_round(c.border, 1.0, edge, s(4.0));
            if focus == self.fields[i] {
                let underline = Rect::new(field.x + s(3.0), field.y + field.h - 2.0, field.w - s(6.0), 2.0);
                canvas.fill_rect(c.accent, underline);
            }
            let ms = round_to_ten(estimate_end_to_end_ms(value(self.fields[i])));
            let text = t!("ms buffer, latency ≈ {ms} ms", "ms tampon, gecikme ≈ {ms} ms", "毫秒緩衝，延遲 ≈ {ms} 毫秒");
            let x = field.right() + s(10.0);
            canvas.text(&text, &font, c.subtext, x, text_y, s(PAD_X + CONTENT) - x);
        }
        let Presets { low, balanced, stable } = self.values();
        let risky = low.min(balanced).min(stable) < CRACKLE_RISK_BELOW_MS;
        canvas.text(&warning(risky), &font, c.warn, s(PAD_X), self.layout.warning, s(CONTENT));
    }

    /// Windows 11 button: rounded, accent filled for Save, a subtle surface with a border otherwise.
    fn draw_button(&self, item: &DRAWITEMSTRUCT) {
        let c = Colors::current();
        let (width, height) = (item.rcItem.right, item.rcItem.bottom);
        let primary = item.CtlID == IDOK.0 as u32;
        let has = |state: windows::Win32::UI::Controls::ODS_FLAGS| item.itemState.0 & state.0 != 0;
        let fill = match (primary, has(ODS_SELECTED)) {
            (true, false) => c.accent,
            (true, true) => c.accent_pressed,
            (false, false) => c.surface,
            (false, true) => c.pressed,
        };
        gfx::buffered(item.hDC, width, height, |canvas| {
            canvas.clear(c.background);
            let edge = Rect::new(0.5, 0.5, width as f32 - 1.0, height as f32 - 1.0);
            canvas.fill_round(fill, edge, 4.0 * self.scale);
            if !primary {
                canvas.stroke_round(c.border, 1.0, edge, 4.0 * self.scale);
            }
            if has(ODS_FOCUS) && !has(ODS_NOFOCUSRECT) {
                canvas.stroke_round(c.text, 1.5, edge.inflate(-2.0, -2.0), 3.0 * self.scale);
            }
            let text = if primary { c.accent_text } else { c.text };
            canvas.text_centered(&window_text(item.hwndItem), &font(self.scale), text, edge);
        });
    }
}

/// Testing: draws the dialog's content into an image without showing it on screen.
pub fn render_to(path: &str, settings: &Settings, scale: f32) -> bool {
    let editor = create(settings, scale, None);
    unsafe {
        // The controls only draw once the window is shown, so it is shown far outside the visible screen.
        let _ = SetWindowPos(editor.hwnd, None, -8000, -8000, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE);
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
        let (width, height) = gfx::client_size(editor.hwnd);
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let previous = SelectObject(memory, bitmap.into());
        const CLIENT_ONLY: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(1);
        let _ = PrintWindow(editor.hwnd, memory, CLIENT_ONLY);
        SelectObject(memory, previous);
        let saved = Bitmap::from_hbitmap(bitmap).save_png(path);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        editor.close();
        saved
    }
}
