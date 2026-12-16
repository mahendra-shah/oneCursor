//! The oneCursor window (Windows): the same window as on the Mac, in the
//! "Instrument" design. A sidebar (pages and a live status card), a header, and
//! either the Arrange canvas with its inspector or a settings page.
//!
//! Like the Mac's, it knows nothing about devices: it draws a [`Model`] and
//! reports [`Event`]s. Everything is custom-drawn with Direct2D except text boxes,
//! which are real edit controls placed over their drawn frames. Closing the window
//! destroys it and frees its memory; oneCursor stays in the tray.

use crate::arrange::{Event, Meter, Model, Page};
use crate::canvas::{Canvas, Outcome, STATUS};
use crate::gfx::{Align, Gfx, R, mono, sans};
use crate::paint::*;
use crate::sheet::{self, Block, Ctl, Hit, HitKind};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, w};

type Emit = Rc<dyn Fn(Event)>;

const SIDEBAR: f32 = 220.0;
const SIDEBAR_COMPACT: f32 = 64.0;
const COMPACT_BELOW: f32 = 1000.0;
const HEADER: f32 = 74.0;
const INSPECTOR: f32 = 310.0;
const INSPECTOR_COMPACT: f32 = 290.0;
const PAGE_W: f32 = 860.0;
const NAV_TOP: f32 = 86.0;
const NAV_H: f32 = 36.0;
const TIMER_GLIDE: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

struct Edit {
    hwnd: HWND,
    tag: u32,
    /// What the edit shows (last typed or set).
    text: String,
}

struct Prompt {
    title: String,
    message: String,
    ok: String,
    tag: u32,
    edit: HWND,
}

/// Where a target lives, for scrolling and clipping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Area {
    Header,
    Inspector,
    Page,
    Prompt,
}

struct Win {
    hwnd: HWND,
    gfx: Gfx,
    page: Page,
    inspector: Vec<Block>,
    page_blocks: Vec<Block>,
    header: Vec<Ctl>,
    meter: Meter,
    canvas: Canvas,
    hits: Vec<(Area, R, Hit)>,
    press: Option<usize>,
    slider: Option<(u32, R, usize, usize)>,
    canvas_down: bool,
    scroll_page: f32,
    scroll_insp: f32,
    max_page: f32,
    max_insp: f32,
    edits: Vec<Edit>,
    prompt: Option<Prompt>,
    hover_meter: bool,
    hover_nav: Option<Page>,
    tracking: bool,
}

thread_local! {
    static STATE: RefCell<Option<Win>> = const { RefCell::new(None) };
    static EMIT: RefCell<Option<Emit>> = const { RefCell::new(None) };
    static EDIT_FONT: Cell<HFONT> = const { Cell::new(HFONT(std::ptr::null_mut())) };
    static EDIT_BRUSH: Cell<HBRUSH> = const { Cell::new(HBRUSH(std::ptr::null_mut())) };
    static SETTING_TEXT: Cell<bool> = const { Cell::new(false) };
}

fn emit(e: Event) {
    if let Some(f) = EMIT.with(|f| f.borrow().clone()) {
        f(e);
    }
}

fn bgr(c: u32) -> COLORREF {
    COLORREF(((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff))
}

/// Where the window's events go (set once, before `show`).
pub fn set_handler(f: impl Fn(Event) + 'static) {
    EMIT.with(|e| *e.borrow_mut() = Some(Rc::new(f)));
}

pub fn is_open() -> bool {
    STATE.with(|w| w.borrow().is_some())
}

fn hwnd() -> Option<HWND> {
    STATE.with(|w| w.borrow().as_ref().map(|w| w.hwnd))
}

/// Open the window (or bring it forward), on `page` if given.
pub fn show(page: Option<Page>) {
    if hwnd().is_none() {
        create();
    }
    let Some(h) = hwnd() else { return };
    if let Some(p) = page {
        with(|w| w.page = p);
    }
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        } else {
            let _ = ShowWindow(h, SW_SHOW);
        }
        let _ = SetForegroundWindow(h);
    }
    invalidate();
}

/// Show what the app sends.
pub fn update(m: Model) {
    let changed_page = with(|w| {
        let changed = w.page != m.page;
        w.page = m.page;
        w.inspector = m.inspector;
        w.page_blocks = m.page_blocks;
        w.header = m.header;
        w.meter = m.meter;
        w.canvas.set(m.tiles, m.selected, m.hidden, m.animate);
        if changed {
            w.scroll_page = 0.0;
        }
        changed
    });
    if changed_page == Some(true) {
        destroy_edits();
    }
    invalidate();
}

