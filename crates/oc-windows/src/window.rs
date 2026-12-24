//! The oneCursor window (Windows): the same window as on the Mac, in the
//! "Instrument" design. A sidebar (pages and a live status card), a header, and
//! either the Arrange canvas with its inspector or a settings page.
//!
//! Like the Mac's, it knows nothing about devices: it draws a [`Model`] and
//! reports [`Event`]s. Everything is custom-drawn with Direct2D except text boxes,
//! which are real edit controls placed over their drawn frames. Closing the window
//! destroys it and frees its memory; oneCursor stays in the tray.
//!
//! Everything that can be clicked is a [`Hit`], collected while painting: the mouse,
//! the keyboard (Tab, arrows, Space, Enter) and screen readers (`uia`) all work on
//! that one list.

use crate::arrange::{Event, Meter, Model, Page};
use crate::canvas::{Canvas, Outcome, STATUS};
use crate::gfx::{Align, Gfx, MIN_H, MIN_W, R, brand, mono, sans};
use crate::paint::*;
use crate::sheet::{self, Block, Ctl, Hit, HitKind, Role};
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
const SIDEBAR_COMPACT: f32 = 76.0;
const COMPACT_BELOW: f32 = 1000.0;
const HEADER: f32 = 74.0;
const INSPECTOR: f32 = 330.0;
const INSPECTOR_COMPACT: f32 = 300.0;
const PAGE_W: f32 = 860.0;
const NAV_TOP: f32 = 86.0;
const TIMER_GLIDE: usize = 1;
const TIMER_TOAST: usize = 2;
const TOAST_MS: u32 = 4500;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_PRESS: u32 = WM_APP + 1;
/// Tags of the sidebar's own targets: `NAV + n` is the n-th page.
const NAV: u32 = 0xFFFF_FF00;
/// The text box in a dialog.
const DIALOG_EDIT: u32 = u32::MAX;
/// Longest name anyone needs; the settings keep what is typed.
const TEXT_MAX: usize = 40;

struct Edit {
    hwnd: HWND,
    tag: u32,
    /// What the edit shows (last typed or set).
    text: String,
}

/// A question in the window, over everything else.
struct Dialog {
    title: String,
    message: String,
    ok: String,
    tag: u32,
    danger: bool,
    /// Asks for a line of text.
    edit: Option<HWND>,
}

/// Where a target lives, for scrolling and clipping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Area {
    Nav,
    Header,
    Inspector,
    Page,
    Dialog,
}

/// A target, whatever its place in the list becomes: the n-th one with its tag.
pub(crate) type Key = (u32, usize);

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
    press: Option<Key>,
    /// The target the keyboard is on, and whether to show it (only while the keyboard is used).
    focus: Option<Key>,
    /// Where the keyboard was before the dialog.
    before: Option<Key>,
    /// Another device was opened by keyboard: the next Tab goes into its panel.
    land: bool,
    ring: bool,
    slider: Option<(u32, R, usize, usize)>,
    canvas_down: bool,
    scroll_page: f32,
    scroll_insp: f32,
    max_page: f32,
    max_insp: f32,
    /// Dragging a scroll bar: which one, and where in its thumb.
    thumb: Option<(Area, f32)>,
    edits: Vec<Edit>,
    dialog: Option<Dialog>,
    toast: Option<String>,
    hover: Option<Key>,
    tracking: bool,
    /// The text box that had the caret when the window lost the keyboard.
    caret: HWND,
}

thread_local! {
    static STATE: RefCell<Option<Win>> = const { RefCell::new(None) };
    static EMIT: RefCell<Option<Emit>> = const { RefCell::new(None) };
    /// Text boxes' font, and the scale it was made for.
    static EDIT_FONT: Cell<HFONT> = const { Cell::new(HFONT(std::ptr::null_mut())) };
    static EDIT_SCALE: Cell<f32> = const { Cell::new(0.0) };
    static EDIT_BRUSH: Cell<HBRUSH> = const { Cell::new(HBRUSH(std::ptr::null_mut())) };
    static SETTING_TEXT: Cell<bool> = const { Cell::new(false) };
    static PRESS: RefCell<Vec<Key>> = const { RefCell::new(Vec::new()) };
    static ANIMATE: Cell<bool> = const { Cell::new(true) };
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
    hwnd().is_some()
}

fn hwnd() -> Option<HWND> {
    STATE.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|w| w.hwnd)))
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
            let _ = ShowWindow(h, if crate::system::dry() { SW_SHOWNOACTIVATE } else { SW_SHOW });
        }
        if !crate::system::dry() {
            let _ = SetForegroundWindow(h);
        }
    }
    invalidate();
}

/// Show what the app sends.
pub fn update(m: Model) {
    let changed_page = with(|w| {
        let changed = w.page != m.page;
        let other_device = w.canvas.selected != m.selected;
        w.page = m.page;
        w.inspector = m.inspector;
        w.page_blocks = m.page_blocks;
        w.header = m.header;
        w.meter = m.meter;
        w.canvas.set(m.tiles, m.selected, m.hidden, m.animate && ANIMATE.with(|a| a.get()));
        if changed {
            w.scroll_page = 0.0;
        }
        if changed || other_device {
            w.scroll_insp = 0.0;
        }
        if other_device && w.ring {
            w.focus = None;
            w.land = true;
        }
        changed
    });
    if changed_page == Some(true) {
        destroy_edits();
    }
    invalidate();
}

/// Colours, size of everything, and whether things may move.
pub fn set_looks(theme: Theme, zoom: f32, animate: bool) {
    let grown = zoom > crate::gfx::zoom() + 0.01;
    set_theme(theme);
    crate::gfx::set_zoom(zoom);
    ANIMATE.with(|a| a.set(animate));
    let old = EDIT_BRUSH.with(|b| b.replace(unsafe { CreateSolidBrush(bgr(themed(CTL, false, 1.0))) }));
    if !old.0.is_null() {
        unsafe {
            let _ = DeleteObject(old.into());
        }
    }
    let Some(h) = hwnd() else { return };
    title_bar(h);
    if grown {
        grow(h);
    }
    with(|w| w.gfx.resize());
    unsafe {
        // Text boxes repaint with the new colours.
        let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}

/// Larger text needs a larger window: as large as the screen has room for.
fn grow(h: HWND) {
    unsafe {
        if IsZoomed(h).as_bool() {
            return;
        }
        let (work, dpi) = (work_area(h), GetDpiForWindow(h).max(96) as f32 / 96.0);
        let k = dpi * crate::gfx::zoom();
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        let w = ((1060.0 * k) as i32).min((work.right - work.left) * 24 / 25).max(r.right - r.left);
        let hh = ((680.0 * k) as i32).min((work.bottom - work.top) * 24 / 25).max(r.bottom - r.top);
        let x = r.left.min(work.right - w).max(work.left);
        let y = r.top.min(work.bottom - hh).max(work.top);
        let keep = if crate::system::dry() { SWP_NOMOVE } else { SET_WINDOW_POS_FLAGS(0) };
        let _ = SetWindowPos(h, None, x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE | keep);
    }
}

fn work_area(h: HWND) -> RECT {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi);
    }
    mi.rcWork
}

