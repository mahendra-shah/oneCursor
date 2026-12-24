//! See another device's screen in a window on this PC, while its keyboard and mouse are
//! this PC's. The picture comes over the local network, never over Bluetooth:
//!
//! * a computer (Windows, Mac, Linux, ChromeOS) shares it from its browser (`web`);
//! * an Android phone or tablet, or a Windows PC, sends it as to a wireless display
//!   (Miracast, `cast`).
//!
//! iPhones and iPads send their screen by AirPlay only, which Apple licenses to makers
//! of receivers; there is no way for them here.
//!
//! The windows live on a thread of their own, so a busy picture never holds up the
//! pointer or the oneCursor window.

pub mod cast;
mod video;
mod web;

use crate::gfx::{Gfx, R, sans};
use crate::paint::*;
use crate::sheet::{self, Block, Ctl, Field, Hit, Look, Tone};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use video::Frame;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

/// How a device's screen gets here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    Browser,
    Wireless,
}

/// What the app says about a device.
#[derive(Clone, PartialEq, Debug)]
pub struct About {
    pub id: u32,
    /// Its Bluetooth id: its address on the page's server follows from it.
    pub peer: String,
    pub name: String,
    /// The ways that can work for its type, the likeliest first.
    pub ways: Vec<Way>,
    /// Connected over Bluetooth: it can be controlled from the picture.
    pub linked: bool,
    /// The pointer is on it now.
    pub active: bool,
}

/// The kind of computer whose browser should open the page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Windows,
    Mac,
    Linux,
}

/// What the user did in a screen window.
#[derive(Clone, PartialEq, Debug)]
pub enum ScreenEvent {
    Control(u32),
    Back,
    /// Open this address on the device, with its own keyboard shortcuts.
    OpenThere { id: u32, os: Os, url: String },
    Closed(u32),
    Log(String),
}

enum Cmd {
    Open(About),
    About(Vec<About>),
    Close(u32),
    Looks,
    #[cfg(debug_assertions)]
    Dev(String, Sender<String>),
    Quit,
}

/// The screen windows, from the app's side.
pub struct Screens {
    tx: Sender<Cmd>,
    hwnd: isize,
    thread: Option<std::thread::JoinHandle<()>>,
    said: Vec<About>,
}

impl Screens {
    /// `dir`: where the page's certificate is kept.
    pub fn new(dir: PathBuf, on: impl Fn(ScreenEvent) + Send + Sync + 'static) -> Option<Screens> {
        let (tx, rx) = channel();
        let (htx, hrx) = channel();
        let on: Tell = Arc::new(on);
        let thread = std::thread::Builder::new().name("oneCursor screens".into()).spawn(move || run(rx, &htx, dir, on)).ok()?;
        let hwnd = hrx.recv().ok().filter(|h| *h != 0)?;
        Some(Screens { tx, hwnd, thread: Some(thread), said: Vec::new() })
    }

    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_CMD, WPARAM(0), LPARAM(0));
        }
    }

    pub fn open(&mut self, a: About) {
        self.send(Cmd::Open(a));
    }

    /// Devices as they are now (names, connections). Cheap when nothing changed.
    pub fn about(&mut self, v: Vec<About>) {
        if v != self.said {
            self.said = v.clone();
            self.send(Cmd::About(v));
        }
    }

    pub fn close(&self, id: u32) {
        self.send(Cmd::Close(id));
    }

    /// Colours or text size changed.
    pub fn looks(&self) {
        self.send(Cmd::Looks);
    }

    #[cfg(debug_assertions)]
    pub fn dev(&self, c: &str) -> String {
        let (tx, rx) = channel();
        self.send(Cmd::Dev(c.into(), tx));
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or_else(|_| "no answer from the screen windows".into())
    }
}

impl Drop for Screens {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type Tell = Arc<dyn Fn(ScreenEvent) + Send + Sync>;

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum State {
    Starting,
    Waiting,
    Connecting,
    /// The device asks for this number.
    Pin { name: String, pin: String },
    Live,
    Ended,
    Failed(String),
}

/// Where a source puts its pictures and says how it goes. Shared between the source's
/// threads and the window.
pub(crate) struct Feed {
    hwnd: isize,
    next: Mutex<Option<Frame>>,
    spares: Mutex<Vec<Vec<u8>>>,
    state: Mutex<State>,
    told: AtomicBool,
    closed: AtomicBool,
    tell: Tell,
}

impl Feed {
    fn new(hwnd: HWND, tell: Tell) -> Arc<Feed> {
        Arc::new(Feed { hwnd: hwnd.0 as isize, next: Mutex::new(None), spares: Mutex::new(Vec::new()), state: Mutex::new(State::Starting), told: AtomicBool::new(false), closed: AtomicBool::new(false), tell })
    }