fn with<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    STATE.with(|w| w.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn invalidate() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

/// Put the caret in the text box with `tag` and open the Windows emoji panel,
/// which types into it.
pub fn emoji_panel(tag: u32) {
    let edit = with(|w| w.edits.iter().find(|e| e.tag == tag).map(|e| e.hwnd)).flatten();
    let Some(e) = edit else { return };
    unsafe {
        let _ = SetFocus(Some(e));
        let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: crate::capture::OUR_INPUT } },
        };
        let seq = [key(VK_LWIN, false), key(VK_OEM_PERIOD, false), key(VK_OEM_PERIOD, true), key(VK_LWIN, true)];
        SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Save a picture of the window (development aid).
pub fn snapshot(path: &std::path::Path) -> bool {
    match hwnd() {
        Some(h) => {
            unsafe {
                let _ = UpdateWindow(h);
            }
            crate::snapshot::save(h, path)
        }
        None => false,
    }
}

/// Switch page as if its sidebar entry were clicked (development aid).
pub fn click_page(p: Page) {
    with(|w| {
        w.page = p;
        w.scroll_page = 0.0;
    });
    emit(Event::Page(p));
}

/// A message box over the window (or on its own if the window is closed).
pub fn info(title: &str, message: &str) {
    let owner = hwnd();
    unsafe {
        MessageBoxW(owner, &HSTRING::from(message), &HSTRING::from(title), MB_OK | MB_ICONINFORMATION);
    }
}

/// Ask for a line of text in the window; the answer is sent as `Event::Text(tag, …)`.
pub fn prompt(title: &str, message: &str, default: &str, ok: &str, tag: u32) {
    show(None);
    let Some(h) = hwnd() else { return };
    close_prompt();
    let edit = make_edit(h, default);
    with(|w| w.prompt = Some(Prompt { title: title.into(), message: message.into(), ok: ok.into(), tag, edit }));
    unsafe {
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, 0x00B1, /* EM_SETSEL */ Some(WPARAM(0)), Some(LPARAM(-1)));
    }
    invalidate();
}

fn close_prompt() {
    if let Some(p) = with(|w| w.prompt.take()).flatten() {
        unsafe {
            let _ = DestroyWindow(p.edit);
        }
    }
    invalidate();
}

fn finish_prompt(ok: bool) {
    let Some(p) = with(|w| w.prompt.take()).flatten() else { return };
    let text = window_text(p.edit);
    unsafe {
        let _ = DestroyWindow(p.edit);
    }
    if ok && !text.trim().is_empty() {
        emit(Event::Text(p.tag, text.trim().to_string()));
    }
    invalidate();
}

/// Keys the window handles before the focused control: Enter and Esc in the prompt,
/// Enter in a text box (done typing), Ctrl+1…5 for the pages.
pub fn pre_translate(m: &MSG) -> bool {
    if m.message != WM_KEYDOWN {
        return false;
    }
    let Some(main) = hwnd() else { return false };
    let vk = m.wParam.0 as u16;
    let ours = m.hwnd == main || unsafe { GetParent(m.hwnd) }.is_ok_and(|p| p == main);
    if !ours {
        return false;
    }
    let in_prompt = with(|w| w.prompt.as_ref().is_some_and(|p| p.edit == m.hwnd)).unwrap_or(false);
    if in_prompt && (vk == VK_RETURN.0 || vk == VK_ESCAPE.0) {
        finish_prompt(vk == VK_RETURN.0);
        return true;
    }
    if m.hwnd != main && (vk == VK_RETURN.0 || vk == VK_ESCAPE.0) {
        unsafe {
            let _ = SetFocus(Some(main));
        }
        return true;
    }
    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
    if ctrl && (b'1' as u16..=b'5' as u16).contains(&vk) {
        let p = Page::ALL[(vk - b'1' as u16) as usize];
        with(|w| w.page = p);
        emit(Event::Page(p));
        invalidate();
        return true;
    }
    false
}

// ------------------------------------------------------------- creation

fn create() {
    unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let class = w!("oneCursorWindow");
        let icon = crate::tray::icon_from_pixels(32, &crate::tray::mark_pixels(32, crate::tray::Status::Idle));
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: icon,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        // Centred on the main display, about 1240 × 800 (less on a small screen).
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let scale = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as f32 / 96.0;
        let (ww, wh) = ((work.right - work.left) as f32, (work.bottom - work.top) as f32);
        let w = (1240.0 * scale).min(ww * 0.92);
        let h = (800.0 * scale).min(wh * 0.92);
        let x = work.left as f32 + (ww - w) / 2.0;
        let y = work.top as f32 + (wh - h) / 2.0;
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("oneCursor"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x as i32,
            y as i32,
            w as i32,
            h as i32,
            None,
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        // Dark title bar to match the window.
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(20), &on as *const _ as _, 4);
        let caption = bgr(0x111111);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &caption as *const _ as _, 4);
        let small = crate::tray::make_icon(crate::tray::Status::Idle);
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(icon.0 as isize)));
        let Ok(gfx) = Gfx::new(hwnd) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        make_edit_resources(hwnd);
        STATE.with(|w| {
            *w.borrow_mut() = Some(Win {
                hwnd,
                gfx,
                page: Page::Arrange,
                inspector: Vec::new(),
                page_blocks: Vec::new(),
                header: Vec::new(),
                meter: Meter::default(),
                canvas: Canvas::default(),
                hits: Vec::new(),
                press: None,
                slider: None,
                canvas_down: false,
                scroll_page: 0.0,
                scroll_insp: 0.0,
                max_page: 0.0,
                max_insp: 0.0,
                edits: Vec::new(),
                prompt: None,
                hover_meter: false,
                hover_nav: None,
                tracking: false,
            })
        });
        with(|w| w.canvas.set(Vec::new(), None, 0, false));
    }
}

