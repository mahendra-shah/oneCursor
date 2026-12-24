//! Drawing for the oneCursor window: Direct2D shapes and DirectWrite text on a
//! window, in device-independent pixels (1/96 inch, like the Mac's points), so the
//! window looks the same at any display scale. Colour emoji draw in colour.

// Drawing calls take position, style and colour separately, like the Mac helpers.
#![allow(clippy::too_many_arguments)]

use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{HSTRING, Interface, w};
use windows_numerics::Vector2;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl R {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn r(&self) -> f32 {
        self.x + self.w
    }
    pub fn b(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.r() && y >= self.y && y < self.b()
    }
    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.r(), bottom: self.b() }
    }
}

/// The smallest window the pages are laid out for, in drawing units.
pub const MIN_W: f32 = 780.0;
pub const MIN_H: f32 = 520.0;

static ZOOM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100);

/// Make everything in the window larger (1.0 = normal): the user's text size.
pub fn set_zoom(z: f32) {
    ZOOM.store((z.clamp(1.0, 2.5) * 100.0).round() as u32, std::sync::atomic::Ordering::Relaxed);
}

pub fn zoom() -> f32 {
    ZOOM.load(std::sync::atomic::Ordering::Relaxed) as f32 / 100.0
}

/// The app's name as people see it. Builds for a store where "oneCursor" is taken set
/// `ONECURSOR_APP_NAME`; every text shown passes through [`brand`].
pub const APP_NAME: &str = match option_env!("ONECURSOR_APP_NAME") {
    Some(n) => n,
    None => "oneCursor",
};

/// The version as people see it (a store package has its own numbering).
pub const APP_VERSION: &str = match option_env!("ONECURSOR_APP_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

pub fn brand(s: &str) -> std::borrow::Cow<'_, str> {
    if APP_NAME == "oneCursor" || !s.contains("oneCursor") { s.into() } else { s.replace("oneCursor", APP_NAME).into() }
}

/// Font styles used by the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Face {
    Sans,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub face: Face,
    pub size: f32,
    /// 400 regular, 500 medium, 600 semibold, 700 bold.
    pub weight: u16,
}

pub const fn sans(size: f32, weight: u16) -> Font {
    Font { face: Face::Sans, size, weight }
}

pub const fn mono(size: f32, weight: u16) -> Font {
    Font { face: Face::Mono, size, weight }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

fn color(hex: u32, a: f32) -> D2D1_COLOR_F {
    let c = |s: u32| ((hex >> s) & 0xff) as f32 / 255.0;
    D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a }
}