    fn poke(&self) {
        if !self.told.swap(true, SeqCst) {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_FEED, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub(crate) fn frame(&self, f: Frame) {
        let old = self.next.lock().ok().and_then(|mut n| n.replace(f));
        if let Some(o) = old {
            self.give_back(o.px);
        }
        self.state(State::Live);
        self.poke();
    }

    pub(crate) fn state(&self, s: State) {
        if let Ok(mut now) = self.state.lock()
            && *now != s
        {
            *now = s;
            self.poke();
        }
    }

    pub(crate) fn log(&self, s: String) {
        (self.tell)(ScreenEvent::Log(s));
    }

    pub(crate) fn now(&self) -> State {
        self.state.lock().map(|s| s.clone()).unwrap_or(State::Ended)
    }

    pub(crate) fn closed(&self) -> bool {
        self.closed.load(SeqCst)
    }

    /// A picture's memory, used again.
    pub(crate) fn spare(&self) -> Vec<u8> {
        self.spares.lock().ok().and_then(|mut s| s.pop()).unwrap_or_default()
    }

    pub(crate) fn give_back(&self, v: Vec<u8>) {
        if let Ok(mut s) = self.spares.lock()
            && s.len() < 3
            && v.capacity() > 0
        {
            s.push(v);
        }
    }
}

impl cast::Out for Feed {
    fn frame(&self, f: Frame) {
        Feed::frame(self, f);
    }

    fn state(&self, s: State) {
        Feed::state(self, s);
    }

    fn log(&self, s: String) {
        Feed::log(self, s);
    }

    fn spare(&self) -> Vec<u8> {
        Feed::spare(self)
    }
}

const WM_CMD: u32 = WM_APP + 40;
const WM_FEED: u32 = WM_APP + 41;
const TIMER: usize = 1;
const BAR: f32 = 46.0;

// What the buttons are, as `sheet` tags.
const T_CONTROL: u32 = 1;
const T_BACK: u32 = 2;
const T_TOP: u32 = 3;
const T_FULL: u32 = 4;
const T_COPY: u32 = 5;
const T_OPEN: u32 = 10; // + Os
const T_WAY: u32 = 20;
const T_FIREWALL: u32 = 21;
const T_AGAIN: u32 = 22;
/// The picture itself.
const T_PICTURE: u32 = 30;

struct View {
    hwnd: HWND,
    gfx: Gfx,
    about: About,
    way: Way,
    feed: Arc<Feed>,
    state: State,
    /// What leads to this PC from there, best first.
    urls: Vec<String>,
    frame: Frame,
    fresh: bool,
    hits: Vec<Hit>,
    press: Option<usize>,
    focus: Option<u32>,
    ring: bool,
    top: bool,
    /// Where the window was before it filled the screen.
    full: Option<WINDOWPLACEMENT>,
    /// Pointer near the top edge in full screen: show the bar.
    bar: bool,
    scroll: f32,
    max_scroll: f32,
    /// Shape of the picture the window was last fitted to.
    fitted: Option<(u32, u32)>,
    resized: bool,
    /// Windows' firewall lets others in.
    open: Option<bool>,
    copied: bool,
    frames: u32,
    /// Test driver: how old pictures are when they arrive (ms), told by the clock in them.
    #[cfg(debug_assertions)]
    lag: Vec<u32>,
}

/// The time (ms, 16 bits) a test page draws as black and white cells along its bottom.
#[cfg(debug_assertions)]
fn clock_in(f: &Frame) -> u32 {
    let y = (f.h * 98 / 100) as usize;
    (0..16).fold(0, |n, i| n << 1 | (f.px[(y * f.w as usize + (f.w as usize * (2 * i + 1) / 32)) * 4 + 1] > 128) as u32)
}

struct Manager {
    rx: Receiver<Cmd>,
    dir: PathBuf,
    tell: Tell,
    views: Vec<View>,
    server: Option<web::Server>,
    cast: Option<(u32, cast::Cast)>,
}

thread_local! {
    static M: RefCell<Option<Manager>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Manager) -> R) -> Option<R> {
    M.with(|m| m.try_borrow_mut().ok().and_then(|mut m| m.as_mut().map(f)))
}

fn with_view<R>(h: HWND, f: impl FnOnce(&mut View) -> R) -> Option<R> {
    with(|m| m.views.iter_mut().find(|v| v.hwnd == h).map(f)).flatten()
}

fn run(rx: Receiver<Cmd>, ready: &Sender<isize>, dir: PathBuf, tell: Tell) {
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED);
    }
    let Ok(hwnd) = crate::tray::hidden_window("oneCursorScreens", Some(manager_proc)) else {
        let _ = ready.send(0);
        return;
    };
    M.with(|m| *m.borrow_mut() = Some(Manager { rx, dir, tell, views: Vec::new(), server: None, cast: None }));
    let _ = ready.send(hwnd.0 as isize);
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let m = M.with(|m| m.borrow_mut().take());
    if let Some(m) = m {
        for v in &m.views {
            v.feed.closed.store(true, SeqCst);
        }
    }
}

unsafe extern "system" fn manager_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_CMD {
        while let Some(Some(c)) = with(|m| m.rx.try_recv().ok()) {
            command(c);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn command(c: Cmd) {
    match c {
        Cmd::Open(a) => {
            let there = with(|m| m.views.iter().find(|v| v.about.id == a.id).map(|v| v.hwnd)).flatten();
            match there {
                Some(h) => front(h),
                None => create(a),
            }
        }
        Cmd::About(list) => {
            let gone = with(|m| {
                let mut gone = Vec::new();
                for v in &mut m.views {
                    match list.iter().find(|a| a.id == v.about.id) {
                        Some(a) if *a != v.about => {
                            if a.name != v.about.name {
                                title(v.hwnd, &a.name);
                            }
                            let ways = std::mem::take(&mut v.about.ways);
                            v.about = About { ways, ..a.clone() };
                            redraw(v.hwnd);
                        }
                        Some(_) => {}
                        None => gone.push(v.hwnd),
                    }
                }
                gone
            });
            for h in gone.unwrap_or_default() {
                close(h);
            }
        }
        Cmd::Close(id) => {
            if let Some(Some(h)) = with(|m| m.views.iter().find(|v| v.about.id == id).map(|v| v.hwnd)) {
                close(h);
            }
        }
        Cmd::Looks => {
            for h in with(|m| m.views.iter().map(|v| v.hwnd).collect::<Vec<_>>()).unwrap_or_default() {
                title_bar(h);
                redraw(h);
            }
        }
        #[cfg(debug_assertions)]
        Cmd::Dev(c, tx) => {
            let _ = tx.send(dev(&c));
        }
        Cmd::Quit => {
            for h in with(|m| m.views.iter().map(|v| v.hwnd).collect::<Vec<_>>()).unwrap_or_default() {
                close(h);
            }
            unsafe { PostQuitMessage(0) };
        }
    }
}

fn close(h: HWND) {
    unsafe {
        let _ = DestroyWindow(h);
    }
}

fn redraw(h: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
    }
}

fn front(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

fn title(h: HWND, name: &str) {
    unsafe {
        let _ = SetWindowTextW(h, &HSTRING::from(&*crate::gfx::brand(&format!("{name} — oneCursor"))));
    }
}

fn title_bar(h: HWND) {
    let dark = windows::core::BOOL::from(theme() == Theme::Dark);
    let c = themed(SIDE, false, 1.0);
    let caption = if theme() == Theme::Contrast { COLORREF(0xFFFF_FFFF) } else { COLORREF((c & 0xff) << 16 | c & 0xff00 | c >> 16 & 0xff) };
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWINDOWATTRIBUTE(20), &dark as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWINDOWATTRIBUTE(35), &caption as *const _ as _, 4);
    }
}