fn make_edit_resources(hwnd: HWND) {
    let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
    unsafe {
        let old = EDIT_FONT.with(|f| f.get());
        if !old.0.is_null() {
            let _ = DeleteObject(old.into());
        }
        let font = CreateFontW(
            -(12.5 * scale).round() as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (FF_DONTCARE.0 | DEFAULT_PITCH.0) as u32,
            w!("Segoe UI"),
        );
        EDIT_FONT.with(|f| f.set(font));
        if EDIT_BRUSH.with(|b| b.get()).0.is_null() {
            EDIT_BRUSH.with(|b| b.set(CreateSolidBrush(bgr(CTL))));
        }
    }
}

fn make_edit(parent: HWND, text: &str) -> HWND {
    unsafe {
        let inst = GetModuleHandleW(None).ok();
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            -3000,
            -3000,
            100,
            20,
            Some(parent),
            None,
            inst.map(|i| i.into()),
            None,
        )
        .unwrap_or_default();
        SendMessageW(h, WM_SETFONT, Some(WPARAM(EDIT_FONT.with(|f| f.get()).0 as usize)), Some(LPARAM(1)));
        h
    }
}

fn window_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn destroy_edits() {
    let edits = with(|w| std::mem::take(&mut w.edits)).unwrap_or_default();
    for e in edits {
        unsafe {
            let _ = DestroyWindow(e.hwnd);
        }
    }
}

// ------------------------------------------------------------- geometry

struct Lay {
    w: f32,
    h: f32,
    side: f32,
    compact: bool,
    insp: f32,
}

impl Win {
    fn lay(&self) -> Lay {
        let (w, h) = self.gfx.size();
        let compact = w < COMPACT_BELOW;
        Lay { w, h, side: if compact { SIDEBAR_COMPACT } else { SIDEBAR }, compact, insp: if compact { INSPECTOR_COMPACT } else { INSPECTOR } }
    }
    fn stage(&self, l: &Lay) -> R {
        R::new(l.side, HEADER, (l.w - l.side - l.insp).max(100.0), (l.h - HEADER - STATUS).max(50.0))
    }
    fn status(&self, l: &Lay) -> R {
        R::new(l.side, l.h - STATUS, (l.w - l.side - l.insp).max(100.0), STATUS)
    }
    fn insp_area(&self, l: &Lay) -> R {
        R::new(l.w - l.insp, HEADER, l.insp, l.h - HEADER)
    }
    fn page_area(&self, l: &Lay) -> R {
        R::new(l.side, HEADER, l.w - l.side, l.h - HEADER)
    }
    fn card(&self, l: &Lay) -> R {
        let open = self.hover_meter;
        if l.compact {
            let h = if open { 118.0 } else { 44.0 };
            R::new(8.0, l.h - 12.0 - h, l.side - 16.0, h)
        } else {
            let h = if open { 104.0 } else { 58.0 };
            R::new(10.0, l.h - 12.0 - h, l.side - 20.0, h)
        }
    }
}

// --------------------------------------------------------------- paint

