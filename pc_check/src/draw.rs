//! Отрисовка через плоский API GDI+.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

use crate::collect::{wide, State};
use crate::{App, HEAD};

pub const BUTTONS: [&str; 6] = ["Refresh", "Copy", "Save", "1.21.11", "1.21.4", "Choose folder"];
const BUTTON_ICONS: [i32; 6] = [6, 7, 8, 5, 5, 5];

const WHITE: u32 = 0xFFF4F4F7;
const DIM: u32 = 0xFFA8A8B2;
const ACCENT: u32 = 0xFFC48CD2;
const AMBER: u32 = 0xFFFFC069;
const GREEN: u32 = 0xFF78DEA8;
const CARD: u32 = 0xFF1E1E22;
const EDGE: u32 = 0xFF3E3E46;
const BACK: u32 = 0xFF2E2E32;

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    u32::from_be_bytes([a, r, g, b])
}
fn alpha(color: u32, a: u8) -> u32 {
    (color & 0x00FF_FFFF) | ((a as u32) << 24)
}

#[derive(Clone, Copy, Default)]
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}
fn pt(x: f32, y: f32) -> PointF {
    PointF { X: x, Y: y }
}

// ---------- обёртка над Graphics ----------
struct Canvas {
    g: *mut GpGraphics,
    font: &'static str,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.g) };
    }
}

struct Pen(*mut GpPen);
impl Pen {
    fn new(color: u32, width: f32) -> Self {
        let mut p = null_mut();
        unsafe { GdipCreatePen1(color, width, UnitWorld, &mut p) };
        Pen(p)
    }
}
impl Drop for Pen {
    fn drop(&mut self) {
        unsafe { GdipDeletePen(self.0) };
    }
}

struct Brush(*mut GpSolidFill);
impl Brush {
    fn new(color: u32) -> Self {
        let mut b = null_mut();
        unsafe { GdipCreateSolidFill(color, &mut b) };
        Brush(b)
    }
    fn raw(&self) -> *mut GpBrush {
        self.0.cast()
    }
}
impl Drop for Brush {
    fn drop(&mut self) {
        unsafe { GdipDeleteBrush(self.raw()) };
    }
}

struct Font { family: *mut GpFontFamily, font: *mut GpFont }
impl Font {
    fn new(name: &str, size: f32, bold: bool) -> Self {
        let name = wide(name);
        let (mut family, mut font) = (null_mut(), null_mut());
        unsafe {
            GdipCreateFontFamilyFromName(name.as_ptr(), null_mut(), &mut family);
            let style = if bold { FontStyleBold } else { FontStyleRegular };
            GdipCreateFont(family, size, style, UnitPixel, &mut font);
        }
        Font { family, font }
    }
}
impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteFont(self.font);
            GdipDeleteFontFamily(self.family);
        }
    }
}

/// Первый доступный шрифт из списка.
pub fn pick_font() -> &'static str {
    for name in ["Segoe UI Variable Text", "Segoe UI", "Tahoma"] {
        let w = wide(name);
        let mut family = null_mut();
        unsafe {
            if GdipCreateFontFamilyFromName(w.as_ptr(), null_mut(), &mut family) == Ok {
                GdipDeleteFontFamily(family);
                return name;
            }
        }
    }
    "Arial"
}