/// The title bar follows the window's colours.
fn title_bar(h: HWND) {
    let dark = BOOL::from(theme() == Theme::Dark);
    // The default colour in a contrast theme: Windows draws that right by itself.
    let caption = if theme() == Theme::Contrast { COLORREF(0xFFFF_FFFF) } else { bgr(themed(SIDE, false, 1.0)) };
    unsafe {
        // 20 since Windows 10 2004, 19 before.
        if DwmSetWindowAttribute(h, DWMWINDOWATTRIBUTE(20), &dark as *const _ as _, 4).is_err() {
            let _ = DwmSetWindowAttribute(h, DWMWINDOWATTRIBUTE(19), &dark as *const _ as _, 4);
        }
        let _ = DwmSetWindowAttribute(h, DWMWINDOWATTRIBUTE(35), &caption as *const _ as _, 4);
    }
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
        // The next pick replaces the last one.
        focus_edit(e);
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
    go_to(p);
}

fn go_to(p: Page) {
    with(|w| {
        w.page = p;
        w.scroll_page = 0.0;
    });
    emit(Event::Page(p));
}

/// A message box over the window (or on its own if the window is closed). Its text can
/// be copied with Ctrl+C.
pub fn info(title: &str, message: &str) {
    if crate::system::dry() {
        return crate::system::would(format!("show a message box “{title}”:\n{message}"));
    }
    let owner = hwnd();
    unsafe {
        MessageBoxW(owner, &HSTRING::from(&*brand(message)), &HSTRING::from(&*brand(title)), MB_OK | MB_ICONINFORMATION);
    }
}

/// A short message at the bottom of the window; it goes away by itself.
pub fn toast(text: &str) {
    let Some(h) = hwnd() else { return };
    with(|w| w.toast = Some(text.to_string()));
    unsafe {
        SetTimer(Some(h), TIMER_TOAST, TOAST_MS, None);
    }
    crate::uia::announce(h, text);
    invalidate();
}

/// Ask for a line of text in the window; the answer is sent as `Event::Text(tag, …)`.
pub fn prompt(title: &str, message: &str, default: &str, ok: &str, tag: u32) {
    show(None);
    let Some(h) = hwnd() else { return };
    close_dialog();
    let edit = make_edit(h, default);
    crate::uia::name_edit(edit, title);
    with(|w| {
        w.dialog = Some(Dialog { title: title.into(), message: message.into(), ok: ok.into(), tag, danger: false, edit: Some(edit) });
        w.before = w.focus.take();
    });
    focus_edit(edit);
    invalidate();
}

/// Ask before doing something; `ok` is sent as `Event::Form(tag, 1.0)`.
pub fn confirm(title: &str, message: &str, ok: &str, danger: bool, tag: u32) {
    show(None);
    let Some(h) = hwnd() else { return };
    close_dialog();
    with(|w| {
        w.dialog = Some(Dialog { title: title.into(), message: message.into(), ok: ok.into(), tag, danger, edit: None });
        w.before = w.focus;
        // Enter must not remove anything by accident: start on Cancel.
        w.focus = Some((if danger { 0 } else { 1 }, 0));
    });
    unsafe {
        let _ = SetFocus(Some(h));
    }
    crate::uia::announce(h, &format!("{title}. {message}"));
    invalidate();
}

fn focus_edit(e: HWND) {
    unsafe {
        let _ = SetFocus(Some(e));
        SendMessageW(e, 0x00B1, /* EM_SETSEL */ Some(WPARAM(0)), Some(LPARAM(-1)));
    }
}

fn close_dialog() {
    if let Some(e) = with(|w| w.dialog.take()).flatten().and_then(|d| d.edit) {
        unsafe {
            let _ = DestroyWindow(e);
        }
    }
    invalidate();
}

fn finish_dialog(ok: bool) {
    let Some(d) = with(|w| {
        w.focus = w.before.take();
        w.dialog.take()
    })
    .flatten() else {
        return;
    };
    let text = d.edit.map(window_text);
    unsafe {
        if let Some(e) = d.edit {
            let _ = DestroyWindow(e);
        }
        if let Some(h) = hwnd() {
            let _ = SetFocus(Some(h));
        }
    }
    match text {
        _ if !ok => {}
        Some(t) if !t.trim().is_empty() => emit(Event::Text(d.tag, t.trim().to_string())),
        Some(_) => {}
        None => emit(Event::Form(d.tag, 1.0)),
    }
    invalidate();
}

// ------------------------------------------------------------ keyboard

fn keys_of(w: &Win) -> Vec<Key> {
    let mut seen: std::collections::HashMap<u32, usize> = Default::default();
    w.hits
        .iter()
        .map(|(_, _, h)| {
            let n = seen.entry(h.tag).or_insert(0);
            *n += 1;
            (h.tag, *n - 1)
        })
        .collect()
}

fn index_of(w: &Win, k: Option<Key>) -> Option<usize> {
    let k = k?;
    keys_of(w).iter().position(|x| *x == k)
}

/// Can the keyboard go there now?
fn reachable(w: &Win, i: usize) -> bool {
    let (a, _, h) = &w.hits[i];
    (*a == Area::Dialog) == w.dialog.is_some() && h.r.x > -1000.0
}

/// Move the keyboard to the target at `i`: scroll it into view, put the caret in it if
/// it is a text box.
pub(crate) fn focus_hit(i: usize) {
    let edit = with(|w| {
        let k = *keys_of(w).get(i)?;
        w.focus = Some(k);
        w.ring = true;
        let (area, clip, h) = w.hits[i].clone();
        let over = |r: R| if r.y < clip.y + 8.0 { r.y - clip.y - 8.0 } else { (r.b() - clip.b() + 8.0).max(0.0) };
        match area {
            Area::Inspector => w.scroll_insp = (w.scroll_insp + over(h.r)).clamp(0.0, w.max_insp),
            Area::Page => w.scroll_page = (w.scroll_page + over(h.r)).clamp(0.0, w.max_page),
            _ => {}
        }
        match (&h.kind, area) {
            (HitKind::Input { .. }, Area::Dialog) => w.dialog.as_ref().and_then(|d| d.edit),
            (HitKind::Input { .. }, _) => w.edits.iter().find(|e| e.tag == h.tag).map(|e| e.hwnd),
            _ => None,
        }
    })
    .flatten();
    match edit {
        Some(e) => focus_edit(e),
        None => unsafe {
            if let Some(h) = hwnd() {
                let _ = SetFocus(Some(h));
            }
        },
    }
    if let Some(h) = hwnd() {
        crate::uia::focus_changed(h);
    }
    invalidate();
}