fn metrics(l: &IDWriteTextLayout) -> Option<DWRITE_TEXT_METRICS> {
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe { l.GetMetrics(&mut m).ok()? };
    Some(m)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

struct Shared {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    sans_family: HSTRING,
    mono_family: HSTRING,
    formats: RefCell<HashMap<(Face, u32, u16), IDWriteTextFormat>>,
    /// Measured widths (pages measure the same words over and over while wrapping).
    widths: RefCell<HashMap<(String, Face, u32, u16), f32>>,
}

thread_local! {
    static SHARED: RefCell<Option<std::rc::Rc<Shared>>> = const { RefCell::new(None) };
}

fn shared() -> windows::core::Result<std::rc::Rc<Shared>> {
    if let Some(s) = SHARED.with(|s| s.borrow().clone()) {
        return Ok(s);
    }
    let d2d: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
    let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
    // Windows 11 has the newer families; Windows 10 the older ones (a family that is
    // missing would silently become some unrelated font).
    let pick = |families: [&str; 2]| unsafe {
        let mut col = None;
        let _ = dw.GetSystemFontCollection(&mut col, false);
        let (mut idx, mut found) = (0u32, windows::core::BOOL(0));
        if let Some(c) = col {
            let _ = c.FindFamilyName(&HSTRING::from(families[0]), &mut idx, &mut found);
        }
        HSTRING::from(families[if found.as_bool() { 0 } else { 1 }])
    };
    let sans_family = pick(["Segoe UI Variable Text", "Segoe UI"]);
    let mono_family = pick(["Cascadia Mono", "Consolas"]);
    let s = std::rc::Rc::new(Shared { d2d, dw, sans_family, mono_family, formats: RefCell::new(HashMap::new()), widths: RefCell::new(HashMap::new()) });
    SHARED.with(|c| *c.borrow_mut() = Some(s.clone()));
    Ok(s)
}

impl Shared {
    fn format(&self, f: Font) -> windows::core::Result<IDWriteTextFormat> {
        let key = (f.face, (f.size * 4.0) as u32, f.weight);
        if let Some(t) = self.formats.borrow().get(&key) {
            return Ok(t.clone());
        }
        let family = match f.face {
            Face::Sans => self.sans_family.clone(),
            Face::Mono => self.mono_family.clone(),
        };
        let t = unsafe {
            let t = self.dw.CreateTextFormat(
                &family,
                None,
                DWRITE_FONT_WEIGHT(f.weight as i32),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                f.size,
                w!("en-us"),
            )?;
            t.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            t
        };
        self.formats.borrow_mut().insert(key, t.clone());
        Ok(t)
    }
}

/// A window's drawing surface.
pub struct Gfx {
    hwnd: HWND,
    shared: std::rc::Rc<Shared>,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    dash: Option<ID2D1StrokeStyle>,
    pub scale: f32,
    /// Let the graphics card draw (moving pictures) rather than the processor.
    gpu: bool,
    picture: Option<(ID2D1Bitmap, u32, u32)>,
    /// Text drawn in this picture, for screen readers (`None`: nobody is listening).
    said: RefCell<Option<Vec<Said>>>,
    quiet: std::cell::Cell<bool>,
}

struct Said {
    r: R,
    text: String,
    x: f32,
    size: f32,
}

impl Gfx {
    pub fn new(hwnd: HWND) -> windows::core::Result<Self> {
        Ok(Gfx { hwnd, shared: shared()?, rt: None, brush: None, dash: None, scale: 1.0, gpu: crate::system::dev_env("ONECURSOR_GPU").is_some(), picture: None, said: RefCell::new(None), quiet: std::cell::Cell::new(false) })
    }

    /// For a window that shows video.
    pub fn for_video(hwnd: HWND) -> windows::core::Result<Self> {
        Ok(Gfx { gpu: true, ..Self::new(hwnd)? })
    }

    /// The next picture to show: BGRA, `w * 4` bytes a row. False: it must be given
    /// again (the drawing surface was lost).
    pub fn set_picture(&mut self, w: u32, h: u32, px: &[u8]) -> bool {
        if self.ensure().is_err() || w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
            return false;
        }
        let Some(rt) = &self.rt else { return false };
        unsafe {
            if !self.picture.as_ref().is_some_and(|(_, a, b)| (*a, *b) == (w, h)) {
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                self.picture = rt.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props).ok().map(|b| (b, w, h));
            }
            self.picture.as_ref().is_some_and(|(b, _, _)| b.CopyFromMemory(None, px.as_ptr() as _, w * 4).is_ok())
        }
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    pub fn forget_picture(&mut self) {
        self.picture = None;
    }

    pub fn draw_picture(&self, r: R) {
        if let (Some(rt), Some((b, _, _))) = (&self.rt, &self.picture) {
            unsafe { rt.DrawBitmap(b, Some(&r.d2d()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
        }
    }

    /// Start a fresh list of the words drawn (or keep none).
    pub fn listen(&self, on: bool) {
        *self.said.borrow_mut() = on.then(Vec::new);
    }

    /// Words drawn from here on are decoration.
    pub fn quiet(&self, on: bool) {
        self.quiet.set(on);
    }

    /// The words drawn, lines of one paragraph joined.
    pub fn said(&self) -> Vec<(R, String)> {
        self.said.borrow().as_ref().map(|v| v.iter().map(|s| (s.r, s.text.clone())).collect()).unwrap_or_default()
    }

    fn say(&self, s: &str, x: f32, y: f32, f: Font, max_w: f32) {
        if self.quiet.get() {
            return;
        }
        if let Some(v) = self.said.borrow_mut().as_mut() {
            let h = f.size * 1.45;
            if let Some(l) = v.last_mut().filter(|l| l.x == x && l.size == f.size && (0.0..h * 0.5).contains(&(y - l.r.b()))) {
                l.text = format!("{} {}", l.text, brand(s));
                l.r.h = y + h - l.r.y;
                return;
            }
            v.push(Said { r: R::new(x, y, max_w, h), text: brand(s).into_owned(), x, size: f.size });
        }
    }

    fn pixel_size(&self) -> D2D_SIZE_U {
        let mut rc = Default::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        D2D_SIZE_U { width: (rc.right - rc.left).max(1) as u32, height: (rc.bottom - rc.top).max(1) as u32 }
    }

    /// Size in DIPs.
    pub fn size(&self) -> (f32, f32) {
        let p = self.pixel_size();
        (p.width as f32 / self.scale, p.height as f32 / self.scale)
    }

    /// Pixels per drawing unit: the display's scale times the user's text size, as far
    /// as the window has room for it.
    fn measure(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0;
        let p = self.pixel_size();
        let room = (p.width as f32 / MIN_W).min(p.height as f32 / MIN_H).max(dpi);
        self.scale = (dpi * zoom()).min(room);
    }

    fn ensure(&mut self) -> windows::core::Result<()> {
        self.measure();
        if self.rt.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: if self.gpu { D2D1_RENDER_TARGET_TYPE_DEFAULT } else { D2D1_RENDER_TARGET_TYPE_SOFTWARE },
                pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd: self.hwnd, pixelSize: self.pixel_size(), presentOptions: D2D1_PRESENT_OPTIONS_NONE };
            let rt = unsafe { self.shared.d2d.CreateHwndRenderTarget(&props, &hprops)? };
            unsafe { rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
            self.brush = Some(unsafe { rt.CreateSolidColorBrush(&color(0, 1.0), None)? });
            let sp = D2D1_STROKE_STYLE_PROPERTIES { dashStyle: D2D1_DASH_STYLE_CUSTOM, ..Default::default() };
            self.dash = unsafe { self.shared.d2d.CreateStrokeStyle(&sp, Some(&[3.0, 3.0])).ok() };
            self.rt = Some(rt);
        }
        if let Some(rt) = &self.rt {
            unsafe {
                rt.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            }
        }
        Ok(())
    }

    /// The window changed size.
    pub fn resize(&mut self) {
        self.measure();
        let s = self.pixel_size();
        if let Some(rt) = &self.rt {
            unsafe {
                let _ = rt.Resize(&s);
            }
        }
    }

    /// Drop the GPU surface (window hidden: give the memory back).
    pub fn release(&mut self) {
        self.rt = None;
        self.brush = None;
        self.picture = None;
    }

    pub fn begin(&mut self) -> bool {
        if self.ensure().is_err() {
            return false;
        }
        if let Some(rt) = &self.rt {
            unsafe {
                rt.BeginDraw();
                rt.SetTransform(&windows_numerics::Matrix3x2::identity());
            }
            true
        } else {
            false
        }
    }

    /// False: the picture was lost (driver update, sleep); paint again.
    pub fn end(&mut self) -> bool {
        if let Some(rt) = &self.rt {
            let r = unsafe { rt.EndDraw(None, None) };
            if r.is_err() {
                self.release();
                return false;
            }
        }
        true
    }

    /// The brush in theme colour `c`, for a filled shape.
    fn b(&self, c: u32, a: f32) -> Option<(&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush)> {
        self.brush_in(crate::paint::themed(c, false, a), a)
    }

    /// The same for text, lines and outlines.
    fn ink(&self, c: u32, a: f32) -> Option<(&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush)> {
        self.brush_in(crate::paint::themed(c, true, a), a)
    }

    fn brush_in(&self, c: u32, a: f32) -> Option<(&ID2D1HwndRenderTarget, &ID2D1SolidColorBrush)> {
        let (rt, b) = (self.rt.as_ref()?, self.brush.as_ref()?);
        unsafe { b.SetColor(&color(c, a)) };
        Some((rt, b))
    }

    pub fn clear(&self, c: u32) {
        if let Some(rt) = &self.rt {
            unsafe { rt.Clear(Some(&color(crate::paint::themed(c, false, 1.0), 1.0))) };
        }
    }

    pub fn fill(&self, r: R, c: u32, a: f32) {
        if let Some((rt, b)) = self.b(c, a) {
            unsafe { rt.FillRectangle(&r.d2d(), b) };
        }
    }

    pub fn round(&self, r: R, rad: f32, c: u32, a: f32) {
        if let Some((rt, b)) = self.b(c, a) {
            let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad };
            unsafe { rt.FillRoundedRectangle(&rr, b) };
        }
    }

    pub fn round_stroke(&self, r: R, rad: f32, c: u32, a: f32, w: f32) {
        if let Some((rt, b)) = self.ink(c, a) {
            let half = w / 2.0;
            let rr = D2D1_ROUNDED_RECT { rect: r.inset(half, half).d2d(), radiusX: rad, radiusY: rad };
            unsafe { rt.DrawRoundedRectangle(&rr, b, w, None) };
        }
    }

    pub fn round_dashed(&self, r: R, rad: f32, c: u32, a: f32, w: f32) {
        if let Some((rt, b)) = self.ink(c, a) {
            let half = w / 2.0;
            let rr = D2D1_ROUNDED_RECT { rect: r.inset(half, half).d2d(), radiusX: rad, radiusY: rad };
            unsafe { rt.DrawRoundedRectangle(&rr, b, w, self.dash.as_ref()) };
        }
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, c: u32, a: f32, w: f32) {
        if let Some((rt, b)) = self.ink(c, a) {
            unsafe { rt.DrawLine(Vector2 { X: x0, Y: y0 }, Vector2 { X: x1, Y: y1 }, b, w, None) };
        }
    }

    pub fn dashed_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, c: u32, a: f32, w: f32) {
        if let Some((rt, b)) = self.ink(c, a) {
            unsafe { rt.DrawLine(Vector2 { X: x0, Y: y0 }, Vector2 { X: x1, Y: y1 }, b, w, self.dash.as_ref()) };
        }
    }

    pub fn circle(&self, cx: f32, cy: f32, rad: f32, c: u32, a: f32) {
        if let Some((rt, b)) = self.b(c, a) {
            let e = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: rad, radiusY: rad };
            unsafe { rt.FillEllipse(&e, b) };
        }
    }

    pub fn circle_stroke(&self, cx: f32, cy: f32, rad: f32, c: u32, a: f32, w: f32) {
        if let Some((rt, b)) = self.ink(c, a) {
            let e = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: rad, radiusY: rad };
            unsafe { rt.DrawEllipse(&e, b, w, None) };
        }
    }

    /// A closed polygon, filled and/or stroked.
    pub fn polygon(&self, pts: &[(f32, f32)], fill: Option<(u32, f32)>, stroke: Option<(u32, f32, f32)>) {
        let Some(rt) = &self.rt else { return };
        let Ok(g) = (unsafe { self.shared.d2d.CreatePathGeometry() }) else { return };
        unsafe {
            let Ok(sink) = g.Open() else { return };
            if let Some(&(x, y)) = pts.first() {
                sink.BeginFigure(Vector2 { X: x, Y: y }, D2D1_FIGURE_BEGIN_FILLED);
                for &(x, y) in &pts[1..] {
                    sink.AddLine(Vector2 { X: x, Y: y });
                }
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            let _ = sink.Close();
        }
        if let Some((c, a)) = fill
            && let Some((_, b)) = self.b(c, a)
        {
            unsafe { rt.FillGeometry(&g, b, None) };
        }
        if let Some((c, a, w)) = stroke
            && let Some((_, b)) = self.ink(c, a)
        {
            unsafe { rt.DrawGeometry(&g, b, w, None) };
        }
    }

    pub fn clip(&self, r: R) {
        if let Some(rt) = &self.rt {
            unsafe { rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED) };
        }
    }

    pub fn unclip(&self) {
        if let Some(rt) = &self.rt {
            unsafe { rt.PopAxisAlignedClip() };
        }
    }

    fn layout(&self, s: &str, f: Font, max_w: f32) -> Option<IDWriteTextLayout> {
        let fmt = self.shared.format(f).ok()?;
        let t = wide(&brand(s));
        unsafe { self.shared.dw.CreateTextLayout(&t, &fmt, max_w.max(1.0), 10_000.0).ok() }
    }

    /// Width of `s` in `f`.
    pub fn text_w(&self, s: &str, f: Font) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        let key = (s.to_string(), f.face, (f.size * 4.0) as u32, f.weight);
        if let Some(w) = self.shared.widths.borrow().get(&key) {
            return *w;
        }
        let w = self.layout(s, f, 100_000.0).and_then(|l| metrics(&l)).map_or(0.0, |m| m.widthIncludingTrailingWhitespace);
        let mut cache = self.shared.widths.borrow_mut();
        if cache.len() > 20_000 {
            cache.clear();
        }
        cache.insert(key, w);
        w
    }

    /// One line of text with its top-left at (x, y), trimmed with "…" to `max_w`.
    /// Returns the width drawn.
    pub fn text(&self, s: &str, x: f32, y: f32, f: Font, c: u32, a: f32, max_w: f32) -> f32 {
        self.text_aligned(s, x, y, f, c, a, max_w, Align::Left)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn text_aligned(&self, s: &str, x: f32, y: f32, f: Font, c: u32, a: f32, max_w: f32, align: Align) -> f32 {
        if s.is_empty() || max_w <= 1.0 {
            return 0.0;
        }
        self.say(s, x, y, f, max_w);
        let Some(l) = self.layout(s, f, max_w) else { return 0.0 };
        unsafe {
            let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            if let Ok(fmt) = self.shared.format(f)
                && let Ok(sign) = self.shared.dw.CreateEllipsisTrimmingSign(&fmt)
            {
                let _ = l.SetTrimming(&trim, &sign);
            }
            let _ = l.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
        }
        let wdt = metrics(&l).map_or(0.0, |m| m.width);
        if let Some((rt, b)) = self.ink(c, a) {
            unsafe { rt.DrawTextLayout(Vector2 { X: x, Y: y }, &l, b, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP) };
        }
        wdt
    }

    /// Wrap `s` to `w`; returns the lines (paragraphs split on '\n').
    pub fn wrap(&self, s: &str, f: Font, w: f32) -> Vec<String> {
        let s = &*brand(s);
        let mut lines = Vec::new();
        for para in s.split('\n') {
            let mut cur = String::new();
            for word in para.split(' ') {
                let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
                if self.text_w(&cand, f) > w && !cur.is_empty() {
                    lines.push(std::mem::replace(&mut cur, word.to_string()));
                } else {
                    cur = cand;
                }
            }
            lines.push(cur);
        }
        lines
    }

    #[allow(dead_code)]
    fn cast(&self) -> Option<ID2D1RenderTarget> {
        self.rt.as_ref().and_then(|r| r.cast().ok())
    }
}
