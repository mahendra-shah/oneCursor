//! oneCursor for Windows.
//!
//!   onecursor              tray app: control every paired device by pushing past its edge
//!   onecursor --login      the same, started at sign-in (no window)
//!   onecursor doctor       Bluetooth adapter, displays and files
//!   onecursor quit         stop the running copy
//!
//! Two threads: the core thread (`core.rs`) owns input, the engine and Bluetooth;
//! this, the main thread, owns the tray (and the window). They talk through
//! channels, each side waking the other with a posted message.

#[macro_use]
mod macros {
    macro_rules! log {
        ($($t:tt)*) => { crate::win::log::line(&format!($($t)*)) };
    }
}

mod core;
mod log;

use oc_engine::{Point, Rect, Side};
use oc_windows::arrange::{Event, Model, Page};
use oc_windows::feedback::{self, Animator, Look};
use oc_windows::peripheral::PeripheralEvent;
use oc_windows::tray::{self, MenuEntry, Status, Tray, WM_TRAY};
use oc_windows::{cursor, display, system, window};
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// To the core thread.
pub enum ToCore {
    Bt(PeripheralEvent),
    Menu(u32),
    /// Something happened in the oneCursor window.
    Window(Event),
}

/// To the main (UI) thread.
pub enum ToUi {
    Status { status: Status, tip: String, menu: Vec<MenuEntry> },
    /// What the window shows (sent while it is open, after every change).
    Model(Model),
    /// Open the window (on this page), or bring it to the front.
    Show(Option<Page>),
    /// Ask for a line of text; the answer comes back as `Event::Text(tag, text)`.
    Prompt { title: String, message: String, default: String, ok: String, tag: u32 },
    /// A message box (diagnostics, explanations).
    Info { title: String, message: String },
    /// Put the caret in the window's input with this tag and open the Windows
    /// emoji panel (it types into that input).
    EmojiPanel(u32),
    /// A crossing animation at a screen edge (`leaving`: the subtler exit variant).
    Cross { look: Look, at: Point, display: Rect, side: Side, leaving: bool, speed: f64 },
    /// The seam flashes: a crossing was refused (locked or a secure screen is up).
    Flash { look: Look, at: Point, display: Rect, side: Side },
    /// The seam glows as the pointer nears a device edge (`None`: fade out).
    Proximity { near: Option<(Point, Rect, Side, f64)>, rgb: [f64; 3] },
    Sound(&'static str),
    Quit,
}

const WM_UI_WAKE: u32 = WM_APP + 20;
/// Sent by a second copy of oneCursor: show yourself.
const WM_SHOW_REQUEST: u32 = WM_APP + 21;
const WM_CORE_WAKE: u32 = WM_APP + 10;

/// How the core thread reaches the UI thread.
#[derive(Clone)]
pub struct UiLink {
    tx: Sender<ToUi>,
    hwnd: isize,
    /// For Bluetooth callbacks, which post to the core thread themselves.
    core_tx: Sender<ToCore>,
}

impl UiLink {
    pub fn send(&self, m: ToUi) {
        let _ = self.tx.send(m);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_UI_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

struct Ui {
    rx: Receiver<ToUi>,
    core_tx: Sender<ToCore>,
    core_hwnd: isize,
    tray: Option<Tray>,
    menu: Vec<MenuEntry>,
    status: (Status, String),
    taskbar_created: u32,
    /// Window work taken out of the borrow (it can re-enter this procedure).
    later: Vec<ToUi>,
}

thread_local! {
    /// Crossing animations, created on first use (its first frame target costs ~30 ms).
    static ANIM: RefCell<Option<Animator>> = const { RefCell::new(None) };
}

fn anim(f: impl FnOnce(&Animator)) {
    ANIM.with(|a| {
        let mut a = a.borrow_mut();
        f(a.get_or_insert_with(Animator::new));
    });
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

impl Ui {
    fn to_core(&self, m: ToCore) {
        let _ = self.core_tx.send(m);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.core_hwnd as *mut _)), WM_CORE_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn ui_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_UI_WAKE => {
            let mut quit = false;
            UI.with(|u| {
                let mut g = u.borrow_mut();
                let Some(ui) = g.as_mut() else { return };
                while let Ok(msg) = ui.rx.try_recv() {
                    match msg {
                        ToUi::Status { status, tip, menu } => {
                            if ui.status != (status, tip.clone()) {
                                if let Some(t) = ui.tray.as_mut() {
                                    t.set(status, &tip);
                                }
                                ui.status = (status, tip);
                            }
                            ui.menu = menu;
                        }
                        ToUi::Quit => quit = true,
                        other => ui.later.push(other),
                    }
                }
            });
            // The window's own work runs outside the borrow: it pumps messages.
            let later = UI.with(|u| u.borrow_mut().as_mut().map(|ui| std::mem::take(&mut ui.later)).unwrap_or_default());
            for m in later {
                match m {
                    ToUi::Model(model) => {
                        if window::is_open() {
                            window::update(model);
                        }
                    }
                    ToUi::Show(page) => window::show(page),
                    ToUi::Prompt { title, message, default, ok, tag } => window::prompt(&title, &message, &default, &ok, tag),
                    ToUi::Info { title, message } => window::info(&title, &message),
                    ToUi::EmojiPanel(tag) => window::emoji_panel(tag),
                    ToUi::Cross { look, at, display, side, leaving, speed } => anim(|a| a.cross(look, at, display, side, leaving, speed)),
                    ToUi::Flash { look, at, display, side } => anim(|a| a.flash(look, at, display, side)),
                    ToUi::Proximity { near, rgb } => {
                        // Fading out needs no animator if none exists yet.
                        if near.is_some() || ANIM.with(|a| a.borrow().is_some()) {
                            anim(|a| a.proximity(near, rgb));
                        }
                    }
                    ToUi::Sound(name) => feedback::play_sound(name),
                    ToUi::Status { .. } | ToUi::Quit => {}
                }
            }
            if quit {
                if let Ok(h) = unsafe { FindWindowW(w!("oneCursorWindow"), None) } {
                    unsafe {
                        let _ = DestroyWindow(h);
                    }
                }
                UI.with(|u| {
                    if let Some(ui) = u.borrow_mut().as_mut() {
                        ui.tray = None;
                    }
                });
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the mouse message is in the low word of lParam.
            let ev = (l.0 & 0xFFFF) as u32;
            const NIN_SELECT: u32 = WM_USER;
            const NIN_KEYSELECT: u32 = WM_USER + 1;
            // Version 4 sends WM_RBUTTONUP *and* WM_CONTEXTMENU (and WM_LBUTTONUP and
            // NIN_SELECT) per click: answer only one of each pair. A click opens the
            // window; a right-click shows the menu.
            if ev == WM_CONTEXTMENU {
                show_menu();
            } else if matches!(ev, NIN_SELECT | NIN_KEYSELECT) {
                open_window();
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == EXIT_TIMER => {
            unsafe {
                let _ = KillTimer(Some(h), EXIT_TIMER);
            }
            UI.with(|u| {
                if let Some(ui) = u.borrow().as_ref() {
                    ui.to_core(ToCore::Menu(27 << 24)); // Quit
                }
            });
            LRESULT(0)
        }
        WM_TIMER if w.0 == SNAPSHOT_TIMER => {
            snapshot_step(h);
            LRESULT(0)
        }
        WM_SHOW_REQUEST => {
            open_window();
            LRESULT(0)
        }
        _ => {
            let recreate = UI.with(|u| u.borrow().as_ref().is_some_and(|ui| ui.taskbar_created == m && m != 0));
            if recreate {
                // Explorer restarted: put the icon back.
                UI.with(|u| {
                    if let Some(ui) = u.borrow_mut().as_mut() {
                        let tip = ui.status.1.clone();
                        if let Some(t) = ui.tray.as_mut() {
                            t.add(&tip);
                        }
                    }
                });
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(h, m, w, l) }
        }
    }
}

const SNAPSHOT_TIMER: usize = 7;
const EXIT_TIMER: usize = 8;

thread_local! {
    static SNAP: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `ONECURSOR_SNAPSHOT=DIR` (development aid): picture every page of the window
/// into DIR, then quit.
fn snapshot_step(h: HWND) {
    let Some(dir) = std::env::var_os("ONECURSOR_SNAPSHOT").map(std::path::PathBuf::from) else { return };
    let n = SNAP.with(|c| c.get());
    SNAP.with(|c| c.set(n + 1));
    // Even steps switch page, odd steps (after the app has answered) take the picture.
    let page = n / 2;
    if page >= oc_windows::arrange::Page::ALL.len() {
        unsafe {
            let _ = KillTimer(Some(h), SNAPSHOT_TIMER);
        }
        UI.with(|u| {
            if let Some(ui) = u.borrow().as_ref() {
                ui.to_core(ToCore::Menu(27 << 24)); // Quit
            }
        });
        return;
    }
    let p = oc_windows::arrange::Page::ALL[page];
    if n.is_multiple_of(2) {
        if !window::is_open() {
            open_window();
        }
        window::click_page(p);
    } else {
        let file = dir.join(format!("{}-{}.png", page + 1, p.title().to_lowercase()));
        log!("snapshot {}: {}", file.display(), window::snapshot(&file));
    }
}

/// Ask the core to open the window (it then sends the page to show).
fn open_window() {
    const A_OPEN: u32 = 36;
    UI.with(|u| {
        if let Some(ui) = u.borrow().as_ref() {
            ui.to_core(ToCore::Menu(A_OPEN << 24));
        }
    });
}

fn show_menu() {
    // Popup runs a nested loop: don't hold the borrow across it.
    let picked = UI.with(|u| {
        let g = u.borrow();
        let ui = g.as_ref()?;
        ui.tray.as_ref()?.popup(&ui.menu)
    });
    if let Some(t) = picked {
        UI.with(|u| {
            if let Some(ui) = u.borrow().as_ref() {
                ui.to_core(ToCore::Menu(t));
            }
        });
    }
}

fn attach_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    display::set_dpi_aware();
    match args.first().map(String::as_str) {
        Some("doctor") => {
            attach_console();
            println!("oneCursor doctor\n{}", core::doctor_report());
            return;
        }
        Some("quit") => {
            // Ask a running copy to quit: it releases everything on the device first.
            attach_console();
            unsafe {
                match FindWindowW(w!("oneCursorCore"), None) {
                    Ok(h) => {
                        let _ = PostMessageW(Some(h), WM_APP + 11, WPARAM(0), LPARAM(0));
                        for _ in 0..50 {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            if FindWindowW(w!("oneCursorCore"), None).is_err() {
                                break;
                            }
                        }
                        println!("oneCursor quit");
                    }
                    Err(_) => println!("oneCursor is not running"),
                }
            }
            return;
        }
        Some("--help" | "-h" | "help") => {
            attach_console();
            println!(
                "usage: onecursor [doctor|quit]\n  (no command)  tray app: control every paired device by pushing past its screen edge\n  doctor        Bluetooth adapter, displays and files\n  quit          stop the running copy (it releases everything on the device first)\nLog: {}",
                system::data_dir().join("oneCursor.log").display()
            );
            return;
        }
        _ => {}
    }

    // Started at sign-in: stay in the tray (the window opens only when launched by hand).
    let login = args.iter().any(|a| a == "--login");
    let log_path = system::data_dir().join("oneCursor.log");
    log::init(&log_path);
    // Release builds abort on panic, so nothing else would run: put the user's
    // cursor back (it may be hidden while a device is controlled) and say why.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        cursor::emergency_restore();
        log!("oneCursor crashed: {info}");
        default_hook(info);
    }));
    if cursor::restore_after_crash() {
        log!("the cursor was hidden when oneCursor last ended: shown again");
    }
    // One oneCursor at a time: two would both capture input and both advertise.
    // A test copy with its own settings file (ONECURSOR_SETTINGS) may run beside the real one.
    let test_copy = std::env::var_os("ONECURSOR_SETTINGS").is_some();
    let instance = system::single_instance();
    let Some(_instance) = instance.or_else(|| if test_copy { system::single_instance_named("Local\\oneCursor.test") } else { None }) else {
        log!("another oneCursor is already running — asking it to show itself; this copy exits");
        unsafe {
            if let Ok(h) = FindWindowW(w!("oneCursorUi"), None) {
                let _ = PostMessageW(Some(h), WM_SHOW_REQUEST, WPARAM(0), LPARAM(0));
            }
        }
        return;
    };

    let hwnd = match tray::hidden_window("oneCursorUi", Some(ui_proc)) {
        Ok(h) => h,
        Err(e) => {
            log!("could not create the tray window: {e}");
            return;
        }
    };
    let (ui_tx, ui_rx) = channel::<ToUi>();
    let (core_tx, core_rx) = channel::<ToCore>();
    let (hwnd_tx, hwnd_rx) = channel::<isize>();
    let link = UiLink { tx: ui_tx, hwnd: hwnd.0 as isize, core_tx: core_tx.clone() };
    // `ONECURSOR_SETTINGS` (testing): use another settings file.
    let settings_path = std::env::var_os("ONECURSOR_SETTINGS").map(std::path::PathBuf::from).unwrap_or_else(|| system::settings_dir().join("config.toml"));
    let core_log = log_path.clone();
    let core = std::thread::Builder::new()
        .name("oneCursor core".into())
        .spawn(move || core::run(core_rx, link, hwnd_tx, settings_path, core_log, login))
        .expect("core thread");
    let core_hwnd = hwnd_rx.recv().unwrap_or(0);

    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            rx: ui_rx,
            core_tx,
            core_hwnd,
            tray: Some(Tray::new(hwnd, Status::Idle, "oneCursor")),
            menu: Vec::new(),
            status: (Status::Idle, "oneCursor".into()),
            taskbar_created,
            later: Vec::new(),
        })
    });
    install_ctrl_handler();
    // The window's events go to the core thread.
    window::set_handler(move |e| {
        UI.with(|u| {
            if let Some(ui) = u.borrow().as_ref() {
                ui.to_core(ToCore::Window(e));
            }
        });
    });

    // `ONECURSOR_EXIT_AFTER=MS` (development aid): quit by itself after MS.
    if let Some(ms) = std::env::var("ONECURSOR_EXIT_AFTER").ok().and_then(|v| v.parse::<u32>().ok()) {
        unsafe { SetTimer(Some(hwnd), EXIT_TIMER, ms, None) };
    }
    if std::env::var_os("ONECURSOR_SNAPSHOT").is_some() {
        unsafe { SetTimer(Some(hwnd), SNAPSHOT_TIMER, 1200, None) };
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if window::pre_translate(&msg) {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    log!("tray closed; waiting for the core thread");
    ANIM.with(|a| a.borrow_mut().take());
    UI.with(|u| u.borrow_mut().take());
    let _ = core.join();
    log!("exit");
}

/// Ctrl+C / closing the console (development builds): quit cleanly, releasing keys.
fn install_ctrl_handler() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    // The handler runs on its own thread, where `UI` is empty: post to the core
    // window found by class instead.
    unsafe extern "system" fn handler_any(_: u32) -> windows::core::BOOL {
        unsafe {
            if let Ok(h) = FindWindowW(w!("oneCursorCore"), None) {
                let _ = PostMessageW(Some(h), WM_APP + 11, WPARAM(0), LPARAM(0));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(800));
        true.into()
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler_any), true);
    }
}