fn work_area(h: HWND) -> (RECT, RECT) {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi);
    }
    (mi.rcWork, mi.rcMonitor)
}

fn create(a: About) {
    let made = unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let class = w!("oneCursorScreen");
        let icon = LoadImageW(Some(inst.into()), windows::core::PCWSTR(std::ptr::without_provenance(1)), IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED).map(|i| HICON(i.0)).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(view_proc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: icon,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc); // Does nothing the second time.
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY), &mut mi);
        let (r, n) = (mi.rcWork, with(|m| m.views.len()).unwrap_or(0) as i32);
        let k = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as f32 / 96.0 * crate::gfx::zoom().min(1.4);
        let (ww, wh) = (((880.0 * k) as i32).min((r.right - r.left) * 9 / 10), ((660.0 * k) as i32).min((r.bottom - r.top) * 9 / 10));
        let (x, y) = (r.left + (r.right - r.left - ww) / 2 + n * 32, r.top + (r.bottom - r.top - wh) / 2 + n * 32);
        let (x, y) = if crate::system::dry() { (-20_000, -20_000) } else { (x, y) };
        CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WS_OVERLAPPEDWINDOW, x, y, ww, wh, None, None, Some(inst.into()), None)
    };
    let Ok(hwnd) = made else { return };
    let Ok(mut gfx) = Gfx::for_video(hwnd) else { return close(hwnd) };
    title(hwnd, &a.name);
    title_bar(hwnd);
    gfx.resize();
    let way = a.ways.first().copied().unwrap_or(Way::Browser);
    let id = a.id;
    with(|m| {
        let feed = Feed::new(hwnd, m.tell.clone());
        m.views.push(View {
            hwnd, gfx, about: a, way, feed, state: State::Starting, urls: Vec::new(), frame: Frame::default(), fresh: false, hits: Vec::new(), press: None, focus: None, ring: false, top: false,
            full: None, bar: false, scroll: 0.0, max_scroll: 0.0, fitted: None, resized: false, open: None, copied: false, frames: 0,
            #[cfg(debug_assertions)]
            lag: Vec::new(),
        });
        m.begin(id);
    });
    unsafe {
        SetTimer(Some(hwnd), TIMER, 1000, None);
        let _ = ShowWindow(hwnd, if crate::system::dry() { SW_SHOWNOACTIVATE } else { SW_SHOW });
        if !crate::system::dry() {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

impl Manager {
    fn log(&self, s: String) {
        (self.tell)(ScreenEvent::Log(s));
    }

    /// Start listening for device `id`'s screen, in the way chosen.
    fn begin(&mut self, id: u32) {
        let Some(i) = self.views.iter().position(|v| v.about.id == id) else { return };
        let tell = self.tell.clone();
        let v = &mut self.views[i];
        v.feed.closed.store(true, SeqCst);
        v.feed = Feed::new(v.hwnd, tell);
        v.state = State::Starting;
        v.gfx.forget_picture();
        (v.frame, v.fresh, v.frames, v.urls, v.open) = (Frame::default(), false, 0, Vec::new(), None);
        let (peer, name, way, feed) = (v.about.peer.clone(), v.about.name.clone(), v.way, v.feed.clone());
        ask_firewall(v.hwnd, feed.clone(), way == Way::Wireless);
        if way == Way::Browser {
            if self.server.is_none() {
                match web::Server::start(&self.dir) {
                    Ok(s) => {
                        self.log("screen page: on the local network".into());
                        self.server = Some(s);
                    }
                    Err(e) => {
                        self.log(format!("screen page: {e}"));
                        feed.state(State::Failed(format!("This PC can't offer its page ({e}).")));
                    }
                }
            }
            if let Some(s) = &self.server {
                let urls = s.expect(&peer, &name, feed.clone());
                feed.state(if urls.is_empty() { State::Failed("This PC isn't on a network. Connect it to the same Wi-Fi or cable network as the other device, then try again.".into()) } else { State::Waiting });
                self.views[i].urls = urls;
            }
        } else {
            match &self.cast {
                Some((other, _)) if *other != id => feed.state(State::Failed("Another window here is already a wireless display, and there can be only one. Close it, then try again.".into())),
                _ if crate::system::dry() && crate::system::dev_env("ONECURSOR_CAST").is_none() => feed.state(State::Waiting),
                _ => {
                    self.cast = None;
                    self.cast = Some((id, cast::Cast::start(feed)));
                }
            }
        }
        redraw(self.views[i].hwnd);
    }

    /// Stop listening for device `id`.
    fn finish(&mut self, id: u32) {
        let Some(v) = self.views.iter().find(|v| v.about.id == id) else { return };
        v.feed.closed.store(true, SeqCst);
        if let Some(s) = &self.server {
            s.forget(&v.about.peer);
            if s.idle() {
                self.server = None;
            }
        }
        if self.cast.as_ref().is_some_and(|(c, _)| *c == id) {
            self.cast = None;
        }
    }
}

/// Find out whether the firewall lets the other device in (this takes a moment, so on a
/// thread of its own); the window hears of it as `WM_FEED`. `provoke`: have Windows ask
/// the user now, if it hasn't yet, rather than when a picture is already on its way.
/// (The page's server listens anyway, which does the same.)
fn ask_firewall(h: HWND, feed: Arc<Feed>, provoke: bool) {
    let h = h.0 as isize;
    let _ = std::thread::Builder::new().name("oneCursor firewall".into()).spawn(move || unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let open = firewall_lets_in();
        if feed.closed() {
            return;
        }
        if let Some(ok) = open {
            let _ = PostMessageW(Some(HWND(h as _)), WM_FEED, WPARAM(1 + ok as usize), LPARAM(0));
        } else if provoke && let Ok(l) = std::net::TcpListener::bind(("0.0.0.0", 0)) {
            // Windows asks when a program starts to listen.
            std::thread::sleep(std::time::Duration::from_secs(2));
            drop(l);
        }
    });
}

/// Does Windows' firewall let other computers reach this program? `None`: it has no
/// opinion yet (Windows asks the user the first time).
fn firewall_lets_in() -> Option<bool> {
    use windows::Win32::NetworkManagement::WindowsFirewall::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDispatch};
    use windows::Win32::System::Ole::IEnumVARIANT;
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::Interface;
    if crate::system::dry() {
        return Some(true);
    }
    let exe = std::env::current_exe().ok()?.to_string_lossy().to_lowercase();
    unsafe {
        let p: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).ok()?;
        let now = p.CurrentProfileTypes().ok()?;
        let on = [NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC].iter().any(|t| now & t.0 != 0 && p.get_FirewallEnabled(*t).is_ok_and(|b| b.as_bool()));
        if !on {
            return Some(true);
        }
        let all: IEnumVARIANT = p.Rules().ok()?._NewEnum().ok()?.cast().ok()?;
        let mut answer = None;
        loop {
            let (mut v, mut n) = ([VARIANT::default()], 0);
            if all.Next(&mut v, &mut n).is_err() || n == 0 {
                return answer;
            }
            let Ok(r) = IDispatch::try_from(&v[0]).and_then(|d| d.cast::<INetFwRule>()) else { continue };
            let ours = r.ApplicationName().is_ok_and(|a| a.to_string().to_lowercase() == exe)
                && r.Direction().is_ok_and(|d| d == NET_FW_RULE_DIR_IN)
                && r.Enabled().is_ok_and(|e| e.as_bool())
                && r.Profiles().is_ok_and(|p| p & now != 0);
            if ours {
                // A rule that blocks beats any that allows.
                if r.Action().is_ok_and(|a| a == NET_FW_ACTION_BLOCK) {
                    return Some(false);
                }
                answer = Some(true);
            }
        }
    }
}