fn paint() {
    // Edits to show: (tag, rect in DIPs, text, visible).
    let mut want: Vec<(u32, R, String, bool)> = Vec::new();
    let mut glide = false;
    with(|w| {
        if !w.gfx.begin() {
            return;
        }
        let l = w.lay();
        w.hits.clear();
        let g = &w.gfx;
        g.clear(WIN);
        // ---- sidebar
        g.fill(R::new(0.0, 0.0, l.side, l.h), SIDE, 1.0);
        g.fill(R::new(l.side - 1.0, 0.0, 1.0, l.h), SIDE_LINE, 1.0);
        logo(g, R::new(11.0, 18.0, 42.0, 42.0));
        if !l.compact {
            g.text("oneCursor", 62.0, 22.0, sans(13.0, 600), TEXT, 1.0, 140.0);
            g.text(&format!("Version {}", env!("CARGO_PKG_VERSION")), 62.0, 40.0, sans(11.0, 400), MUTED, 1.0, 140.0);
        }
        for (i, p) in Page::ALL.iter().enumerate() {
            let y = NAV_TOP + i as f32 * NAV_H;
            let on = *p == w.page;
            if on {
                g.round(R::new(10.0, y, l.side - 20.0, NAV_H - 4.0), 6.0, NAV_ON, 1.0);
                g.fill(R::new(10.0, y + 6.0, 2.0, NAV_H - 16.0), AMBER, 1.0);
            } else if w.hover_nav == Some(*p) {
                g.round(R::new(10.0, y, l.side - 20.0, NAV_H - 4.0), 6.0, NAV_ON, 0.5);
            }
            nav_icon(g, *p, if l.compact { (l.side - 16.0) / 2.0 } else { 22.0 }, y + 8.0, if on { AMBER } else { MUTED });
            if !l.compact {
                g.text(p.title(), 47.0, y + 7.0, sans(13.0, 600), if on { TEXT } else { TEXT2 }, 1.0, 150.0);
            }
        }
        meter(g, w.card(&l), &w.meter, w.hover_meter, l.compact);

        // ---- header
        let hx = l.side;
        g.fill(R::new(hx, 0.0, l.w - hx, HEADER), WIN, 1.0);
        g.text(w.page.title(), hx + 22.0, 16.0, sans(17.0, 600), TEXT, 1.0, l.w - hx - 44.0);
        let header_w = if w.page == Page::Arrange { sheet::row_width(g, &w.header) + 2.0 } else { 0.0 };
        g.text(w.page.subtitle(), hx + 22.0, 43.0, sans(12.5, 400), MUTED, 1.0, (l.w - hx - 44.0 - header_w - 16.0).max(60.0));
        g.fill(R::new(hx, HEADER - 1.0, l.w - hx, 1.0), LINE, 1.0);
        let mut hits = Vec::new();
        let press = w.press;
        if w.page == Page::Arrange && !w.header.is_empty() {
            let hb = [Block::Buttons(std::mem::take(&mut w.header))];
            let hr = R::new(hx, 0.0, l.w - hx, HEADER);
            sheet::paint(g, &hb, l.w - 22.0 - header_w, 9.0, header_w, &mut hits, press, hr);
            if let [Block::Buttons(ctls)] = hb {
                w.header = ctls;
            }
            w.hits.extend(hits.drain(..).map(|h| (Area::Header, hr, h)));
        }

        // ---- content
        if w.page == Page::Arrange {
            let (stage, status) = (w.stage(&l), w.status(&l));
            w.canvas.draw(g, stage, status);
            glide = w.canvas.gliding();
            let ia = w.insp_area(&l);
            g.fill(ia, WIN, 1.0);
            g.fill(R::new(ia.x, ia.y, 1.0, ia.h), LINE, 1.0);
            let cw = ia.w - 36.0;
            let total = sheet::content_h(g, &w.inspector, cw) + 36.0;
            w.max_insp = (total - ia.h).max(0.0);
            w.scroll_insp = w.scroll_insp.clamp(0.0, w.max_insp);
            g.clip(ia);
            let base = w.hits.len();
            sheet::paint(g, &w.inspector, ia.x + 18.0, ia.y + 18.0 - w.scroll_insp, cw, &mut hits, press.and_then(|p| p.checked_sub(base)), ia);
            g.unclip();
            w.hits.extend(hits.drain(..).map(|h| (Area::Inspector, ia, h)));
        } else {
            let pa = w.page_area(&l);
            let cw = (pa.w - 56.0).min(PAGE_W);
            let x0 = pa.x + (pa.w - cw) / 2.0;
            let total = sheet::content_h(g, &w.page_blocks, cw) + 56.0;
            w.max_page = (total - pa.h).max(0.0);
            w.scroll_page = w.scroll_page.clamp(0.0, w.max_page);
            g.clip(pa);
            let base = w.hits.len();
            sheet::paint(g, &w.page_blocks, x0, pa.y + 24.0 - w.scroll_page, cw, &mut hits, press.and_then(|p| p.checked_sub(base)), pa);
            g.unclip();
            w.hits.extend(hits.drain(..).map(|h| (Area::Page, pa, h)));
        }

        // ---- prompt
        if let Some(p) = &w.prompt {
            g.fill(R::new(0.0, 0.0, l.w, l.h), 0x000000, 0.55);
            let pw = 400.0f32.min(l.w - 40.0);
            let lines = g.wrap(&p.message, sans(12.0, 400), pw - 40.0);
            let ph = 20.0 + 22.0 + if p.message.is_empty() { 0.0 } else { lines.len() as f32 * 17.0 + 8.0 } + 12.0 + 30.0 + 18.0 + 28.0 + 20.0;
            let r = R::new((l.w - pw) / 2.0, (l.h - ph) / 2.0, pw, ph);
            g.round(r, 10.0, 0x1b1b1b, 1.0);
            g.round_stroke(r, 10.0, 0x333333, 1.0, 1.0);
            let mut y = r.y + 20.0;
            g.text(&p.title, r.x + 20.0, y, sans(14.0, 600), TEXT, 1.0, pw - 40.0);
            y += 26.0;
            if !p.message.is_empty() {
                for ln in &lines {
                    g.text(ln, r.x + 20.0, y, sans(12.0, 400), MUTED, 1.0, pw - 36.0);
                    y += 17.0;
                }
                y += 8.0;
            }
            let er = R::new(r.x + 20.0, y, pw - 40.0, 30.0);
            g.round(er, 6.0, CTL, 1.0);
            g.round_stroke(er, 6.0, AMBER, 0.8, 1.0);
            want.push((u32::MAX, er, String::new(), true));
            let by = er.b() + 18.0 + 14.0;
            let ok = Ctl::Button { title: p.ok.clone(), tag: 1, look: sheet::Look::Primary };
            let cancel = Ctl::Button { title: "Cancel".into(), tag: 0, look: sheet::Look::Normal };
            let (okw, cw) = (sheet::ctl_w(g, &ok), sheet::ctl_w(g, &cancel));
            let bb = [Block::Buttons(vec![cancel, ok])];
            sheet::paint(g, &bb, r.r() - 20.0 - okw - cw - 8.0, by - 28.0, okw + cw + 8.0, &mut hits, None, r);
            w.hits.extend(hits.drain(..).map(|h| (Area::Prompt, r, h)));
        }

        // Text boxes: where each goes, and whether it is in view.
        if w.prompt.is_none() {
            for (area, clip, h) in &w.hits {
                if let HitKind::Input { text, .. } = &h.kind {
                    let inside = h.r.y >= clip.y && h.r.b() <= clip.b() && *area != Area::Prompt;
                    want.push((h.tag, h.r, text.clone(), inside || h.r.x < -1000.0));
                }
            }
        }
        w.gfx.end();
    });
    sync_edits(want);
    if let Some(h) = hwnd() {
        unsafe {
            if glide {
                SetTimer(Some(h), TIMER_GLIDE, 16, None);
            } else {
                let _ = KillTimer(Some(h), TIMER_GLIDE);
            }
        }
    }
}

