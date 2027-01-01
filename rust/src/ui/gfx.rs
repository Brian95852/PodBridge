//! Drawing with GDI+. Drawing errors only affect how something looks, so statuses are not checked.

use crate::win::wide;
use std::ptr::null_mut;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, HICON};
use windows::core::{GUID, PCWSTR};

const PNG_ENCODER: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;

/// 0xRRGGBB, opaque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u32);

impl Color {
    fn argb(self) -> u32 {
        0xFF00_0000 | self.0
    }

    /// The byte order GDI and DWM use.
    pub fn colorref(self) -> u32 {
        (self.0 & 0xFF) << 16 | self.0 & 0xFF00 | self.0 >> 16
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn inflate(self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x - dx, self.y - dy, self.w + 2.0 * dx, self.h + 2.0 * dy)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }
}

/// Must run once before anything is drawn.
pub fn start() {
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    let mut token = 0;
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
}

pub struct Path(*mut GpPath);

impl Path {
    pub fn new() -> Path {
        let mut path = null_mut();
        unsafe { GdipCreatePath(FillModeAlternate, &mut path) };
        Path(path)
    }

    pub fn arc(&mut self, r: Rect, start: f32, sweep: f32) {
        unsafe { GdipAddPathArc(self.0, r.x, r.y, r.w, r.h, start, sweep) };
    }

    pub fn close(&mut self) {
        unsafe { GdipClosePathFigure(self.0) };
    }

    fn round_rect(r: Rect, radius: f32) -> Path {
        let d = (radius * 2.0).min(r.w).min(r.h);
        let mut path = Path::new();
        for (x, y, start) in [
            (r.x, r.y, 180.0),
            (r.right() - d, r.y, 270.0),
            (r.right() - d, r.y + r.h - d, 0.0),
            (r.x, r.y + r.h - d, 90.0),
        ] {
            path.arc(Rect::new(x, y, d, d), start, 90.0);
        }
        path.close();
        path
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        unsafe { GdipDeletePath(self.0) };
    }
}

pub struct Font(*mut GpFont);

impl Font {
    pub fn new(name: &str, pixels: f32, bold: bool) -> Font {
        let (mut family, mut font) = (null_mut(), null_mut());
        let name = wide(name);
        unsafe {
            if GdipCreateFontFamilyFromName(PCWSTR(name.as_ptr()), null_mut(), &mut family).0 != 0 {
                GdipGetGenericFontFamilySansSerif(&mut family);
            }
            let style = if bold { FontStyleBold.0 } else { FontStyleRegular.0 };
            GdipCreateFont(family, pixels, style, UnitPixel, &mut font);
            GdipDeleteFontFamily(family);
        }
        Font(font)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { GdipDeleteFont(self.0) };
    }
}

pub struct Canvas(*mut GpGraphics);

impl Canvas {
    pub fn for_hdc(hdc: HDC) -> Canvas {
        let mut graphics = null_mut();
        unsafe { GdipCreateFromHDC(hdc, &mut graphics) };
        Canvas::new(graphics)
    }

    fn new(graphics: *mut GpGraphics) -> Canvas {
        unsafe {
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            GdipSetTextRenderingHint(graphics, TextRenderingHintClearTypeGridFit);
        }
        Canvas(graphics)
    }

    fn brush(argb: u32, draw: impl FnOnce(*mut GpBrush)) {
        let mut brush = null_mut();
        unsafe {
            GdipCreateSolidFill(argb, &mut brush);
            draw(brush.cast());
            GdipDeleteBrush(brush.cast());
        }
    }

    fn pen(color: Color, width: f32, draw: impl FnOnce(*mut GpPen)) {
        let mut pen = null_mut();
        unsafe {
            GdipCreatePen1(color.argb(), width, UnitPixel, &mut pen);
            draw(pen);
            GdipDeletePen(pen);
        }
    }

    pub fn clear(&self, color: Color) {
        unsafe { GdipGraphicsClear(self.0, color.argb()) };
    }

    pub fn fill_path(&self, color: Color, path: &Path) {
        Self::brush(color.argb(), |b| unsafe {
            GdipFillPath(self.0, b, path.0);
        });
    }

    pub fn fill_round(&self, color: Color, r: Rect, radius: f32) {
        if r.w > 0.0 && r.h > 0.0 {
            self.fill_path(color, &Path::round_rect(r, radius));
        }
    }

    pub fn stroke_round(&self, color: Color, width: f32, r: Rect, radius: f32) {
        let path = Path::round_rect(r, radius);
        Self::pen(color, width, |p| unsafe {
            GdipDrawPath(self.0, p, path.0);
        });
    }

    pub fn fill_rect(&self, color: Color, r: Rect) {
        self.fill_rect_argb(color.argb(), r);
    }

    /// 0xAARRGGBB, for see-through pixels.
    pub fn fill_rect_argb(&self, argb: u32, r: Rect) {
        Self::brush(argb, |b| unsafe {
            GdipFillRectangle(self.0, b, r.x, r.y, r.w, r.h);
        });
    }

    pub fn stroke_rect(&self, color: Color, r: Rect) {
        Self::pen(color, 1.0, |p| unsafe {
            GdipDrawRectangle(self.0, p, r.x, r.y, r.w, r.h);
        });
    }

