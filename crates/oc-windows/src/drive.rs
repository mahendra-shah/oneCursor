//! Test driver (development builds only): a copy of oneCursor started with
//! `ONECURSOR_DRIVE=<folder>` reads commands from `<folder>/in.txt` and answers in
//! `<folder>/out.txt`. It clicks, drags and types in its own off-screen window the way
//! a person would, and takes pictures. See `scripts/ui-drive.py`.

use crate::arrange::Event;
use crate::window;
use std::cell::RefCell;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

struct Offer {
    tag: u32,
    items: Vec<String>,
    selected: usize,
}

thread_local! {
    static OFFER: RefCell<Option<Offer>> = const { RefCell::new(None) };
    static QUEUE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static OUT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// A drop-down opened: its choices wait for `choose N`.
pub(crate) fn offer(tag: u32, items: Vec<String>, selected: usize) {
    OFFER.with(|o| *o.borrow_mut() = Some(Offer { tag, items, selected }));
}

fn dir() -> Option<PathBuf> {
    crate::system::dev_env("ONECURSOR_DRIVE").map(PathBuf::from)
}

fn say(s: &str) {
    OUT.with(|o| {
        if let Some(o) = o.borrow_mut().as_mut() {
            o.push_str(s);
            o.push('\n');
        }
    });
}

/// Called on a timer. Runs one command per call, so the app answers in between.
/// `app` handles commands about the app's own state (devices, Bluetooth).
pub fn step(app: &dyn Fn(&str) -> String) {
    let Some(dir) = dir() else { return };
    let next = QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        if q.is_empty() { None } else { Some(q.remove(0)) }
    });
    match next {
        Some(c) => {
            let r = run(&c, app);
            say(&format!("> {c}{}{r}", if r.is_empty() { "" } else { "\n" }));
            for w in std::mem::take(&mut *crate::system::WOULD.lock().unwrap_or_else(|e| e.into_inner())) {
                say(&format!("  [the app would {w}]"));
            }
            OFFER.with(|o| {
                if let Some(o) = o.borrow().as_ref() {
                    let l: Vec<String> = o.items.iter().enumerate().map(|(i, s)| format!("{}{i}: {s}", if i == o.selected { "✓" } else { " " })).collect();
                    say(&format!("  [a drop-down is open; pick with `choose N`]\n   {}", l.join("\n   ")));
                }
            });
        }
        None => {
            // Finished a batch: hand the answer over.
            if let Some(o) = OUT.with(|o| o.borrow_mut().take()) {
                let t = dir.join("out.tmp");
                let _ = std::fs::write(&t, o);
                let _ = std::fs::rename(&t, dir.join("out.txt"));
            }
            let f = dir.join("in.txt");
            if let Ok(s) = std::fs::read_to_string(&f) {
                let _ = std::fs::remove_file(&f);
                OUT.with(|o| *o.borrow_mut() = Some(String::new()));
                QUEUE.with(|q| *q.borrow_mut() = s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect());
            }
        }
    }
}

fn at(x: f32, y: f32, scale: f32) -> LPARAM {
    LPARAM((((y * scale) as i32 as u16 as u32) << 16 | (x * scale) as i32 as u16 as u32) as isize)
}

fn mouse(h: HWND, m: u32, w: usize, p: LPARAM) {
    unsafe { SendMessageW(h, m, Some(WPARAM(w)), Some(p)) };
}