impl Canvas {
    fn new(dc: HDC, scale: f32, font: &'static str) -> Self {
        let mut g = null_mut();
        unsafe {
            GdipCreateFromHDC(dc, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetTextRenderingHint(g, TextRenderingHintClearTypeGridFit);
            GdipScaleWorldTransform(g, scale, scale, MatrixOrderPrepend);
        }
        Canvas { g, font }
    }
    fn draw_line(&self, p: &Pen, x1: f32, y1: f32, x2: f32, y2: f32) {
        unsafe { GdipDrawLine(self.g, p.0, x1, y1, x2, y2) };
    }
    fn draw_rect(&self, p: &Pen, x: f32, y: f32, w: f32, h: f32) {
        unsafe { GdipDrawRectangle(self.g, p.0, x, y, w, h) };
    }
    fn draw_arc(&self, p: &Pen, r: Rect, start: f32, sweep: f32) {
        unsafe { GdipDrawArc(self.g, p.0, r.x, r.y, r.w, r.h, start, sweep) };
    }
    fn polygon(&self, p: &Pen, points: &[PointF]) {
        unsafe { GdipDrawPolygon(self.g, p.0, points.as_ptr(), points.len() as i32) };
    }
    fn lines(&self, p: &Pen, points: &[PointF]) {
        unsafe { GdipDrawLines(self.g, p.0, points.as_ptr(), points.len() as i32) };
    }
    fn fill_rect(&self, color: u32, r: Rect) {
        let b = Brush::new(color);
        unsafe { GdipFillRectangle(self.g, b.raw(), r.x, r.y, r.w, r.h) };
    }
    fn fill_ellipse(&self, color: u32, r: Rect) {
        let b = Brush::new(color);
        unsafe { GdipFillEllipse(self.g, b.raw(), r.x, r.y, r.w, r.h) };
    }

    /// Прямоугольник со скруглёнными углами: заливка и обводка.
    fn panel(&self, r: Rect, fill: u32, edge: u32, rad: f32) {
        let d = rad * 2.0;
        let brush = Brush::new(fill);
        let pen = Pen::new(edge, 1.0);
        unsafe {
            let mut path = null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            GdipAddPathArc(path, r.x, r.y, d, d, 180.0, 90.0);
            GdipAddPathArc(path, r.x + r.w - d, r.y, d, d, 270.0, 90.0);
            GdipAddPathArc(path, r.x + r.w - d, r.y + r.h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(path, r.x, r.y + r.h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(path);
            GdipFillPath(self.g, brush.raw(), path);
            GdipDrawPath(self.g, pen.0, path);
            GdipDeletePath(path);
        }
    }

    /// Одна строка, длинный текст обрезается многоточием.
    fn text(&self, s: &str, r: Rect, size: f32, color: u32, bold: bool, right: bool) {
        let font = Font::new(self.font, size, bold);
        let brush = Brush::new(color);
        let w: Vec<u16> = s.encode_utf16().collect();
        let area = RectF { X: r.x, Y: r.y, Width: r.w, Height: r.h };
        unsafe {
            let mut fmt = null_mut();
            GdipCreateStringFormat(0, 0, &mut fmt);
            GdipSetStringFormatFlags(fmt, StringFormatFlagsNoWrap);
            GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
            GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
            if right {
                GdipSetStringFormatAlign(fmt, StringAlignmentFar);
            }
            GdipDrawString(self.g, w.as_ptr(), w.len() as i32, font.font, &area, fmt, brush.raw());
            GdipDeleteStringFormat(fmt);
        }
    }

    fn text_width(&self, s: &str, size: f32) -> f32 {
        let font = Font::new(self.font, size, false);
        let w: Vec<u16> = s.encode_utf16().collect();
        let layout = RectF { X: 0.0, Y: 0.0, Width: 0.0, Height: 0.0 };
        unsafe {
            let mut out: RectF = zeroed();
            GdipMeasureString(self.g, w.as_ptr(), w.len() as i32, font.font, &layout, null(),
                              &mut out, null_mut(), null_mut());
            out.Width
        }
    }

    /// Значки рисуются линиями, чтобы не зависеть от шрифтов; поле 20 x 20.
    fn icon(&self, kind: i32, x: f32, y: f32, color: u32) {
        let p = Pen::new(color, 1.7);
        unsafe {
            GdipSetPenStartCap(p.0, LineCapRound);
            GdipSetPenEndCap(p.0, LineCapRound);
            GdipSetPenLineJoin(p.0, LineJoinRound);
        }
        let l = |a: f32, b: f32, c: f32, d: f32| self.draw_line(&p, x + a, y + b, x + c, y + d);
        let r = |a: f32, b: f32, w: f32, h: f32| self.draw_rect(&p, x + a, y + b, w, h);
        let at = |v: &[(f32, f32)]| v.iter().map(|&(a, b)| pt(x + a, y + b)).collect::<Vec<_>>();
        match kind {
            0 => { r(2., 3., 16., 11.); l(7., 18., 13., 18.); l(10., 14., 10., 18.); } // монитор
            1 | 3 => { // щит
                self.polygon(&p, &at(&[(10., 1.), (17., 4.), (16., 13.), (10., 19.), (4., 13.), (3., 4.)]));
                if kind == 1 {
                    l(7., 10., 9., 12.);
                    l(9., 12., 13., 7.);
                } else {
                    l(10., 6., 10., 11.);
                    l(10., 14., 10., 14.5);
                }
            }
            2 => { // чашка
                r(3., 9., 11., 9.);
                self.draw_arc(&p, rect(x + 11., y + 10., 7., 6.), -90., 180.);
                l(6., 2., 6., 6.);
                l(10., 1., 10., 6.);
            }
            5 => { // папка
                self.polygon(&p, &at(&[(2., 4.), (8., 4.), (10., 7.), (18., 7.), (18., 16.), (2., 16.)]));
            }
            6 => { // обновить
                self.draw_arc(&p, rect(x + 3., y + 3., 14., 14.), 20., 300.);
                l(17., 3., 16., 8.);
                l(16., 8., 11., 7.);
            }
            7 => { r(7., 7., 10., 11.); l(4., 13., 3., 13.); l(3., 13., 3., 2.); l(3., 2., 13., 2.); l(13., 2., 13., 4.); } // копировать
            8 => { // сохранить
                l(10., 2., 10., 12.); l(6., 8., 10., 12.); l(14., 8., 10., 12.);
                l(3., 14., 3., 18.); l(3., 18., 17., 18.); l(17., 18., 17., 14.);
            }
            9 => { // внимание
                self.polygon(&p, &at(&[(10., 2.), (19., 17.), (1., 17.)]));
                l(10., 8., 10., 12.);
                l(10., 14.5, 10., 15.);
            }
            _ => {}
        }
    }
}

const ROW_H: f32 = 27.0;

/// Высота всей области карточек (в логических пикселях).
pub fn layout_height(app: &App) -> f32 {
    let mut h = 8.0;
    for row in app.data.cards.chunks_exact(3) {
        let most = row.iter().map(|c| c.rows.len()).max().unwrap_or(0);
        h += 72.0 + most as f32 * ROW_H + 12.0 + 14.0;
    }
    if !app.data.cards.is_empty() {
        h += 56.0 + app.data.warnings.len().max(1) as f32 * ROW_H + 6.0;
    }
    h + 20.0
}

/// Кнопка с сообщением: красная мигает, зелёная подтверждает.
fn draw_flash(c: &Canvas, app: &App, id: i32, r: Rect) -> bool {
    let Some(flash) = app.flash.as_ref().filter(|f| f.id == id) else { return false };
    let t = unsafe { GetTickCount64() } - flash.start;
    let pulse = 0.5 + 0.5 * (t as f32 / 130.0).sin();
    if flash.error {
        c.panel(r, argb((70.0 + 70.0 * pulse) as u8, 230, 70, 85),
                argb((90.0 + 90.0 * pulse) as u8, 240, 100, 110), 9.0);
    } else {
        c.panel(r, argb(90, 70, 190, 130), argb(180, 120, 222, 168), 9.0);
    }
    true
}

fn draw_cards(c: &Canvas, app: &mut App, width: f32) {
    let (pad, gap, head_h) = (20.0, 14.0, 72.0);
    let cw = (width - pad * 2.0 - gap * 2.0) / 3.0;
    let mut y = 8.0;
    let mut copy = [Rect::default(); 4];
    if app.data.cards.is_empty() {
        c.text("Collecting information...", rect(pad, 30.0, 400.0, 30.0), 15.0, DIM, false, false);
        app.copy_rect = copy;
        return;
    }
    // ряд из трёх карточек одной высоты
    for (row_index, row) in app.data.cards.chunks_exact(3).enumerate() {
        let most = row.iter().map(|c| c.rows.len()).max().unwrap_or(0);
        let h = head_h + most as f32 * ROW_H + 12.0;
        for (k, card) in row.iter().enumerate() {
            let index = row_index * 3 + k;
            let x = pad + k as f32 * (cw + gap);
            c.panel(rect(x, y, cw, h), CARD, EDGE, 14.0);
            c.panel(rect(x + 16.0, y + 16.0, 40.0, 40.0), alpha(card.color, 38), 0, 10.0);
            c.icon(card.icon, x + 26.0, y + 26.0, card.color);
            c.text(&card.title, rect(x + 66.0, y + 15.0, cw - 78.0, 22.0), 16.0, WHITE, true, false);
            c.text(&card.subtitle, rect(x + 66.0, y + 37.0, cw - 78.0, 20.0), 12.5, DIM, false, false);
            let mut ry = y + head_h;
            for r in &card.rows {
                let lw = (c.text_width(&r.name, 13.0) + 4.0).min((cw - 32.0) * 0.55);
                c.text(&r.name, rect(x + 16.0, ry, lw, ROW_H), 13.0, DIM, false, false);
                let mut used = lw;
                let kind = match r.name.as_str() {
                    "Log files" if index >= 4 => Some(0),
                    "Crash reports" if index >= 4 => Some(1),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let n = (index - 4) * 2 + kind;
                    let id = 30 + n as i32;
                    let b = rect(x + 22.0 + lw, ry + 2.0, 84.0, ROW_H - 4.0);
                    copy[n] = b;
                    let hovered = app.hover == id;
                    if !draw_flash(c, app, id, b) {
                        c.panel(b, if hovered { 0xFF703E7A } else { 0xFF302E38 }, EDGE, 7.0);
                    }
                    c.icon(7, b.x + 5.0, ry + 3.5, if hovered { WHITE } else { ACCENT });
                    let label = app.flash.as_ref().filter(|f| f.id == id).map_or("Copy .txt", |f| f.text);
                    c.text(label, rect(b.x + 26.0, ry + 2.0, 58.0, ROW_H - 4.0), 11.5, WHITE, false, false);
                    used = lw + 6.0 + 84.0;
                }
                let color = match r.state {
                    State::Good => GREEN,
                    State::Warn => AMBER,
                    State::Info => WHITE,
                };
                c.text(&r.value, rect(x + 24.0 + used, ry, cw - 40.0 - used, ROW_H), 13.0, color, false, true);
                ry += ROW_H;
            }
        }
        y += h + gap;
    }
    app.copy_rect = copy;

    let warnings = &app.data.warnings;
    let wh = 56.0 + warnings.len().max(1) as f32 * ROW_H + 6.0;
    let mark = if warnings.is_empty() { GREEN } else { AMBER };
    let full = width - pad * 2.0 - 32.0;
    c.panel(rect(pad, y, width - pad * 2.0, wh), CARD, alpha(mark, 150), 14.0);
    c.icon(9, pad + 16.0, y + 17.0, mark);
    c.text("Warnings", rect(pad + 46.0, y + 15.0, 300.0, 24.0), 16.0, WHITE, true, false);
    let mut wy = y + 50.0;
    if warnings.is_empty() {
        c.text("Everything is in place, no problems found", rect(pad + 16.0, wy, full, ROW_H), 13.5, DIM, false, false);
    }
    for w in warnings {
        c.text(&format!("•  {w}"), rect(pad + 16.0, wy, full, ROW_H), 13.5, WHITE, false, false);
        wy += ROW_H;
    }
}

fn draw_header(c: &Canvas, app: &mut App, width: f32) {
    let pad = 20.0;
    c.panel(rect(pad, 14.0, 36.0, 36.0), argb(50, 190, 110, 196), 0, 10.0);
    c.icon(1, pad + 8.0, 22.0, ACCENT);
    let title = "Inside your computer";
    let tw = c.text_width(title, 18.0) + 30.0;
    c.text(title, rect(pad + 46.0, 14.0, tw, 36.0), 18.0, WHITE, true, false);
    let gh = rect(pad + 58.0 + tw, 17.0, 92.0, 30.0);
    app.github_rect = gh;
    c.panel(gh, if app.hover == 10 { 0xFF443E50 } else { CARD }, EDGE, 9.0);
    if !app.github_image.is_null() {
        unsafe { GdipDrawImageRect(c.g, app.github_image, gh.x + 9.0, 23.0, 18.0, 18.0) };
    } else {
        // нейтральный значок кода
        let p = Pen::new(WHITE, 1.6);
        let x = gh.x + 9.0;
        c.lines(&p, &[pt(x + 6.0, 27.0), pt(x + 1.0, 32.0), pt(x + 6.0, 37.0)]);
        c.lines(&p, &[pt(x + 12.0, 27.0), pt(x + 17.0, 32.0), pt(x + 12.0, 37.0)]);
    }
    c.text("GitHub", rect(gh.x + 33.0, 17.0, 58.0, 30.0), 13.0, WHITE, false, false);

    for i in 0..3 {
        // свернуть, развернуть, закрыть
        let x = width - 16.0 - (3 - i) as f32 * 34.0;
        app.control_rect[i] = rect(x, 17.0, 28.0, 28.0);
        let hovered = app.hover == 20 + i as i32;
        if hovered {
            let fill = if i == 2 { argb(120, 225, 90, 100) } else { argb(40, 255, 255, 255) };
            c.fill_ellipse(fill, app.control_rect[i]);
        }
        let p = Pen::new(if hovered { WHITE } else { DIM }, 1.4);
        match i {
            0 => c.draw_line(&p, x + 9.0, 35.0, x + 19.0, 35.0),
            1 if app.maximized => {
                c.draw_rect(&p, x + 9.0, 29.0, 8.0, 8.0);
                c.draw_line(&p, x + 12.0, 26.0, x + 20.0, 26.0);
                c.draw_line(&p, x + 20.0, 26.0, x + 20.0, 34.0);
            }
            1 => c.draw_rect(&p, x + 9.0, 26.0, 10.0, 10.0),
            _ => {
                c.draw_line(&p, x + 9.0, 26.0, x + 19.0, 36.0);
                c.draw_line(&p, x + 19.0, 26.0, x + 9.0, 36.0);
            }
        }
    }
    if !app.notice.is_empty() {
        let w = (app.control_rect[0].x - gh.x - 112.0).max(0.0);
        c.text(&app.notice, rect(gh.x + 104.0, 17.0, w, 30.0), 12.0, DIM, false, false);
    }

    let mut widths = [112.0f32, 100.0, 100.0, 96.0, 90.0, 150.0];
    if let Some(f) = &app.flash {
        if (0..6).contains(&f.id) {
            widths[f.id as usize] = 186.0;
        }
    }
    let dock: f32 = 12.0 + widths.iter().map(|w| w + 4.0).sum::<f32>();
    let mut x = (width - dock) / 2.0;
    c.panel(rect(x, 66.0, dock, 46.0), CARD, EDGE, 16.0);
    x += 8.0;
    for i in 0..6 {
        let b = rect(x, 72.0, widths[i], 34.0);
        app.button_rect[i] = b;
        let on = app.hover == i as i32;
        let red = draw_flash(c, app, i as i32, b);
        if !red && on {
            c.panel(b, 0xFF703E7A, 0, 10.0);
        }
        let tint = if red { argb(255, 255, 140, 150) } else if on { WHITE } else { ACCENT };
        c.icon(if red { 9 } else { BUTTON_ICONS[i] }, x + 11.0, 79.0, tint);
        let label = match &app.flash {
            Some(f) if red => f.text,
            _ => BUTTONS[i],
        };
        c.text(label, rect(x + 37.0, 72.0, widths[i] - 38.0, 34.0), 13.5, WHITE, false, false);
        x += widths[i] + 4.0;
    }
}

// ---------- готовые картинки в памяти: прокрутка только копирует их ----------
pub struct Surface { dc: HDC, bmp: HBITMAP, old: HGDIOBJ, w: i32, h: i32 }

impl Default for Surface {
    fn default() -> Self {
        Surface { dc: null_mut(), bmp: null_mut(), old: null_mut(), w: 0, h: 0 }
    }
}

impl Surface {
    /// true, если картинку пришлось создать заново.
    fn resize(&mut self, width: i32, height: i32) -> bool {
        if width == self.w && height == self.h && !self.dc.is_null() {
            return false;
        }
        self.release();
        unsafe {
            let mut bi: BITMAPINFO = zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = width;
            bi.bmiHeader.biHeight = -height;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            self.dc = CreateCompatibleDC(null_mut());
            self.bmp = CreateDIBSection(self.dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if !self.bmp.is_null() {
                self.old = SelectObject(self.dc, self.bmp);
            }
        }
        self.w = width;
        self.h = height;
        true
    }
    fn release(&mut self) {
        unsafe {
            if !self.dc.is_null() && !self.old.is_null() {
                SelectObject(self.dc, self.old);
            }
            if !self.bmp.is_null() {
                DeleteObject(self.bmp);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
        self.dc = null_mut();
        self.bmp = null_mut();
        self.old = null_mut();
        self.w = 0;
        self.h = 0;
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn render(app: &mut App, dc: HDC, width: i32, height: i32) {
    let w = width as f32 / app.scale;
    app.content_h = layout_height(app) as i32;
    let head = (HEAD * app.scale) as i32;
    let page_h = ((app.content_h as f32 * app.scale) as i32).max(height - head);
    if app.page.resize(width, page_h.max(1)) || app.content_dirty {
        let canvas = Canvas::new(app.page.dc, app.scale, app.font);
        unsafe { GdipGraphicsClear(canvas.g, BACK) };
        draw_cards(&canvas, app, w);
        app.content_dirty = false;
    }
    app.frame.resize(width, height);
    let offset = (app.scroll_pos * app.scale) as i32;
    unsafe { BitBlt(app.frame.dc, 0, head, width, height - head, app.page.dc, 0, offset, SRCCOPY) };
    {
        let canvas = Canvas::new(app.frame.dc, app.scale, app.font);
        canvas.fill_rect(BACK, rect(0.0, 0.0, w, HEAD));
        draw_header(&canvas, app, w);
    }
    unsafe { BitBlt(dc, 0, 0, width, height, app.frame.dc, 0, 0, SRCCOPY) };
}