/// Create, move, update and remove the real text boxes to match the drawn ones.
fn sync_edits(want: Vec<(u32, R, String, bool)>) {
    let Some(main) = hwnd() else { return };
    let scale = with(|w| w.gfx.scale).unwrap_or(1.0);
    let prompt_edit = with(|w| w.prompt.as_ref().map(|p| p.edit)).flatten();
    let place = |h: HWND, r: R, show: bool| {
        // Inside the drawn frame, text vertically centred.
        let fh = (12.5 * 1.45 * scale).round();
        let x = ((r.x + 7.0) * scale).round();
        let y = (r.y * scale + (r.h * scale - fh) / 2.0).round();
        let w = ((r.w - 14.0) * scale).round().max(10.0);
        unsafe {
            let _ = SetWindowPos(h, None, x as i32, y as i32, w as i32, fh as i32, SWP_NOZORDER | SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
        }
    };
    if let (Some(pe), Some((_, r, _, _))) = (prompt_edit, want.iter().find(|w| w.0 == u32::MAX)) {
        place(pe, *r, true);
    }
    let mut edits = with(|w| std::mem::take(&mut w.edits)).unwrap_or_default();
    let focus = unsafe { GetFocus() };
    // Remove boxes no longer drawn.
    edits.retain(|e| {
        let keep = want.iter().any(|w| w.0 == e.tag);
        if !keep {
            unsafe {
                let _ = DestroyWindow(e.hwnd);
            }
        }
        keep
    });
    for (tag, r, text, visible) in want.into_iter().filter(|w| w.0 != u32::MAX) {
        let idx = match edits.iter().position(|e| e.tag == tag) {
            Some(i) => i,
            None => {
                let h = make_edit(main, &text);
                edits.push(Edit { hwnd: h, tag, text: text.clone() });
                edits.len() - 1
            }
        };
        let e = &mut edits[idx];
        // Never overwrite what the user is typing.
        if e.text != text && focus != e.hwnd {
            SETTING_TEXT.with(|s| s.set(true));
            unsafe {
                let _ = SetWindowTextW(e.hwnd, &HSTRING::from(text.as_str()));
            }
            SETTING_TEXT.with(|s| s.set(false));
            e.text = text;
        }
        place(e.hwnd, r, visible);
    }
    with(|w| w.edits = edits);
}

fn logo(g: &Gfx, r: R) {
    g.round(r, 10.0, 0x1c1c1c, 1.0);
    g.round_stroke(r, 10.0, 0x333333, 1.0, 1.0);
    let k = r.w / 32.0;
    let p = |x: f32, y: f32| (r.x + x * k, r.y + y * k);
    // A screen cut by its right edge, the pointer crossing it.
    g.line(p(6.0, 9.0).0, p(6.0, 9.0).1, p(6.0, 23.0).0, p(6.0, 23.0).1, TEXT, 0.9, 1.6);
    g.line(p(6.0, 9.0).0, p(6.0, 9.0).1, p(15.0, 9.0).0, p(15.0, 9.0).1, TEXT, 0.9, 1.6);
    g.line(p(6.0, 23.0).0, p(6.0, 23.0).1, p(15.0, 23.0).0, p(15.0, 23.0).1, TEXT, 0.9, 1.6);
    let arrow = [(14.0, 6.0), (14.0, 26.0), (18.5, 21.5), (22.0, 28.5), (25.0, 27.0), (21.5, 20.0), (27.5, 20.0)];
    let pts: Vec<(f32, f32)> = arrow.iter().map(|&(x, y)| p(x, y)).collect();
    g.polygon(&pts, Some((AMBER, 1.0)), None);
}

fn nav_icon(g: &Gfx, p: Page, x: f32, y: f32, c: u32) {
    let r = |x0: f32, y0: f32, w: f32, h: f32, rad: f32| g.round_stroke(R::new(x + x0, y + y0, w, h), rad, c, 1.0, 1.3);
    let ln = |a: (f32, f32), b: (f32, f32)| g.line(x + a.0, y + a.1, x + b.0, y + b.1, c, 1.0, 1.3);
    let ring = |cx: f32, cy: f32, rad: f32| g.circle_stroke(x + cx, y + cy, rad, c, 1.0, 1.3);
    match p {
        Page::Arrange => {
            r(1.5, 3.0, 8.0, 6.0, 1.2);
            r(11.0, 2.0, 3.5, 7.0, 1.0);
            r(4.0, 11.0, 6.0, 3.0, 1.0);
        }
        Page::Devices => {
            r(4.5, 1.5, 7.0, 13.0, 1.8);
            ln((7.0, 12.2), (9.0, 12.2));
        }
        Page::Feedback => {
            for (a, b) in [((8.0, 1.5), (8.0, 4.5)), ((8.0, 11.5), (8.0, 14.5)), ((1.5, 8.0), (4.5, 8.0)), ((11.5, 8.0), (14.5, 8.0))] {
                ln(a, b);
            }
            for (a, b) in [((3.4, 3.4), (5.5, 5.5)), ((10.5, 10.5), (12.6, 12.6)), ((3.4, 12.6), (5.5, 10.5)), ((10.5, 5.5), (12.6, 3.4))] {
                ln(a, b);
            }
        }
        Page::Shortcuts => {
            r(5.5, 5.5, 5.0, 5.0, 0.0);
            for (cx, cy) in [(4.0, 4.0), (12.0, 4.0), (4.0, 12.0), (12.0, 12.0)] {
                ring(cx, cy, 1.6);
            }
        }
        Page::General => {
            ring(8.0, 8.0, 2.4);
            for (a, b) in [((8.0, 1.0), (8.0, 3.5)), ((8.0, 12.5), (8.0, 15.0)), ((1.0, 8.0), (3.5, 8.0)), ((12.5, 8.0), (15.0, 8.0))] {
                ln(a, b);
            }
        }
    }
}

fn meter(g: &Gfx, r: R, mt: &Meter, hover: bool, compact: bool) {
    g.round(r, 8.0, 0x171717, 1.0);
    g.round_stroke(r, 8.0, 0x262626, 1.0, 1.0);
    if compact {
        g.circle(r.cx(), r.y + 12.0, 3.0, if mt.bluetooth { OK } else { BAD }, 1.0);
        g.text_aligned(&mt.connected.to_string(), r.x, r.y + 20.0, mono(11.0, 600), TEXT, 1.0, r.w, Align::Center);
        if hover {
            let mut y = r.y + 44.0;
            for (k, v) in [("MB", mt.memory.trim_end_matches(" MB").to_string()), ("CPU", mt.cpu.clone())] {
                g.text_aligned(&v, r.x, y, mono(11.0, 600), TEXT, 1.0, r.w, Align::Center);
                g.text_aligned(k, r.x, y + 15.0, sans(9.5, 400), MUTED, 1.0, r.w, Align::Center);
                y += 36.0;
            }
        }
        return;
    }
    let (x, y) = (r.x + 12.0, r.y + 11.0);
    let (word, c) = if !mt.bluetooth {
        ("Bluetooth is off", BAD)
    } else if mt.paused {
        ("Paused", MUTED)
    } else {
        ("Ready", OK)
    };
    g.circle(x + 3.5, y + 9.0, 3.5, c, 1.0);
    g.text(word, x + 14.0, y, sans(12.5, 600), TEXT, 1.0, r.w - 40.0);
    let sub = match (mt.connected, mt.total) {
        (_, 0) => "No devices yet".to_string(),
        (c, t) => format!("{c} of {t} connected"),
    };
    g.text(&sub, x + 14.0, y + 19.0, sans(11.5, 400), MUTED, 1.0, r.w - 40.0);
    if hover {
        g.fill(R::new(r.x + 12.0, y + 44.0, r.w - 24.0, 1.0), LINE, 1.0);
        let mut ry = y + 52.0;
        for (k, v) in [("Memory", &mt.memory), ("CPU", &mt.cpu)] {
            g.text(k, x + 14.0, ry, sans(11.5, 400), MUTED, 1.0, 100.0);
            g.text_aligned(v, r.x, ry, mono(11.0, 600), TEXT, 1.0, r.w - 12.0, Align::Right);
            ry += 19.0;
        }
    }
}

// --------------------------------------------------------------- input

/// What a click asks for once the window's state is no longer borrowed.
enum Act {
    None,
    Emit(Event),
    Select { tag: u32, items: Vec<String>, selected: usize, at: (f32, f32) },
    Focus(u32),
    Prompt(bool),
}

fn dip(l: LPARAM, scale: f32) -> (f32, f32) {
    let x = (l.0 & 0xFFFF) as i16 as f32;
    let y = ((l.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

fn hit_at(w: &Win, x: f32, y: f32) -> Option<usize> {
    let prompt = w.prompt.is_some();
    w.hits.iter().rposition(|(area, clip, h)| (*area == Area::Prompt) == prompt && clip.contains(x, y) && h.r.contains(x, y))
}

fn slider_value(track: R, steps: usize, x: f32) -> usize {
    if steps < 2 {
        return 0;
    }
    let f = ((x - track.x) / track.w).clamp(0.0, 1.0);
    (f * (steps - 1) as f32).round() as usize
}

fn on_down(x: f32, y: f32) -> Act {
    with(|w| {
        let l = w.lay();
        if let Some(i) = hit_at(w, x, y) {
            let (_, _, h) = &w.hits[i];
            if let HitKind::Slider { track, steps } = h.kind {
                let v = slider_value(track, steps, x);
                w.slider = Some((h.tag, track, steps, v));
                return Act::Emit(Event::Form(h.tag, v as f64));
            }
            w.press = Some(i);
            return Act::None;
        }
        if w.prompt.is_some() {
            return Act::None;
        }
        // Sidebar pages.
        if x < l.side {
            for (i, p) in Page::ALL.iter().enumerate() {
                let r = R::new(10.0, NAV_TOP + i as f32 * NAV_H, l.side - 20.0, NAV_H - 4.0);
                if r.contains(x, y) {
                    w.page = *p;
                    w.scroll_page = 0.0;
                    return Act::Emit(Event::Page(*p));
                }
            }
            return Act::None;
        }
        if w.page == Page::Arrange && w.stage(&l).contains(x, y) {
            w.canvas_down = true;
            let stage = w.stage(&l);
            if let Outcome::Select(id) = w.canvas.mouse_down(stage, x, y) {
                return Act::Emit(Event::Select(id));
            }
        }
        Act::None
    })
    .unwrap_or(Act::None)
}

fn on_up(x: f32, y: f32) -> Act {
    with(|w| {
        if w.slider.take().is_some() {
            return Act::None;
        }
        if w.canvas_down {
            w.canvas_down = false;
            if let Outcome::Place { id, parent, edge, span } = w.canvas.mouse_up() {
                return Act::Emit(Event::Place { id, parent, edge, span });
            }
            return Act::None;
        }
        let Some(i) = w.press.take() else { return Act::None };
        if hit_at(w, x, y) != Some(i) {
            return Act::None;
        }
        let (area, _, h) = w.hits[i].clone();
        if area == Area::Prompt {
            return Act::Prompt(h.tag == 1);
        }
        match h.kind {
            HitKind::Value(v) => Act::Emit(Event::Form(h.tag, v)),
            HitKind::Select { items, selected } => Act::Select { tag: h.tag, items, selected, at: (h.r.x, h.r.b() + 2.0) },
            HitKind::Input { .. } => Act::Focus(h.tag),
            HitKind::Slider { .. } => Act::None,
        }
    })
    .unwrap_or(Act::None)
}

fn run(act: Act) {
    match act {
        Act::None => {}
        Act::Emit(e) => emit(e),
        Act::Prompt(ok) => finish_prompt(ok),
        Act::Focus(tag) => {
            if let Some(e) = with(|w| w.edits.iter().find(|e| e.tag == tag).map(|e| e.hwnd)).flatten() {
                unsafe {
                    let _ = SetFocus(Some(e));
                }
            }
        }
        Act::Select { tag, items, selected, at } => {
            let Some(h) = hwnd() else { return };
            let scale = with(|w| w.gfx.scale).unwrap_or(1.0);
            unsafe {
                let Ok(menu) = CreatePopupMenu() else { return };
                let strs: Vec<HSTRING> = items.iter().map(|s| HSTRING::from(s.as_str())).collect();
                for (i, s) in strs.iter().enumerate() {
                    let f = if i == selected { MF_STRING | MF_CHECKED } else { MF_STRING };
                    let _ = AppendMenuW(menu, f, i + 1, PCWSTR(s.as_ptr()));
                }
                let mut p = POINT { x: (at.0 * scale) as i32, y: (at.1 * scale) as i32 };
                let _ = ClientToScreen(h, &mut p);
                let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, Some(0), h, None);
                let _ = DestroyMenu(menu);
                if cmd.0 > 0 {
                    emit(Event::Form(tag, (cmd.0 - 1) as f64));
                }
            }
        }
    }
    invalidate();
}

unsafe extern "system" fn proc_(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let scale = || with(|w| w.gfx.scale).unwrap_or(1.0);
    match m {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(h, &mut ps) };
            paint();
            unsafe {
                let _ = EndPaint(h, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            with(|w| w.gfx.resize());
            invalidate();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = unsafe { &*(lp.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            make_edit_resources(h);
            let edits: Vec<HWND> = with(|w| w.edits.iter().map(|e| e.hwnd).collect()).unwrap_or_default();
            for e in edits {
                unsafe { SendMessageW(e, WM_SETFONT, Some(WPARAM(EDIT_FONT.with(|f| f.get()).0 as usize)), Some(LPARAM(1))) };
            }
            with(|w| w.gfx.release());
            invalidate();
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let s = unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0;
            let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize = POINT { x: (820.0 * s) as i32, y: (560.0 * s) as i32 };
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            unsafe {
                let _ = SetFocus(Some(h));
                SetCapture(h);
            }
            let (x, y) = dip(lp, scale());
            let act = on_down(x, y);
            run(act);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            let (x, y) = dip(lp, scale());
            let act = on_up(x, y);
            run(act);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = dip(lp, scale());
            let down = wp.0 & 0x0001 != 0;
            let mut act = Act::None;
            let repaint = with(|w| {
                if !w.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    w.tracking = true;
                }
                let l = w.lay();
                let mut repaint = false;
                if let Some((tag, track, steps, last)) = w.slider {
                    let v = slider_value(track, steps, x);
                    if v != last {
                        w.slider = Some((tag, track, steps, v));
                        act = Act::Emit(Event::Form(tag, v as f64));
                    }
                    return false;
                }
                let meter = w.card(&l).contains(x, y);
                if meter != w.hover_meter {
                    w.hover_meter = meter;
                    repaint = true;
                }
                let nav = (x < l.side).then(|| Page::ALL.iter().enumerate().find(|(i, _)| R::new(10.0, NAV_TOP + *i as f32 * NAV_H, l.side - 20.0, NAV_H - 4.0).contains(x, y)).map(|(_, p)| *p)).flatten();
                if nav != w.hover_nav {
                    w.hover_nav = nav;
                    repaint = true;
                }
                if w.page == Page::Arrange {
                    let stage = w.stage(&l);
                    if (w.canvas_down || stage.contains(x, y)) && w.canvas.mouse_move(stage, x, y, down && w.canvas_down) {
                        repaint = true;
                    }
                }
                repaint
            });
            run(act);
            if repaint == Some(true) {
                invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|w| {
                w.tracking = false;
                w.hover_meter = false;
                w.hover_nav = None;
                w.canvas.leave();
            });
            invalidate();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            unsafe {
                let _ = ScreenToClient(h, &mut p);
            }
            let s = scale();
            let (x, y) = (p.x as f32 / s, p.y as f32 / s);
            with(|w| {
                let l = w.lay();
                if w.page == Page::Arrange {
                    if w.insp_area(&l).contains(x, y) {
                        w.scroll_insp = (w.scroll_insp - delta * 48.0).clamp(0.0, w.max_insp);
                    }
                } else {
                    w.scroll_page = (w.scroll_page - delta * 48.0).clamp(0.0, w.max_page);
                }
            });
            invalidate();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_GLIDE => {
            invalidate();
            LRESULT(0)
        }
        WM_COMMAND => {
            const EN_CHANGE: u32 = 0x0300;
            if ((wp.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE && !SETTING_TEXT.with(|s| s.get()) {
                let from = HWND(lp.0 as *mut _);
                let text = window_text(from);
                let tag = with(|w| {
                    w.edits.iter_mut().find(|e| e.hwnd == from).and_then(|e| {
                        if e.text == text {
                            None
                        } else {
                            e.text = text.clone();
                            Some(e.tag)
                        }
                    })
                })
                .flatten();
                if let Some(tag) = tag {
                    emit(Event::Text(tag, text));
                }
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut _);
            unsafe {
                SetTextColor(dc, bgr(TEXT));
                SetBkColor(dc, bgr(CTL));
            }
            LRESULT(EDIT_BRUSH.with(|b| b.get()).0 as isize)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(h);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // Give the memory back: the window is rebuilt next time it opens.
            let _ = STATE.with(|w| w.borrow_mut().take());
            emit(Event::Closed);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}