fn tab(back: bool) {
    let next = with(|w| {
        let n = w.hits.len();
        let mut at = index_of(w, w.focus).filter(|i| reachable(w, *i));
        if std::mem::take(&mut w.land) && at.is_none() && !back {
            // As if the last target before the panel had it.
            at = w.hits.iter().position(|h| h.0 == Area::Inspector).and_then(|i| i.checked_sub(1));
        }
        // One stop per group of choices: the chosen one.
        let stop = |i: usize| {
            reachable(w, i)
                && match w.hits[i].2.role {
                    Role::Choice(on) => on || {
                        let tag = w.hits[i].2.tag;
                        let mut group = w.hits.iter().enumerate().filter(|(_, h)| h.2.tag == tag);
                        group.clone().all(|(_, h)| h.2.role != Role::Choice(true)) && group.next().map(|(j, _)| j) == Some(i)
                    },
                    _ => true,
                }
        };
        let order: Vec<usize> = if back { (0..n).rev().collect() } else { (0..n).collect() };
        let start = at.and_then(|a| order.iter().position(|i| *i == a)).map_or(0, |p| p + 1);
        let same_group = |i: usize| at.is_some_and(|a| w.hits[a].2.tag == w.hits[i].2.tag && matches!(w.hits[a].2.role, Role::Choice(_)));
        (0..n).map(|k| order[(start + k) % n]).find(|i| stop(*i) && !same_group(*i))
    })
    .flatten();
    if let Some(i) = next {
        focus_hit(i);
    }
}

/// Arrow keys: along a group of choices, a slider, or the sidebar. False: not used.
fn arrow(step: isize) -> bool {
    enum Do {
        Go(usize, Act),
        Set(Act),
        No,
    }
    let what = with(|w| {
        let Some(i) = index_of(w, w.focus).filter(|i| reachable(w, *i)) else { return Do::No };
        let (area, _, h) = &w.hits[i];
        if let HitKind::Slider { steps, value, .. } = h.kind {
            let v = value.saturating_add_signed(step).min(steps.saturating_sub(1));
            return Do::Set(Act::Emit(Event::Form(h.tag, v as f64)));
        }
        let next = i.checked_add_signed(step).filter(|j| *j < w.hits.len());
        match (h.role, next) {
            (Role::Choice(_), Some(j)) if w.hits[j].2.tag == h.tag || (*area == Area::Nav && w.hits[j].0 == Area::Nav) => Do::Go(j, activate(w, j)),
            (Role::Choice(_), _) => Do::Set(Act::None),
            _ => Do::No,
        }
    })
    .unwrap_or(Do::No);
    match what {
        Do::Go(j, act) => {
            focus_hit(j);
            run(act);
            true
        }
        Do::Set(act) => {
            run(act);
            true
        }
        Do::No => false,
    }
}

fn scroll_by(d: f32) {
    with(|w| {
        if w.page == Page::Arrange {
            w.scroll_insp = (w.scroll_insp + d).clamp(0.0, w.max_insp);
        } else {
            w.scroll_page = (w.scroll_page + d).clamp(0.0, w.max_page);
        }
    });
    invalidate();
}

/// Keys the window handles before the focused control. Ctrl+1…5: the pages. Tab, the
/// arrows, Space and Enter: everything on them.
pub fn pre_translate(m: &MSG) -> bool {
    if m.message != WM_KEYDOWN {
        return false;
    }
    let Some(main) = hwnd() else { return false };
    let vk = VIRTUAL_KEY(m.wParam.0 as u16);
    let ours = m.hwnd == main || unsafe { GetParent(m.hwnd) }.is_ok_and(|p| p == main);
    if !ours {
        return false;
    }
    let in_text = m.hwnd != main;
    let dialog = with(|w| w.dialog.is_some()).unwrap_or(false);
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    if in_text {
        // The keyboard is where the caret is.
        with(|w| {
            let tag = if w.dialog.is_some() { Some(DIALOG_EDIT) } else { w.edits.iter().find(|e| e.hwnd == m.hwnd).map(|e| e.tag) };
            if let Some(t) = tag {
                w.focus = Some((t, 0));
            }
        });
    }
    match vk {
        VK_TAB => {
            tab(down(VK_SHIFT));
            return true;
        }
        VK_ESCAPE => {
            if dialog {
                finish_dialog(false);
            } else if in_text {
                unsafe {
                    let _ = SetFocus(Some(main));
                }
            } else {
                let dragged = with(|w| {
                    w.canvas_down = false;
                    let d = w.canvas.cancel();
                    (d, w.page == Page::Arrange && w.canvas.selected.is_some())
                });
                match dragged {
                    Some((true, _)) => unsafe {
                        let _ = ReleaseCapture();
                    },
                    // Back to the list of devices.
                    Some((_, true)) => emit(Event::Select(None)),
                    _ => {
                        with(|w| w.ring = false);
                    }
                }
                invalidate();
            }
            return true;
        }
        VK_RETURN if in_text => {
            if dialog {
                finish_dialog(true);
            } else {
                unsafe {
                    let _ = SetFocus(Some(main));
                }
            }
            return true;
        }
        _ => {}
    }
    if down(VK_CONTROL) && !down(VK_MENU) && !dialog && (b'1' as u16..=b'5' as u16).contains(&vk.0) {
        go_to(Page::ALL[(vk.0 - b'1' as u16) as usize]);
        invalidate();
        return true;
    }
    if in_text {
        return false;
    }
    match vk {
        VK_RETURN | VK_SPACE => {
            let act = with(|w| index_of(w, w.focus).filter(|i| reachable(w, *i)).map(|i| activate(w, i))).flatten();
            match act {
                Some(a) => run(a),
                None if dialog && vk == VK_RETURN => finish_dialog(true),
                None => {}
            }
        }
        VK_LEFT | VK_UP => {
            if !arrow(-1) && vk == VK_UP {
                scroll_by(-48.0);
            }
        }
        VK_RIGHT | VK_DOWN => {
            if !arrow(1) && vk == VK_DOWN {
                scroll_by(48.0);
            }
        }
        VK_PRIOR => scroll_by(-360.0),
        VK_NEXT => scroll_by(360.0),
        VK_HOME => scroll_by(-1e6),
        VK_END => scroll_by(1e6),
        VK_F1 => {
            go_to(Page::Help);
            invalidate();
        }
        _ => return false,
    }
    true
}

/// The open window and its scale, for the test driver.
#[cfg(debug_assertions)]
pub(crate) fn drive_target() -> Option<(HWND, f32)> {
    let h = hwnd()?;
    Some((h, with(|w| w.gfx.scale).unwrap_or(1.0)))
}