    pub fn fill_ellipse(&self, color: Color, r: Rect) {
        Self::brush(color.argb(), |b| unsafe {
            GdipFillEllipse(self.0, b, r.x, r.y, r.w, r.h);
        });
    }

    pub fn stroke_ellipse(&self, color: Color, r: Rect) {
        Self::pen(color, 1.0, |p| unsafe {
            GdipDrawEllipse(self.0, p, r.x, r.y, r.w, r.h);
        });
    }

    /// A line through the points, with round ends if `round`.
    pub fn line(&self, color: Color, width: f32, round: bool, points: &[(f32, f32)]) {
        let points: Vec<PointF> = points.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        Self::pen(color, width, |p| unsafe {
            if round {
                GdipSetPenLineCap197819(p, LineCapRound, LineCapRound, DashCapRound);
            }
            GdipDrawLines(self.0, p, points.as_ptr(), points.len() as i32);
        });
    }

    /// Text in a box of the given width, two lines at most; what does not fit ends in an ellipsis.
    pub fn text(&self, text: &str, font: &Font, color: Color, x: f32, y: f32, w: f32) {
        self.text_lines(text, font, color, Rect::new(x, y, w, 0.0), 2);
    }

    /// Like `text` with another limit; the height of the box is not used.
    pub fn text_lines(&self, text: &str, font: &Font, color: Color, r: Rect, lines: u32) {
        let text = wide(text);
        let mut line = 0.0;
        let mut format = null_mut();
        Self::brush(color.argb(), |b| unsafe {
            GdipGetFontHeight(font.0, self.0, &mut line);
            GdipCreateStringFormat(StringFormatFlagsLineLimit.0, 0, &mut format);
            GdipSetStringFormatTrimming(format, StringTrimmingEllipsisCharacter);
            let bounds = RectF { X: r.x, Y: r.y, Width: r.w, Height: line.ceil() * 1.1 * lines as f32 };
            GdipDrawString(self.0, PCWSTR(text.as_ptr()), -1, font.0, &bounds, format, b);
            GdipDeleteStringFormat(format);
        });
    }

    /// Size of the text; with a `width`, wrapped into that width.
    pub fn measure(&self, text: &str, font: &Font, width: f32) -> (f32, f32) {
        let text = wide(text);
        let layout = RectF { X: 0.0, Y: 0.0, Width: width, Height: 0.0 };
        let mut bounds = RectF::default();
        unsafe {
            GdipMeasureString(
                self.0,
                PCWSTR(text.as_ptr()),
                -1,
                font.0,
                &layout,
                null_mut(),
                &mut bounds,
                null_mut(),
                null_mut(),
            )
        };
        (bounds.Width, bounds.Height)
    }

    pub fn text_centered(&self, text: &str, font: &Font, color: Color, r: Rect) {
        let (w, h) = self.measure(text, font, 0.0);
        self.text(text, font, color, r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w + 1.0);
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.0) };
    }
}

pub struct Bitmap(*mut GpBitmap);

impl Bitmap {
    pub fn new(width: i32, height: i32) -> Bitmap {
        let mut bitmap = null_mut();
        unsafe { GdipCreateBitmapFromScan0(width, height, 0, PIXEL_FORMAT_32BPP_ARGB, None, &mut bitmap) };
        Bitmap(bitmap)
    }

    pub fn from_hbitmap(source: HBITMAP) -> Bitmap {
        let mut bitmap = null_mut();
        unsafe { GdipCreateBitmapFromHBITMAP(source, HPALETTE::default(), &mut bitmap) };
        Bitmap(bitmap)
    }

    pub fn canvas(&self) -> Canvas {
        let mut graphics = null_mut();
        unsafe { GdipGetImageGraphicsContext(self.0.cast(), &mut graphics) };
        Canvas::new(graphics)
    }

    pub fn save_png(&self, path: &str) -> bool {
        let path = wide(path);
        unsafe { GdipSaveImageToFile(self.0.cast(), PCWSTR(path.as_ptr()), &PNG_ENCODER, std::ptr::null()).0 == 0 }
    }

    /// The caller owns the icon.
    pub fn to_icon(&self) -> HICON {
        let mut icon = HICON::default();
        unsafe { GdipCreateHICONFromBitmap(self.0, &mut icon) };
        icon
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.0.cast()) };
    }
}

/// Draws into memory first and copies the result at once, so nothing flickers.
pub fn buffered(target: HDC, width: i32, height: i32, draw: impl FnOnce(&Canvas)) {
    unsafe {
        let memory = CreateCompatibleDC(Some(target));
        let bitmap = CreateCompatibleBitmap(target, width, height);
        let previous = SelectObject(memory, bitmap.into());
        draw(&Canvas::for_hdc(memory));
        let _ = BitBlt(target, 0, 0, width, height, Some(memory), 0, 0, SRCCOPY);
        SelectObject(memory, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
    }
}

/// Answers WM_PAINT.
pub fn paint(hwnd: HWND, draw: impl FnOnce(&Canvas)) {
    let mut info = PAINTSTRUCT::default();
    let (width, height) = client_size(hwnd);
    unsafe {
        let hdc = BeginPaint(hwnd, &mut info);
        if width > 0 && height > 0 {
            buffered(hdc, width, height, draw);
        }
        let _ = EndPaint(hwnd, &info);
    }
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    (rect.right, rect.bottom)
}