fn run(c: &str, app: &dyn Fn(&str) -> String) -> String {
    let mut parts = c.split_whitespace();
    let cmd = parts.next().unwrap_or_default();
    let n: Vec<f32> = parts.clone().filter_map(|s| s.parse().ok()).collect();
    let rest = c[cmd.len()..].trim();
    if let ("choose", Some(&i)) = (cmd, n.first()) {
        return match OFFER.with(|o| o.borrow_mut().take()) {
            Some(o) if (i as usize) < o.items.len() => {
                window::drive_emit(Event::Form(o.tag, i as f64));
                format!("chose “{}”", o.items[i as usize])
            }
            _ => "nothing to choose from".into(),
        };
    }
    // Anything else closes an open drop-down, as clicking elsewhere would.
    OFFER.with(|o| o.borrow_mut().take());
    if !matches!(cmd, "click" | "tap" | "move" | "drag" | "wheel" | "pixels" | "key" | "text" | "snap" | "size" | "targets" | "close" | "clear" | "wait") {
        return app(c);
    }
    if cmd == "wait" {
        std::thread::sleep(std::time::Duration::from_millis(n.first().map_or(200, |v| *v as u64).min(5000)));
        return String::new();
    }
    let Some((h, s)) = window::drive_target() else { return "the window is closed (use `open`)".into() };
    match (cmd, n.as_slice()) {
        ("click", [x, y, ..]) => {
            mouse(h, WM_MOUSEMOVE, 0, at(*x, *y, s));
            mouse(h, WM_LBUTTONDOWN, 1, at(*x, *y, s));
            mouse(h, WM_LBUTTONUP, 0, at(*x, *y, s));
            String::new()
        }
        // Click the first thing that says this.
        ("tap", _) => {
            let Some(r) = window::drive_hits().into_iter().find(|(_, w)| w.contains(rest.trim())).map(|(r, _)| r) else {
                return format!("nothing here says “{}”", rest.trim());
            };
            mouse(h, WM_MOUSEMOVE, 0, at(r.cx(), r.cy(), s));
            mouse(h, WM_LBUTTONDOWN, 1, at(r.cx(), r.cy(), s));
            mouse(h, WM_LBUTTONUP, 0, at(r.cx(), r.cy(), s));
            String::new()
        }
        ("move", [x, y, ..]) => {
            mouse(h, WM_MOUSEMOVE, 0, at(*x, *y, s));
            String::new()
        }
        // `hold` as fifth word: stay pressed at the end (to picture a drag in progress).
        ("drag", [x0, y0, x1, y1, ..]) => {
            mouse(h, WM_MOUSEMOVE, 0, at(*x0, *y0, s));
            mouse(h, WM_LBUTTONDOWN, 1, at(*x0, *y0, s));
            for i in 1..=20 {
                let t = i as f32 / 20.0;
                mouse(h, WM_MOUSEMOVE, 1, at(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, s));
            }
            if !rest.ends_with("hold") {
                mouse(h, WM_LBUTTONUP, 0, at(*x1, *y1, s));
            }
            String::new()
        }
        ("wheel", [x, y, d, ..]) => {
            let mut p = windows::Win32::Foundation::POINT { x: (x * s) as i32, y: (y * s) as i32 };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(h, &mut p);
            }
            let l = LPARAM(((p.y as i16 as u16 as u32) << 16 | p.x as i16 as u16 as u32) as isize);
            mouse(h, WM_MOUSEWHEEL, ((d * 120.0) as i32 as i16 as u16 as usize) << 16, l);
            String::new()
        }
        ("key", _) => {
            let vk: u16 = match rest.to_lowercase().as_str() {
                "enter" => 0x0D,
                "esc" => 0x1B,
                "space" => 0x20,
                "tab" => 0x09,
                "left" => 0x25,
                "up" => 0x26,
                "right" => 0x27,
                "down" => 0x28,
                "home" => 0x24,
                "end" => 0x23,
                "pageup" => 0x21,
                "pagedown" => 0x22,
                "delete" => 0x2E,
                "backspace" => 0x08,
                "f1" => 0x70,
                other => return format!("unknown key {other}"),
            };
            unsafe {
                let f = GetFocus();
                let to = if f.is_invalid() { h } else { f };
                let _ = PostMessageW(Some(to), WM_KEYDOWN, WPARAM(vk as usize), LPARAM(1));
                let _ = PostMessageW(Some(to), WM_KEYUP, WPARAM(vk as usize), LPARAM(0xC000_0001u32 as i32 as isize));
            }
            String::new()
        }
        ("text", _) => {
            let f = unsafe { GetFocus() };
            if f.is_invalid() || f == h {
                return "no text box has the caret (click one first)".into();
            }
            for u in rest.encode_utf16() {
                unsafe { SendMessageW(f, WM_CHAR, Some(WPARAM(u as usize)), Some(LPARAM(1))) };
            }
            String::new()
        }
        ("clear", _) => {
            let f = unsafe { GetFocus() };
            if f.is_invalid() || f == h {
                return "no text box has the caret (click one first)".into();
            }
            unsafe {
                SendMessageW(f, 0x00B1, Some(WPARAM(0)), Some(LPARAM(-1)));
                SendMessageW(f, 0x0303, Some(WPARAM(0)), Some(LPARAM(0))); // WM_CLEAR
            }
            String::new()
        }
        ("snap", _) => {
            let p = PathBuf::from(rest);
            format!("picture {}: {}", p.display(), if window::snapshot(&p) { "saved" } else { "FAILED" })
        }
        // Client size in the coordinates `click` uses.
        ("size", [w, hh, ..]) => {
            unsafe {
                let (mut a, mut b) = (Default::default(), Default::default());
                let _ = GetWindowRect(h, &mut a);
                let _ = GetClientRect(h, &mut b);
                let (fw, fh) = ((a.right - a.left) - b.right, (a.bottom - a.top) - b.bottom);
                let _ = SetWindowPos(h, None, 0, 0, (w * s) as i32 + fw, (hh * s) as i32 + fh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            String::new()
        }
        // The window's size in real pixels, whatever the text size.
        ("pixels", [w, hh, ..]) => {
            unsafe {
                let _ = SetWindowPos(h, None, 0, 0, *w as i32, *hh as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            String::new()
        }
        ("targets", _) => window::drive_hits().iter().map(|(r, w)| format!("  {:.0},{:.0} ({:.0}×{:.0}) {w}", r.cx(), r.cy(), r.w, r.h)).collect::<Vec<_>>().join("\n"),
        ("close", _) => {
            unsafe { SendMessageW(h, WM_CLOSE, None, None) };
            String::new()
        }
        _ => format!("can't read `{c}`"),
    }
}