/// Every place that can be clicked, for the test driver: (x, y, w, h, what).
#[cfg(debug_assertions)]
pub(crate) fn drive_hits() -> Vec<(R, String)> {
    with(|w| {
        w.hits
            .iter()
            .filter(|(a, clip, h)| h.r.y < clip.b() && h.r.b() > clip.y && (*a == Area::Dialog) == w.dialog.is_some())
            .map(|(a, _, h)| {
                let k = match &h.kind {
                    HitKind::Value(_) => match h.role {
                        Role::Toggle(on) => format!("switch, {}", if on { "on" } else { "off" }),
                        Role::Choice(on) => format!("choice{}", if on { ", chosen" } else { "" }),
                        _ => "button".into(),
                    },
                    HitKind::Input { text, .. } => format!("text box “{text}”"),
                    HitKind::Select { .. } => "drop-down".into(),
                    HitKind::Slider { .. } => "slider".into(),
                };
                (h.r, format!("{a:?}: {k} “{}”", brand(&h.name)))
            })
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(debug_assertions)]
pub(crate) fn drive_emit(e: Event) {
    emit(e);
    invalidate();
}

// ------------------------------------------------------- screen readers

/// What a screen reader is told about the window (see `uia`).
pub(crate) struct Seen {
    pub key: Key,
    pub r: R,
    pub shown: bool,
    pub hit: Option<Hit>,
    pub text: String,
}

/// Everything in the window in reading order, the scale, and which has the keyboard.
pub(crate) fn seen() -> (Vec<Seen>, f32, Option<usize>) {
    with(|w| {
        let keys = keys_of(w);
        let mut v: Vec<Seen> = Vec::new();
        for (i, (_, clip, h)) in w.hits.iter().enumerate() {
            if reachable(w, i) {
                v.push(Seen { key: keys[i], r: h.r, shown: h.r.y < clip.b() && h.r.b() > clip.y, hit: Some(h.clone()), text: brand(&h.name).into_owned() });
            }
        }
        let used: Vec<R> = v.iter().map(|s| s.r).collect();
        for (i, (r, t)) in w.gfx.said().into_iter().enumerate() {
            // Words on a control are its name already.
            if !used.iter().any(|u| u.contains(r.cx(), r.cy())) {
                v.push(Seen { key: (u32::MAX - 1, i), r, shown: true, hit: None, text: t });
            }
        }
        let focus = w.focus.and_then(|k| v.iter().position(|s| s.key == k));
        (v, w.gfx.scale, focus)
    })
    .unwrap_or((Vec::new(), 1.0, None))
}

/// A screen reader presses the target `k`: done once its call has returned (it may
/// open a menu, which waits for the user).
pub(crate) fn press_later(k: Key) {
    PRESS.with(|p| p.borrow_mut().push(k));
    if let Some(h) = hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_PRESS, WPARAM(0), LPARAM(0));
        }
    }
}

pub(crate) fn set_slider(k: Key, v: usize) {
    let e = with(|w| {
        index_of(w, Some(k)).and_then(|i| match &w.hits[i].2 {
            Hit { tag, kind: HitKind::Slider { steps, .. }, .. } => Some(Event::Form(*tag, v.min(steps.saturating_sub(1)) as f64)),
            _ => None,
        })
    })
    .flatten();
    if let Some(e) = e {
        emit(e);
    }
}

fn press_key(k: Key) {
    let act = with(|w| index_of(w, Some(k)).map(|i| activate(w, i))).flatten();
    if let Some(a) = act {
        run(a);
    }
}

pub(crate) fn focus_key(k: Key) {
    if let Some(i) = with(|w| index_of(w, Some(k))).flatten() {
        focus_hit(i);
    }
}

// ------------------------------------------------------------- creation

fn create() {
    unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let class = w!("oneCursorWindow");
        thread_local! {
            // The class and its icon last as long as the program.
            static ICONS: Cell<Option<(HICON, HICON)>> = const { Cell::new(None) };
        }
        let (big, small) = ICONS.with(|i| i.get()).unwrap_or_else(|| {
            let small = app_icon(inst.into(), SM_CXSMICON);
            let big = app_icon(inst.into(), SM_CXICON);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(proc_),
                hInstance: inst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: big,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            ICONS.with(|i| i.set(Some((big, small))));
            (big, small)
        });
        // Centred on the main display, about 1240 × 800 (less on a small screen).
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let scale = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as f32 / 96.0 * crate::gfx::zoom().min(1.3);
        let (ww, wh) = ((work.right - work.left) as f32, (work.bottom - work.top) as f32);
        let w = (1240.0 * scale).min(ww * 0.92);
        let h = (800.0 * scale).min(wh * 0.92);
        let x = work.left as f32 + (ww - w) / 2.0;
        let y = work.top as f32 + (wh - h) / 2.0;
        // A scripted test copy stays off the visible desktop.
        let (x, y) = if crate::system::dry() { (-20_000.0, -20_000.0) } else { (x, y) };
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(crate::gfx::APP_NAME),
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
        title_bar(hwnd);
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
        let Ok(mut gfx) = Gfx::new(hwnd) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        gfx.resize();
        if EDIT_BRUSH.with(|b| b.get()).0.is_null() {
            EDIT_BRUSH.with(|b| b.set(CreateSolidBrush(bgr(themed(CTL, false, 1.0)))));
        }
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
                focus: None,
                before: None,
                land: false,
                ring: false,
                slider: None,
                canvas_down: false,
                scroll_page: 0.0,
                scroll_insp: 0.0,
                max_page: 0.0,
                max_insp: 0.0,
                thumb: None,
                edits: Vec::new(),
                dialog: None,
                toast: None,
                hover: None,
                tracking: false,
                caret: HWND::default(),
            })
        });
        with(|w| w.canvas.set(Vec::new(), None, 0, false));
    }
}

/// The program's own icon at the size Windows asks for (`SM_CXICON`…); the drawn mark
/// if the exe was built without one.
unsafe fn app_icon(inst: windows::Win32::Foundation::HINSTANCE, metric: SYSTEM_METRICS_INDEX) -> HICON {
    let px = unsafe { GetSystemMetrics(metric) }.max(16);
    let id = PCWSTR(std::ptr::without_provenance(1));
    match unsafe { LoadImageW(Some(inst), id, IMAGE_ICON, px, px, LR_DEFAULTCOLOR) } {
        Ok(h) if !h.0.is_null() => HICON(h.0),
        _ => crate::tray::icon_from_pixels(px as usize, &crate::tray::mark_pixels(px as usize, crate::tray::Status::Idle, false)),
    }
}