// ------------------------------------------------------------ what a window shows

fn button(title: &str, tag: u32, look: Look) -> Ctl {
    Ctl::Button { title: title.into(), tag, look }
}

impl View {
    fn live(&self) -> bool {
        self.gfx.has_picture() && self.state == State::Live
    }

    /// Before there is a picture: what to do.
    fn blocks(&self) -> Vec<Block> {
        let (name, pc) = (&self.about.name, std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this PC".into()));
        let mut v = vec![Block::Title { text: format!("See {name} here"), sub: "Its screen in this window, while you control it from this PC".into(), dot: None }];
        match &self.state {
            State::Failed(why) => v.push(Block::Banner { text: "That didn't work".into(), sub: why.clone(), tone: Tone::Attention, ctls: vec![button("Try again", T_AGAIN, Look::Normal)] }),
            State::Ended => v.push(Block::Banner { text: "The picture ended".into(), sub: "Sharing was stopped there, or the connection was lost. Start it again the same way.".into(), tone: Tone::Quiet, ctls: Vec::new() }),
            State::Pin { name, pin } => v.push(Block::Banner { text: format!("Type {pin} on {}", if name.is_empty() { "the device" } else { name }), sub: "It asks for this number to be sure it found the right display.".into(), tone: Tone::Live, ctls: Vec::new() }),
            State::Connecting => v.push(Block::Banner { text: "Connecting…".into(), sub: "The picture appears here in a moment.".into(), tone: Tone::Live, ctls: Vec::new() }),
            _ => {}
        }
        if self.open == Some(false) {
            v.push(Block::Banner {
                text: "Windows Firewall keeps other devices out".into(),
                sub: "Press the button, then “Change settings”, and tick both boxes beside oneCursor. Then come back here.".into(),
                tone: Tone::Attention,
                ctls: vec![button("Open firewall settings", T_FIREWALL, Look::Normal)],
            });
        }
        let ask = if self.open == Some(true) { "" } else { " The first time, Windows may ask here whether to let oneCursor through its firewall: allow it." };
        match self.way {
            Way::Browser => {
                if let Some(u) = self.urls.first() {
                    v.push(Block::Heading(format!("1. Open this page on {name}")));
                    v.push(Block::Stats(vec![(u.clone(), "Type it in its browser: Chrome, Edge, Firefox or Safari".into())]));
                    let mut b = Vec::new();
                    if self.about.linked {
                        b.extend([("It's a Windows PC", Os::Windows), ("It's a Mac", Os::Mac), ("It's Linux", Os::Linux)].map(|(t, o)| button(t, T_OPEN + o as u32, Look::Normal)));
                    }
                    b.push(button(if self.copied { "Copied" } else { "Copy address" }, T_COPY, Look::Normal));
                    if self.about.linked {
                        v.push(Block::Note("Or let oneCursor open it there for you, with that computer's own shortcuts. What is it?".into()));
                    }
                    v.push(Block::Buttons(b));
                    v.push(Block::Heading("2. Go past the warning".into()));
                    v.push(Block::Note("The browser says the connection isn't private. That is because the page comes straight from this PC and not from the internet. Choose Advanced, then Proceed (in Firefox: Accept the Risk; in Safari: Show Details, then visit this website).".into()));
                    v.push(Block::Heading("3. Press “Share this screen” there".into()));
                    v.push(Block::Note("Choose the whole screen. Its picture then replaces these steps.".into()));
                    let more = if self.urls.len() > 1 { format!(" If the page doesn't open, try {}.", self.urls[1..].join(" or ")) } else { String::new() };
                    v.push(Block::Note(format!("Both must be on the same network.{ask}{more}")));
                }
                if self.about.ways.contains(&Way::Wireless) {
                    v.push(Block::Group(vec![Field::new("An easier way for a Windows PC", vec![button("Use Win+K instead", T_WAY, Look::Normal)]).note("It sends its screen as to a wireless display, with no browser")]));
                }
            }
            Way::Wireless => {
                let android = Block::Steps(vec![
                    ("Open the quick settings".into(), format!("On {name}, swipe down from the top with two fingers.")),
                    ("Find screen sharing".into(), "It is called Smart View, Cast, Screen Cast, Wireless projection or Screen mirroring.".into()),
                    (format!("Choose {pc}"), "Agree if it asks. The picture then replaces these steps.".into()),
                ]);
                let windows = Block::Steps(vec![
                    ("Press Win+K".into(), format!("On {name}, with its own keyboard, or move the pointer there first.")),
                    (format!("Choose {pc}"), "The picture then replaces these steps.".into()),
                    ("Show the same screen".into(), "Press Win+P there and choose Duplicate, or this becomes a second screen.".into()),
                ]);
                let computer = self.about.ways.contains(&Way::Browser);
                v.push(if computer { windows } else { android });
                v.push(Block::Note(if computer {
                    format!("Windows 10 or 11, with Wi-Fi switched on. Both must be near each other.{ask}")
                } else {
                    format!("Wi-Fi must be switched on at both. Samsung, Xiaomi, OnePlus, Oppo, Vivo and many others can do it. Google Pixel phones can't: they send their screen only to Chromecast.{ask}")
                }));
                if computer {
                    v.push(Block::Group(vec![Field::new("A Mac, Linux, or it isn't listed?", vec![button("Use its browser", T_WAY, Look::Normal)])]));
                }
            }
        }
        v
    }

    fn bar_ctls(&self) -> Vec<Ctl> {
        let mut v = Vec::new();
        if self.about.active {
            v.push(button("Back to this PC", T_BACK, Look::Normal));
        } else if self.about.linked {
            v.push(button("Control it", T_CONTROL, if self.live() { Look::Primary } else { Look::Normal }));
        }
        if self.live() {
            v.push(button(if self.top { "On top ✓" } else { "Keep on top" }, T_TOP, Look::Normal));
            v.push(button(if self.full.is_some() { "Leave full screen" } else { "Full screen" }, T_FULL, Look::Normal));
        }
        v
    }

    fn status(&self) -> (String, u32) {
        if self.about.active {
            return ("You are on it. Press left Ctrl three times to come back".into(), AMBER);
        }
        match &self.state {
            State::Live if self.about.linked => ("Live. Click the picture to control it".into(), OK),
            State::Live => ("Live. To control it too, connect it over Bluetooth".into(), OK),
            State::Starting => ("Starting…".into(), MUTED),
            State::Waiting => ("Waiting for its screen".into(), MUTED),
            State::Connecting | State::Pin { .. } => ("Connecting…".into(), AMBER),
            State::Ended => ("The picture ended".into(), MUTED),
            State::Failed(_) => ("Not working".into(), BAD),
        }
    }

    /// Where the picture goes in the space `r`.
    fn place(&self, r: R) -> R {
        let (w, h) = (self.frame.w.max(1) as f32, self.frame.h.max(1) as f32);
        let k = (r.w / w).min(r.h / h);
        R::new(r.x + (r.w - w * k) / 2.0, r.y + (r.h - h * k) / 2.0, w * k, h * k)
    }

    fn paint(&mut self) -> bool {
        if (self.fresh || self.state == State::Live && !self.gfx.has_picture()) && self.frame.w > 0 {
            self.gfx.set_picture(self.frame.w, self.frame.h, &self.frame.px);
            self.fresh = false;
        }
        if !self.gfx.begin() {
            return false;
        }
        let g = &self.gfx;
        let (w, h) = g.size();
        let live = self.live();
        let bar = !live || self.full.is_none() || self.bar;
        let over = self.full.is_some() && live;
        let mut hits = Vec::new();
        let ctls = self.bar_ctls();
        let cw = sheet::row_width(g, &ctls);
        if live {
            as_is(|| g.fill(R::new(0.0, 0.0, w, h), 0x000000, 1.0));
            let area = if over { R::new(0.0, 0.0, w, h) } else { R::new(0.0, BAR, w, (h - BAR).max(1.0)) };
            let at = self.place(area);
            g.draw_picture(at);
            if self.about.active {
                g.round_stroke(at, 0.0, AMBER, 1.0, 2.0);
            }
        } else {
            g.clear(WIN);
            let b = self.blocks();
            let bw = (w - 48.0).clamp(200.0, 620.0);
            let x = ((w - bw) / 2.0).max(24.0);
            let total: f32 = b.iter().enumerate().map(|(i, b)| sheet::block_h(g, b, bw, i == 0)).sum::<f32>() + 48.0;
            self.max_scroll = (total - (h - BAR)).max(0.0);
            self.scroll = self.scroll.clamp(0.0, self.max_scroll);
            let view = R::new(0.0, BAR, w, (h - BAR).max(1.0));
            g.clip(view);
            sheet::paint(g, &b, x, BAR + 24.0 - self.scroll, bw, &mut hits, self.press, view);
            g.unclip();
            hits.retain(|h| h.r.b() > view.y + 4.0 && h.r.y < view.b() - 4.0);
            if self.max_scroll > 0.0 {
                let th = (view.h * view.h / total).max(24.0);
                g.round(R::new(w - 8.0, view.y + (view.h - th) * self.scroll / self.max_scroll, 5.0, th), 2.5, CTL_LINE, 0.8);
            }
        }
        let at_picture = hits.len();
        if bar {
            g.fill(R::new(0.0, 0.0, w, BAR), SIDE, 1.0);
            g.line(0.0, BAR - 0.5, w, BAR - 0.5, SIDE_LINE, 1.0, 1.0);
            let (s, c) = self.status();
            g.circle(20.0, BAR / 2.0, 4.0, c, 1.0);
            g.text(&s, 32.0, BAR / 2.0 - 9.0, sans(12.5, 600), TEXT, 1.0, w - cw - 60.0);
            if !ctls.is_empty() {
                let p = self.press.and_then(|p| p.checked_sub(at_picture));
                let mut mine = Vec::new();
                sheet::paint(g, &[Block::Buttons(ctls)], w - cw - 12.0, (BAR - 28.0) / 2.0 - 14.0, cw + 1.0, &mut mine, p, R::new(0.0, 0.0, w, BAR));
                // The bar is over everything else.
                mine.append(&mut hits);
                hits = mine;
            }
        }
        if live && self.about.linked && !self.about.active {
            let from = if bar { BAR } else { 0.0 };
            hits.push(Hit::new(R::new(0.0, from, w, h - from), T_PICTURE, 0.0, "Control it", sheet::Role::Button));
        }
        if self.ring && let Some(h) = self.focus.and_then(|f| hits.iter().find(|h| h.tag == f)) {
            g.round_stroke(h.r.inset(-3.0, -3.0), 8.0, TEXT, 1.0, 2.0);
        }
        self.hits = hits;
        self.gfx.end()
    }

    /// The window takes the shape of the picture the first time, and when a phone is
    /// turned; after that it is the user's.
    fn fit(&mut self) -> Option<R> {
        let (w, h) = (self.frame.w, self.frame.h);
        let turned = self.fitted.is_none_or(|(a, b)| (a > b) != (w > h));
        if self.full.is_some() || w == 0 || !turned || unsafe { IsZoomed(self.hwnd) }.as_bool() || (self.resized && self.fitted.is_none()) {
            self.fitted.get_or_insert((w, h));
            return None;
        }
        self.fitted = Some((w, h));
        unsafe {
            let ((work, _), k) = (work_area(self.hwnd), GetDpiForWindow(self.hwnd).max(96) as f32 / 96.0);
            let (mut o, mut c) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(self.hwnd, &mut o);
            let _ = GetClientRect(self.hwnd, &mut c);
            let bar = BAR * self.gfx.scale;
            let (fw, fh) = ((o.right - o.left - c.right) as f32, (o.bottom - o.top - c.bottom) as f32 + bar);
            let (rw, rh) = ((work.right - work.left) as f32 * 0.78 - fw, (work.bottom - work.top) as f32 * 0.86 - fh);
            let s = (rw / w as f32).min(rh / h as f32).min(k.max(1.0));
            let (nw, nh) = (((w as f32 * s).max(460.0 * k) + fw) as i32, (h as f32 * s + fh) as i32);
            let x = (o.left + (o.right - o.left - nw) / 2).clamp(work.left, (work.right - nw).max(work.left));
            let y = (o.top + (o.bottom - o.top - nh) / 2).clamp(work.top, (work.bottom - nh).max(work.top));
            Some(R::new(x as f32, y as f32, nw as f32, nh as f32))
        }
    }
}

// ------------------------------------------------------------ what the user does

fn full_screen(h: HWND) {
    let now = with_view(h, |v| {
        v.bar = false;
        v.full.take()
    });
    unsafe {
        match now {
            Some(Some(p)) => {
                SetWindowLongPtrW(h, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
                let _ = SetWindowPlacement(h, &p);
                let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
            }
            Some(None) => {
                let mut p = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(h, &mut p);
                with_view(h, |v| v.full = Some(p));
                let (_, r) = work_area(h);
                SetWindowLongPtrW(h, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_FRAMECHANGED);
            }
            None => {}
        }
    }
    redraw(h);
}

fn act(h: HWND, tag: u32) {
    let Some((tell, id, url)) = with(|m| m.views.iter().find(|v| v.hwnd == h).map(|v| (m.tell.clone(), v.about.id, v.urls.first().cloned()))).flatten() else { return };
    match tag {
        T_CONTROL | T_PICTURE => tell(ScreenEvent::Control(id)),
        T_BACK => tell(ScreenEvent::Back),
        T_TOP => {
            let top = with_view(h, |v| {
                v.top = !v.top;
                v.top
            });
            unsafe {
                let _ = SetWindowPos(h, Some(if top == Some(true) { HWND_TOPMOST } else { HWND_NOTOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        T_FULL => full_screen(h),
        T_COPY => {
            if let Some(u) = url
                && (crate::system::dry() || crate::system::set_clipboard_text(h, &u))
            {
                with_view(h, |v| v.copied = true);
            }
        }
        T_WAY => {
            with(|m| {
                m.finish(id);
                if let Some(v) = m.views.iter_mut().find(|v| v.about.id == id) {
                    v.way = if v.way == Way::Browser { Way::Wireless } else { Way::Browser };
                    v.scroll = 0.0;
                }
                m.begin(id);
            });
        }
        T_AGAIN => {
            with(|m| {
                m.finish(id);
                m.begin(id);
            });
        }
        T_FIREWALL => crate::system::open_firewall_apps(),
        _ => {
            if let (Some(url), Some(os)) = (url, [Os::Windows, Os::Mac, Os::Linux].into_iter().find(|o| T_OPEN + *o as u32 == tag)) {
                tell(ScreenEvent::OpenThere { id, os, url });
            }
        }
    }
    redraw(h);
}

fn point(h: HWND, l: LPARAM) -> Option<(f32, f32)> {
    let (x, y) = ((l.0 & 0xffff) as i16 as f32, (l.0 >> 16 & 0xffff) as i16 as f32);
    with_view(h, |v| (x / v.gfx.scale, y / v.gfx.scale))
}

fn hit(h: HWND, l: LPARAM) -> Option<usize> {
    let (x, y) = point(h, l)?;
    with_view(h, |v| v.hits.iter().position(|t| t.r.contains(x, y))).flatten()
}

/// The keyboard goes to the next (or previous) button.
fn step(h: HWND, back: bool) {
    with_view(h, |v| {
        let tags: Vec<u32> = v.hits.iter().map(|h| h.tag).collect();
        let n = tags.len();
        if n == 0 {
            return;
        }
        let i = v.focus.and_then(|f| tags.iter().position(|t| *t == f));
        v.focus = Some(tags[match (i, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        }]);
        v.ring = true;
    });
    redraw(h);
}

fn scroll(h: HWND, by: f32) {
    with_view(h, |v| v.scroll = (v.scroll + by).clamp(0.0, v.max_scroll));
    redraw(h);
}

fn on_feed(h: HWND, firewall: usize) {
    let fit = with_view(h, |v| {
        let mut fit = None;
        if firewall > 0 {
            v.open = Some(firewall == 2);
            return None;
        }
        v.feed.told.store(false, SeqCst);
        let was = std::mem::replace(&mut v.state, v.feed.state.lock().map(|s| s.clone()).unwrap_or(State::Ended));
        if let Some(f) = v.feed.next.lock().ok().and_then(|mut n| n.take()) {
            let old = std::mem::replace(&mut v.frame, f);
            v.feed.give_back(old.px);
            v.fresh = true;
            v.frames += 1;
            #[cfg(debug_assertions)]
            if crate::system::dry() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u32);
                v.lag.push(now.wrapping_sub(clock_in(&v.frame)) & 0xffff);
            }
            if v.frames == 1 {
                v.feed.log(format!("screen of a device: first picture, {}×{}", v.frame.w, v.frame.h));
            }
            fit = v.fit();
        }
        if was == State::Live && v.state != State::Live {
            v.feed.log("screen of a device: ended".into());
            v.gfx.forget_picture();
            (v.frame, v.frames) = (Frame::default(), 0);
        }
        fit
    });
    if let Some(Some(r)) = fit {
        let keep = if crate::system::dry() { SWP_NOMOVE } else { SET_WINDOW_POS_FLAGS(0) };
        unsafe {
            let _ = SetWindowPos(h, None, r.x as i32, r.y as i32, r.w as i32, r.h as i32, SWP_NOZORDER | SWP_NOACTIVATE | keep);
        }
    }
    // A full screen of steps would be odd: back to a window when the picture ends.
    if with_view(h, |v| v.full.is_some() && v.state != State::Live) == Some(true) {
        full_screen(h);
    }
    redraw(h);
}

unsafe extern "system" fn view_proc(h: HWND, m: u32, wp: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(h, &mut ps);
                if with_view(h, View::paint) == Some(false) {
                    // The surface was lost: once more, a little later.
                    SetTimer(Some(h), TIMER + 1, 100, None);
                }
                let _ = EndPaint(h, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_FEED => {
            on_feed(h, wp.0);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER + 1 {
                unsafe {
                    let _ = KillTimer(Some(h), TIMER + 1);
                }
                redraw(h);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            with_view(h, |v| v.gfx.resize());
            redraw(h);
            LRESULT(0)
        }
        WM_ACTIVATE if wp.0 & 0xffff != 0 => {
            // Back from the firewall's settings, or this PC changed networks meanwhile.
            with(|m| {
                let Some(v) = m.views.iter_mut().find(|v| v.hwnd == h && v.state != State::Live) else { return };
                if v.open != Some(true) {
                    ask_firewall(h, v.feed.clone(), false);
                }
                if let (Way::Browser, Some(s), false) = (v.way, &m.server, v.urls.is_empty()) {
                    v.urls = s.urls(&v.about.peer);
                }
            });
            redraw(h);
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            with_view(h, |v| v.resized = true);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            unsafe {
                let k = GetDpiForWindow(h).max(96) as i32;
                (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 480 * k / 96, y: 320 * k / 96 };
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            unsafe {
                let r = *(l.0 as *const RECT);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some((_, y)) = point(h, l) {
                let changed = with_view(h, |v| {
                    let bar = y < if v.bar { BAR + 8.0 } else { 6.0 };
                    v.full.is_some() && std::mem::replace(&mut v.bar, bar) != bar
                });
                if changed == Some(true) {
                    redraw(h);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR if (l.0 & 0xffff) as u32 == HTCLIENT => {
            unsafe {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(h, &mut p);
                let at = LPARAM((p.y as u16 as u32 as isize) << 16 | p.x as u16 as isize);
                SetCursor(LoadCursorW(None, if hit(h, at).is_some() { IDC_HAND } else { IDC_ARROW }).ok());
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let i = hit(h, l);
            with_view(h, |v| {
                v.press = i;
                v.ring = false;
                v.focus = i.map(|i| v.hits[i].tag);
            });
            unsafe { SetCapture(h) };
            redraw(h);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            let i = hit(h, l);
            let tag = with_view(h, |v| v.press.take().filter(|p| Some(*p) == i).and_then(|i| v.hits.get(i).map(|h| h.tag))).flatten();
            redraw(h);
            if let Some(t) = tag {
                act(h, t);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            scroll(h, -((wp.0 >> 16) as u16 as i16 as f32) / 120.0 * 48.0);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let k = VIRTUAL_KEY(wp.0 as u16);
            match k {
                VK_TAB => step(h, unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0),
                VK_RETURN | VK_SPACE => {
                    if let Some(Some(t)) = with_view(h, |v| v.focus.filter(|f| v.hits.iter().any(|h| h.tag == *f))) {
                        act(h, t);
                    }
                }
                VK_F11 => full_screen(h),
                VK_ESCAPE if with_view(h, |v| v.full.is_some()) == Some(true) => full_screen(h),
                VK_DOWN => scroll(h, 48.0),
                VK_UP => scroll(h, -48.0),
                VK_NEXT => scroll(h, 300.0),
                VK_PRIOR => scroll(h, -300.0),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            close(h);
            LRESULT(0)
        }
        WM_DESTROY => {
            let gone = with(|m| {
                let i = m.views.iter().position(|v| v.hwnd == h)?;
                let id = m.views[i].about.id;
                m.finish(id);
                let v = m.views.remove(i);
                Some((m.tell.clone(), id, v))
            });
            if let Some(Some((tell, id, v))) = gone {
                drop(v);
                tell(ScreenEvent::Closed(id));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, l) },
    }
}

/// The test driver: `list`, `snap ID FILE`, `tap ID TAG`, `play ID FILE` (as if it came
/// from a wireless display).
#[cfg(debug_assertions)]
fn dev(c: &str) -> String {
    let w: Vec<&str> = c.splitn(3, ' ').collect();
    let id = w.get(1).and_then(|i| i.parse::<u32>().ok());
    let h = with(|m| m.views.iter().find(|v| Some(v.about.id) == id).map(|v| v.hwnd)).flatten();
    match (w[0], h, w.get(2)) {
        ("list", _, _) => with(|m| {
            m.views
                .iter()
                .map(|v| {
                    let hits = v.hits.iter().map(|h| format!("{}={}", h.tag, h.name)).collect::<Vec<_>>().join(", ");
                    format!("#{} {:?} {:?} {}x{} frames={} {} [{hits}]", v.about.id, v.way, v.state, v.frame.w, v.frame.h, v.frames, v.urls.join(" "))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default(),
        ("lag", Some(h), _) => with_view(h, |v| {
            let mut l = std::mem::take(&mut v.lag);
            l.sort();
            if l.is_empty() { "none".into() } else { format!("{} pictures, median {} ms, 95 of 100 below {} ms, worst {} ms", l.len(), l[l.len() / 2], l[l.len() * 95 / 100], l[l.len() - 1]) }
        })
        .unwrap_or_default(),
        ("snap", Some(h), Some(f)) => {
            unsafe {
                let _ = UpdateWindow(h);
            }
            format!("picture {f}: {}", if crate::snapshot::save(h, std::path::Path::new(f)) { "saved" } else { "FAILED" })
        }
        ("tap", Some(h), Some(t)) => {
            act(h, t.parse().unwrap_or(0));
            String::new()
        }
        ("close", Some(h), _) => {
            unsafe {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            String::new()
        }
        ("size", Some(h), Some(s)) => {
            let n: Vec<i32> = s.split(' ').filter_map(|n| n.parse().ok()).collect();
            unsafe {
                let _ = SetWindowPos(h, None, 0, 0, n[0], n[1], SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            String::new()
        }
        ("show", Some(h), Some(f)) => match (with_view(h, |v| v.feed.clone()), std::fs::read(f)) {
            (Some(feed), Ok(d)) => match video::jpeg(&d, &mut Vec::new()) {
                Ok(p) => {
                    feed.frame(p);
                    String::new()
                }
                Err(e) => format!("FAILED: {e}"),
            },
            _ => "FAILED: no such picture".into(),
        },
        ("play", Some(h), Some(f)) => {
            let feed = with_view(h, |v| v.feed.clone());
            let url = windows::Foundation::Uri::CreateUri(&HSTRING::from(*f));
            let made = url.and_then(|u| windows::Media::Core::MediaSource::CreateFromUri(&u)).and_then(|s| {
                use windows::core::Interface;
                cast::Player::new(&s.cast()?, feed.ok_or_else(windows::core::Error::empty)?, || {})
            });
            match made {
                Ok(p) => {
                    std::mem::forget(p);
                    String::new()
                }
                Err(e) => format!("FAILED: {e}"),
            }
        }
        _ => format!("can't do `{c}`"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_firewall_question_is_answered() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        // Whatever the answer: it must come, and quickly enough for a window that waits.
        let t = std::time::Instant::now();
        println!("dry: {}, answer: {:?} in {:?}", crate::system::dry(), super::firewall_lets_in(), t.elapsed());
        assert!(t.elapsed().as_secs() < 20);
    }
}