/// Text boxes in the size everything else is drawn in.
fn fit_edit_font(scale: f32) {
    if (EDIT_SCALE.with(|s| s.get()) - scale).abs() < 0.001 {
        return;
    }
    let font = unsafe {
        CreateFontW(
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
        )
    };
    let old = EDIT_FONT.with(|f| f.replace(font));
    EDIT_SCALE.with(|s| s.set(scale));
    let edits: Vec<HWND> = with(|w| w.edits.iter().map(|e| e.hwnd).chain(w.dialog.as_ref().and_then(|d| d.edit)).collect()).unwrap_or_default();
    unsafe {
        for e in edits {
            SendMessageW(e, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
        if !old.0.is_null() {
            let _ = DeleteObject(old.into());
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
        SendMessageW(h, 0x00C5, /* EM_LIMITTEXT */ Some(WPARAM(TEXT_MAX)), None);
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
    fn nav(&self, l: &Lay, i: usize) -> R {
        let h = if l.compact { 50.0 } else { 36.0 };
        let m = if l.compact { 6.0 } else { 10.0 };
        R::new(m, NAV_TOP + i as f32 * h, l.side - 2.0 * m, h - 4.0)
    }
    fn card(&self, l: &Lay) -> R {
        let (m, h) = if l.compact { (6.0, 50.0) } else { (10.0, 58.0) };
        R::new(m, l.h - 12.0 - h, l.side - 2.0 * m, h)
    }
    /// The scroll bar on the current page: its area, thumb, and how far it scrolls.
    fn bar(&self, l: &Lay) -> Option<(Area, R, R, f32)> {
        let (a, r, at, max) =
            if self.page == Page::Arrange { (Area::Inspector, self.insp_area(l), self.scroll_insp, self.max_insp) } else { (Area::Page, self.page_area(l), self.scroll_page, self.max_page) };
        if max <= 0.5 {
            return None;
        }
        let track = R::new(r.r() - 12.0, r.y + 3.0, 12.0, r.h - 6.0);
        let th = (track.h * r.h / (r.h + max)).max(28.0);
        Some((a, track, R::new(track.x + 4.0, track.y + (track.h - th) * (at / max), 5.0, th), max))
    }
}

// --------------------------------------------------------------- paint

fn paint() {
    // Edits to show: (tag, rect in DIPs, text, visible).
    let mut want: Vec<(u32, R, String, bool)> = Vec::new();
    let (mut glide, mut again) = (false, false);
    let mut scale = 1.0;
    let reading = crate::uia::listening();
    with(|w| {
        // Which targets are pressed and under the pointer, from what was last drawn.
        let press = index_of(w, w.press);
        w.gfx.listen(reading);
        if !w.gfx.begin() {
            return;
        }
        scale = w.gfx.scale;
        let l = w.lay();
        w.hits.clear();
        let g = &w.gfx;
        g.clear(WIN);
        // ---- sidebar
        g.fill(R::new(0.0, 0.0, l.side, l.h), SIDE, 1.0);
        g.fill(R::new(l.side - 1.0, 0.0, 1.0, l.h), SIDE_LINE, 1.0);
        logo(g, R::new(if l.compact { 17.0 } else { 11.0 }, 18.0, 42.0, 42.0));
        if !l.compact {
            g.text("oneCursor", 62.0, 22.0, sans(13.0, 600), TEXT, 1.0, 140.0);
            g.text(&format!("Version {}", crate::gfx::APP_VERSION), 62.0, 40.0, sans(11.0, 400), MUTED, 1.0, 140.0);
        }
        let side = R::new(0.0, 0.0, l.side, l.h);
        for (i, p) in Page::ALL.iter().enumerate() {
            let r = w.nav(&l, i);
            let on = *p == w.page;
            if on {
                g.round(r, 6.0, NAV_ON, 1.0);
                g.fill(R::new(r.x, r.y + 6.0, 2.0, r.h - 12.0), AMBER, 1.0);
            } else if w.hover == Some((NAV + i as u32, 0)) {
                g.round(r, 6.0, NAV_ON, 0.5);
            }
            let c = if on { AMBER } else { MUTED };
            if l.compact {
                nav_icon(g, *p, (l.side - 16.0) / 2.0, r.y + 7.0, c);
                g.text_aligned(p.title(), r.x, r.y + 27.0, sans(10.5, 600), if on { TEXT } else { TEXT2 }, 1.0, r.w, Align::Center);
            } else {
                nav_icon(g, *p, 22.0, r.y + 8.0, c);
                g.text(p.title(), 47.0, r.y + 7.0, sans(13.0, 600), if on { TEXT } else { TEXT2 }, 1.0, 150.0);
            }
            w.hits.push((Area::Nav, side, Hit::new(r, NAV + i as u32, 0.0, p.title(), Role::Choice(on))));
        }
        let card = w.card(&l);
        meter(g, card, &w.meter, w.hover == Some((w.meter.tag, 0)), l.compact);
        let what = if w.meter.paused { "Resume oneCursor" } else { "Pause oneCursor" };
        w.hits.push((Area::Nav, side, Hit::new(card, w.meter.tag, 0.0, format!("{what}. {}, {}", w.meter.state, connected(&w.meter)), Role::Button)));

        // ---- header
        let hx = l.side;
        g.fill(R::new(hx, 0.0, l.w - hx, HEADER), WIN, 1.0);
        let header_w = if w.page == Page::Arrange && !w.header.is_empty() { sheet::row_width(g, &w.header) + 2.0 } else { 0.0 };
        let room = (l.w - hx - 44.0 - header_w - 16.0).max(60.0);
        g.text(w.page.title(), hx + 22.0, 16.0, sans(17.0, 600), TEXT, 1.0, room);
        let sub = [w.page.subtitle(), w.page.short_subtitle()].into_iter().find(|s| g.text_w(s, sans(12.5, 400)) <= room);
        g.text(sub.unwrap_or(w.page.short_subtitle()), hx + 22.0, 43.0, sans(12.5, 400), MUTED, 1.0, room);
        g.fill(R::new(hx, HEADER - 1.0, l.w - hx, 1.0), LINE, 1.0);
        let mut hits = Vec::new();
        if header_w > 0.0 {
            let hb = [Block::Buttons(std::mem::take(&mut w.header))];
            let hr = R::new(hx, 0.0, l.w - hx, HEADER);
            let base = w.hits.len();
            sheet::paint(g, &hb, l.w - 22.0 - header_w, 9.0, header_w, &mut hits, press.and_then(|p| p.checked_sub(base)), hr);
            if let [Block::Buttons(ctls)] = hb {
                w.header = ctls;
            }
            w.hits.extend(hits.drain(..).map(|h| (Area::Header, hr, h)));
        }

        // ---- content
        if w.page == Page::Arrange {
            let (stage, status) = (w.stage(&l), w.status(&l));
            // Asked before drawing: the last picture of a glide shows it finished.
            glide = w.canvas.gliding();
            w.gfx.quiet(true);
            w.canvas.draw(&w.gfx, stage, status);
            w.gfx.quiet(false);
        }
        let g = &w.gfx;
        if w.page == Page::Arrange {
            let ia = w.insp_area(&l);
            g.fill(ia, WIN, 1.0);
            g.fill(R::new(ia.x, ia.y, 1.0, ia.h), LINE, 1.0);
            let cw = ia.w - 36.0;
            let total = sheet::content_h(g, &w.inspector, cw) + 36.0;
            w.max_insp = (total - ia.h).max(0.0);
            w.scroll_insp = w.scroll_insp.clamp(0.0, w.max_insp);
            g.clip(ia);
            let base = w.hits.len();
            sheet::paint(g, &w.inspector, ia.x + 18.0, ia.y + 18.0 - w.scroll_insp, cw, &mut hits, press.and_then(|p| p.checked_sub(base)), view(ia, reading));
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
            sheet::paint(g, &w.page_blocks, x0, pa.y + 24.0 - w.scroll_page, cw, &mut hits, press.and_then(|p| p.checked_sub(base)), view(pa, reading));
            g.unclip();
            w.hits.extend(hits.drain(..).map(|h| (Area::Page, pa, h)));
        }
        if let Some((_, _, thumb, _)) = w.bar(&l) {
            g.round(thumb, 2.5, CTL_LINE, if w.thumb.is_some() { 1.0 } else { 0.75 });
        }
        if w.dialog.is_none() {
            ring(g, w);
        }

        // ---- a short message
        if let Some(t) = &w.toast {
            let f = sans(12.5, 600);
            let tw = g.text_w(t, f).min(l.w - 80.0);
            let r = R::new((l.w - tw) / 2.0 - 16.0, l.h - STATUS - 54.0, tw + 32.0, 38.0);
            g.round(r, 8.0, CTL, 1.0);
            g.round_stroke(r, 8.0, CTL_LINE, 1.0, 1.0);
            g.text_aligned(t, r.x + 12.0, r.y + 10.0, f, TEXT, 1.0, r.w - 24.0, Align::Center);
        }

        // ---- a question
        if let Some(d) = &w.dialog {
            g.fill(R::new(0.0, 0.0, l.w, l.h), 0x000000, 0.55);
            let pw = 420.0f32.min(l.w - 40.0);
            let mf = sans(12.5, 400);
            let titles = g.wrap(&d.title, sans(14.0, 600), pw - 40.0);
            let lines = if d.message.is_empty() { Vec::new() } else { g.wrap(&d.message, mf, pw - 40.0) };
            let body = if lines.is_empty() { 0.0 } else { lines.len() as f32 * 18.0 + 8.0 };
            let ph = 20.0 + titles.len() as f32 * 20.0 + 6.0 + body + if d.edit.is_some() { 30.0 } else { 0.0 } + 18.0 + 28.0 + 20.0;
            let r = R::new((l.w - pw) / 2.0, ((l.h - ph) / 2.0).max(4.0), pw, ph);
            g.round(r, 10.0, PANEL, 1.0);
            g.round_stroke(r, 10.0, CTL_LINE, 1.0, 1.0);
            let mut y = r.y + 20.0;
            for t in &titles {
                g.text(t, r.x + 20.0, y, sans(14.0, 600), TEXT, 1.0, pw - 36.0);
                y += 20.0;
            }
            y += 6.0;
            for ln in &lines {
                g.text(ln, r.x + 20.0, y, mf, TEXT2, 1.0, pw - 36.0);
                y += 18.0;
            }
            if !lines.is_empty() {
                y += 8.0;
            }
            if d.edit.is_some() {
                let er = R::new(r.x + 20.0, y, pw - 40.0, 30.0);
                g.round(er, 6.0, CTL, 1.0);
                g.round_stroke(er, 6.0, AMBER, 1.0, 1.5);
                want.push((DIALOG_EDIT, er, String::new(), true));
                w.hits.push((Area::Dialog, r, Hit { r: er, tag: DIALOG_EDIT, kind: HitKind::Input { text: String::new(), placeholder: String::new() }, name: d.title.clone(), role: Role::Text }));
                y += 30.0;
            }
            let ok = Ctl::Button { title: d.ok.clone(), tag: 1, look: if d.danger { sheet::Look::Danger } else { sheet::Look::Primary } };
            let cancel = Ctl::Button { title: "Cancel".into(), tag: 0, look: sheet::Look::Normal };
            let bw = sheet::ctl_w(g, &ok) + sheet::ctl_w(g, &cancel) + 8.0;
            let bb = [Block::Buttons(vec![cancel, ok])];
            let base = w.hits.len();
            sheet::paint(g, &bb, r.r() - 20.0 - bw, y + 18.0 - 14.0, bw, &mut hits, press.and_then(|p| p.checked_sub(base)), r);
            w.hits.extend(hits.drain(..).map(|h| (Area::Dialog, r, h)));
            ring(g, w);
        }

        // Text boxes: where each goes, and whether it is in view.
        for (area, clip, h) in w.hits.iter().filter(|(a, _, _)| *a != Area::Dialog) {
            if let HitKind::Input { text, .. } = &h.kind {
                let inside = h.r.y >= clip.y && h.r.b() <= clip.b() && *area != Area::Dialog && w.dialog.is_none();
                want.push((h.tag, h.r, text.clone(), inside || h.r.x < -1000.0));
            }
        }
        again = !w.gfx.end();
    });
    fit_edit_font(scale);
    sync_edits(want);
    if let Some(h) = hwnd() {
        unsafe {
            if glide || again {
                SetTimer(Some(h), TIMER_GLIDE, if again { 100 } else { 16 }, None);
            } else {
                let _ = KillTimer(Some(h), TIMER_GLIDE);
            }
        }
        if reading {
            crate::uia::repainted(h);
        }
    }
}

/// What to draw: everything while a screen reader is on (it reads past the bottom edge).
fn view(r: R, reading: bool) -> R {
    if reading { R::new(r.x, r.y - 1e5, r.w, 2e5) } else { r }
}

/// The target the keyboard is on.
fn ring(g: &Gfx, w: &Win) {
    if !w.ring {
        return;
    }
    let Some(i) = index_of(w, w.focus).filter(|i| reachable(w, *i)) else { return };
    let (_, clip, h) = &w.hits[i];
    g.clip(*clip);
    let r = R::new(h.r.x - 2.0, h.r.y - 2.0, h.r.w + 4.0, h.r.h + 4.0);
    g.round_stroke(r, 7.0, WIN, 1.0, 4.0);
    g.round_stroke(r, 7.0, TEXT, 1.0, 2.0);
    g.unclip();
}

/// Create, move, update and remove the real text boxes to match the drawn ones.
fn sync_edits(want: Vec<(u32, R, String, bool)>) {
    let Some(main) = hwnd() else { return };
    let scale = with(|w| w.gfx.scale).unwrap_or(1.0);
    let dialog_edit = with(|w| w.dialog.as_ref().and_then(|d| d.edit)).flatten();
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
    if let (Some(pe), Some((_, r, _, _))) = (dialog_edit, want.iter().find(|w| w.0 == DIALOG_EDIT)) {
        place(pe, *r, true);
    }
    let mut edits = with(|w| std::mem::take(&mut w.edits)).unwrap_or_default();
    let focus = unsafe { GetFocus() };
    // Remove boxes no longer drawn.
    let mut lost = false;
    edits.retain(|e| {
        let keep = want.iter().any(|w| w.0 == e.tag);
        if !keep {
            lost |= e.hwnd == focus;
            unsafe {
                let _ = DestroyWindow(e.hwnd);
            }
        }
        keep
    });
    for (tag, r, text, visible) in want.into_iter().filter(|w| w.0 != DIALOG_EDIT) {
        let idx = match edits.iter().position(|e| e.tag == tag) {
            Some(i) => i,
            None => {
                let h = make_edit(main, &text);
                let name = with(|w| w.hits.iter().find(|(_, _, x)| x.tag == tag).map(|(_, _, x)| x.name.clone())).flatten();
                crate::uia::name_edit(h, &name.unwrap_or_default());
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
        lost |= focus == e.hwnd && !visible;
        place(e.hwnd, r, visible);
    }
    with(|w| w.edits = edits);
    if lost {
        unsafe {
            let _ = SetFocus(Some(main));
        }
    }
}

/// The app's mark: a computer screen and a phone, the pointer on its way across (same
/// shapes as the icon, see `tray::mark_pixels`).
fn logo(g: &Gfx, r: R) {
    g.round(r, 10.0, 0x1c1c1c, 1.0);
    g.round_stroke(r, 10.0, 0x333333, 1.0, 1.0);
    let k = (r.w - 10.0) / 24.0;
    let at = |x: f32, y: f32| (r.x + 5.0 + x * k, r.y + 5.0 + (y - 1.0) * k);
    let rect = |x: f32, y: f32, w: f32, h: f32| {
        let p = at(x, y);
        R::new(p.0, p.1, w * k, h * k)
    };
    g.round_stroke(rect(1.6, 5.1, 13.3, 9.8), 1.8 * k, TEXT, 0.9, 1.5);
    g.round(rect(6.0, 16.2, 4.5, 1.4), 0.7 * k, TEXT, 0.9);
    g.round_stroke(rect(16.2, 6.6, 6.2, 11.3), 1.6 * k, TEXT, 0.9, 1.5);
    let pts: Vec<(f32, f32)> = crate::tray::POINTER.iter().map(|(x, y)| at(12.0 + *x as f32 * 0.68, 9.2 + *y as f32 * 0.68)).collect();
    g.polygon(&pts, None, Some((0x1c1c1c, 1.0, 3.0)));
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
        Page::Effects => {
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
        Page::Settings => {
            ring(8.0, 8.0, 2.4);
            for (a, b) in [((8.0, 1.0), (8.0, 3.5)), ((8.0, 12.5), (8.0, 15.0)), ((1.0, 8.0), (3.5, 8.0)), ((12.5, 8.0), (15.0, 8.0))] {
                ln(a, b);
            }
        }
        Page::Help => {
            ring(8.0, 8.0, 6.5);
            g.text_aligned("?", x, y - 0.5, sans(11.0, 700), c, 1.0, 16.0, Align::Center);
        }
    }
}

fn connected(mt: &Meter) -> String {
    match (mt.connected, mt.total) {
        (_, 0) => "No devices yet".to_string(),
        (c, t) => format!("{c} of {t} connected"),
    }
}

/// The status card: how Bluetooth is and how many devices are here. Pressing it pauses.
fn meter(g: &Gfx, r: R, mt: &Meter, hover: bool, compact: bool) {
    g.round(r, 8.0, if hover { NAV_ON } else { 0x171717 }, 1.0);
    g.round_stroke(r, 8.0, if hover { CTL_LINE } else { 0x262626 }, 1.0, 1.0);
    let c = if !mt.good { BAD } else if mt.paused { MUTED } else { OK };
    // Pause bars, or a play triangle.
    let sign = |x: f32, y: f32| {
        if mt.paused {
            g.polygon(&[(x, y), (x + 9.0, y + 5.5), (x, y + 11.0)], Some((TEXT2, 1.0)), None);
        } else {
            g.fill(R::new(x, y, 3.0, 11.0), TEXT2, 1.0);
            g.fill(R::new(x + 6.0, y, 3.0, 11.0), TEXT2, 1.0);
        }
    };
    if compact {
        g.circle(r.x + 14.0, r.y + 16.0, 3.5, c, 1.0);
        g.text(&mt.connected.to_string(), r.x + 23.0, r.y + 8.0, mono(11.5, 600), TEXT, 1.0, 20.0);
        sign(r.r() - 21.0, r.y + 11.0);
        g.text_aligned(if mt.good { if mt.paused { "Paused" } else { "Ready" } } else { "Problem" }, r.x, r.y + 28.0, sans(10.5, 600), TEXT2, 1.0, r.w, Align::Center);
        return;
    }
    let (x, y) = (r.x + 12.0, r.y + 11.0);
    g.circle(x + 3.5, y + 9.0, 3.5, c, 1.0);
    g.text(&mt.state, x + 14.0, y, sans(12.5, 600), TEXT, 1.0, r.w - 60.0);
    g.text(&connected(mt), x + 14.0, y + 19.0, sans(11.5, 400), MUTED, 1.0, r.w - 60.0);
    sign(r.r() - 24.0, r.cy() - 5.5);
}

// --------------------------------------------------------------- input

/// What a click asks for once the window's state is no longer borrowed.
enum Act {
    None,
    Emit(Event),
    Select { tag: u32, items: Vec<String>, selected: usize, at: (f32, f32) },
    Focus(u32),
    Dialog(bool),
    Go(Page),
}

fn dip(l: LPARAM, scale: f32) -> (f32, f32) {
    let x = (l.0 & 0xFFFF) as i16 as f32;
    let y = ((l.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

/// The target at a point: a control before the row it sits in.
fn hit_at(w: &Win, x: f32, y: f32) -> Option<usize> {
    let dialog = w.dialog.is_some();
    w.hits.iter().position(|(area, clip, h)| (*area == Area::Dialog) == dialog && clip.contains(x, y) && h.r.contains(x, y))
}

fn slider_value(track: R, steps: usize, x: f32) -> usize {
    if steps < 2 {
        return 0;
    }
    let f = ((x - track.x) / track.w).clamp(0.0, 1.0);
    (f * (steps - 1) as f32).round() as usize
}

/// What pressing the target at `i` does.
fn activate(w: &Win, i: usize) -> Act {
    let (area, _, h) = &w.hits[i];
    if *area == Area::Dialog && !matches!(h.kind, HitKind::Input { .. }) {
        return Act::Dialog(h.tag == 1);
    }
    if h.tag >= NAV && (h.tag - NAV) < Page::ALL.len() as u32 {
        return Act::Go(Page::ALL[(h.tag - NAV) as usize]);
    }
    match &h.kind {
        HitKind::Value(v) => Act::Emit(Event::Form(h.tag, *v)),
        HitKind::Select { items, selected } => Act::Select { tag: h.tag, items: items.clone(), selected: *selected, at: (h.r.x, h.r.b() + 2.0) },
        HitKind::Input { .. } => Act::Focus(h.tag),
        HitKind::Slider { .. } => Act::None,
    }
}

fn on_down(x: f32, y: f32) -> Act {
    with(|w| {
        w.ring = false;
        let l = w.lay();
        if w.dialog.is_none()
            && let Some((area, track, thumb, max)) = w.bar(&l)
            && track.contains(x, y)
        {
            let grab = if y >= thumb.y && y < thumb.b() { y - thumb.y } else { thumb.h / 2.0 };
            w.thumb = Some((area, grab));
            drag_thumb(w, y, track, thumb.h, max);
            return Act::None;
        }
        if let Some(i) = hit_at(w, x, y) {
            let key = keys_of(w)[i];
            w.focus = Some(key);
            let h = &w.hits[i].2;
            if let HitKind::Slider { track, steps, .. } = h.kind {
                let v = slider_value(track, steps, x);
                w.slider = Some((h.tag, track, steps, v));
                return Act::Emit(Event::Form(h.tag, v as f64));
            }
            w.press = Some(key);
            return Act::None;
        }
        w.focus = None;
        if w.dialog.is_some() {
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

fn drag_thumb(w: &mut Win, y: f32, track: R, thumb_h: f32, max: f32) {
    let Some((area, grab)) = w.thumb else { return };
    let at = ((y - grab - track.y) / (track.h - thumb_h).max(1.0)).clamp(0.0, 1.0) * max;
    if area == Area::Inspector { w.scroll_insp = at } else { w.scroll_page = at }
}

fn on_up(x: f32, y: f32) -> Act {
    with(|w| {
        if w.thumb.take().is_some() || w.slider.take().is_some() {
            return Act::None;
        }
        if w.canvas_down {
            w.canvas_down = false;
            if let Outcome::Place { id, parent, edge, span } = w.canvas.mouse_up() {
                return Act::Emit(Event::Place { id, parent, edge, span });
            }
            return Act::None;
        }
        let Some(k) = w.press.take() else { return Act::None };
        match hit_at(w, x, y) {
            Some(i) if keys_of(w)[i] == k => activate(w, i),
            _ => Act::None,
        }
    })
    .unwrap_or(Act::None)
}

/// The button was let go somewhere we never heard of, or Windows took the mouse away:
/// whatever was being dragged goes back.
fn abandon() {
    let had = with(|w| {
        let had = w.press.take().is_some() | w.slider.take().is_some() | w.thumb.take().is_some() | std::mem::take(&mut w.canvas_down);
        w.canvas.cancel() | had
    });
    if had == Some(true) {
        invalidate();
    }
}

fn run(act: Act) {
    match act {
        Act::None => {}
        Act::Emit(e) => emit(e),
        Act::Dialog(ok) => finish_dialog(ok),
        Act::Go(p) => go_to(p),
        Act::Focus(tag) => {
            let e = with(|w| if tag == DIALOG_EDIT { w.dialog.as_ref().and_then(|d| d.edit) } else { w.edits.iter().find(|e| e.tag == tag).map(|e| e.hwnd) }).flatten();
            if let Some(e) = e {
                focus_edit(e);
            }
        }
        Act::Select { tag, items, selected, at } => {
            #[cfg(debug_assertions)]
            if crate::system::dry() {
                return crate::drive::offer(tag, items, selected);
            }
            let Some(h) = hwnd() else { return };
            let scale = with(|w| w.gfx.scale).unwrap_or(1.0);
            unsafe {
                let Ok(menu) = CreatePopupMenu() else { return };
                let strs: Vec<HSTRING> = items.iter().map(|s| HSTRING::from(brand(s).replace('&', "&&"))).collect();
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
        WM_PRESS => {
            for k in PRESS.with(|p| std::mem::take(&mut *p.borrow_mut())) {
                press_key(k);
            }
            LRESULT(0)
        }
        WM_GETOBJECT => crate::uia::get_object(h, wp, lp).unwrap_or_else(|| unsafe { DefWindowProcW(h, m, wp, lp) }),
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
            with(|w| w.gfx.release());
            invalidate();
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let s = unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0;
            let work = work_area(h);
            let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            let (w, hh) = (((MIN_W + 16.0) * s) as i32, ((MIN_H + 40.0) * s) as i32);
            mmi.ptMinTrackSize = POINT { x: w.min(work.right - work.left), y: hh.min(work.bottom - work.top) };
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wp.0 & 0xFFFF == 0 {
                let f = unsafe { GetFocus() };
                with(|w| w.caret = if f == h { HWND::default() } else { f });
            } else {
                let back = with(|w| {
                    let c = std::mem::take(&mut w.caret);
                    w.edits.iter().map(|e| e.hwnd).chain(w.dialog.as_ref().and_then(|d| d.edit)).find(|e| *e == c)
                })
                .flatten();
                unsafe {
                    let _ = SetFocus(Some(back.unwrap_or(h)));
                }
            }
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
            let (x, y) = dip(lp, scale());
            let act = on_up(x, y);
            unsafe {
                let _ = ReleaseCapture();
            }
            run(act);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            abandon();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = dip(lp, scale());
            let down = wp.0 & 0x0001 != 0;
            if !down {
                abandon();
            }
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
                if w.thumb.is_some() {
                    if let Some((_, track, thumb, max)) = w.bar(&l) {
                        drag_thumb(w, y, track, thumb.h, max);
                    }
                    return true;
                }
                if let Some((tag, track, steps, last)) = w.slider {
                    let v = slider_value(track, steps, x);
                    if v != last {
                        w.slider = Some((tag, track, steps, v));
                        act = Act::Emit(Event::Form(tag, v as f64));
                    }
                    return false;
                }
                // Only the sidebar shows what the pointer is over.
                let hover = if x < l.side { hit_at(w, x, y).map(|i| keys_of(w)[i]) } else { None };
                let mut repaint = hover != w.hover;
                w.hover = hover;
                if w.page == Page::Arrange && w.dialog.is_none() {
                    let stage = w.stage(&l);
                    if (w.canvas_down || stage.contains(x, y)) && w.canvas.mouse_move(stage, x, y, down && w.canvas_down) {
                        repaint = true;
                    }
                }
                repaint
            });
            run_quietly(act);
            if repaint == Some(true) {
                invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with(|w| {
                w.tracking = false;
                w.hover = None;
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
                if w.dialog.is_some() {
                } else if w.page == Page::Arrange {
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
        WM_TIMER if wp.0 == TIMER_TOAST => {
            unsafe {
                let _ = KillTimer(Some(h), TIMER_TOAST);
            }
            with(|w| w.toast = None);
            invalidate();
            LRESULT(0)
        }
        WM_COMMAND => {
            const EN_KILLFOCUS: u32 = 0x0200;
            const EN_CHANGE: u32 = 0x0300;
            let what = ((wp.0 >> 16) & 0xFFFF) as u32;
            if what == EN_CHANGE && !SETTING_TEXT.with(|s| s.get()) {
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
            if what == EN_KILLFOCUS {
                // A name left empty shows the one that is kept.
                invalidate();
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut _);
            unsafe {
                SetTextColor(dc, bgr(themed(TEXT, true, 1.0)));
                SetBkColor(dc, bgr(themed(CTL, false, 1.0)));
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
            crate::uia::gone(h);
            // Give the memory back: the window is rebuilt next time it opens.
            let _ = STATE.with(|w| w.borrow_mut().take());
            emit(Event::Closed);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

fn run_quietly(act: Act) {
    if !matches!(act, Act::None) {
        run(act);
    }
}
