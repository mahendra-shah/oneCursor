//! Notification-area (tray) icon and its menu, plus the hidden windows the app's
//! threads use to receive messages.
//!
//! Like the Mac's menu-bar module, this knows nothing about devices: the app gives
//! a menu model, this shows it and returns the chosen tag.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR};

/// One menu row (same shape as the Mac menu model).
#[derive(Clone, Debug, PartialEq)]
pub enum MenuEntry {
    /// Greyed-out label.
    Title(String),
    Separator,
    Item { title: String, tag: u32, checked: bool, enabled: bool },
    Submenu { title: String, entries: Vec<MenuEntry> },
}

impl MenuEntry {
    pub fn item(title: impl Into<String>, tag: u32) -> Self {
        MenuEntry::Item { title: title.into(), tag, checked: false, enabled: true }
    }
    pub fn check(title: impl Into<String>, tag: u32, checked: bool) -> Self {
        MenuEntry::Item { title: title.into(), tag, checked, enabled: true }
    }
}

/// Tray icon look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Controlling,
    Paused,
    Off,
}

/// Message the tray sends to its window (lParam low word = mouse message).
pub const WM_TRAY: u32 = WM_APP + 1;

/// A hidden top-level window (it receives broadcasts such as power and session
/// changes, which message-only windows don't).
pub fn hidden_window(class: &str, proc_: WNDPROC) -> windows::core::Result<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let name = HSTRING::from(class);
        let wc = WNDCLASSW { lpfnWndProc: proc_, hInstance: inst.into(), lpszClassName: PCWSTR(name.as_ptr()), ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            PCWSTR(name.as_ptr()),
            PCWSTR(name.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        )
    }
}

pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    added: bool,
}

fn tip_buf(s: &str) -> [u16; 128] {
    let mut b = [0u16; 128];
    for (i, c) in s.encode_utf16().take(127).enumerate() {
        b[i] = c;
    }
    b
}

impl Tray {
    pub fn new(hwnd: HWND, status: Status, tip: &str) -> Self {
        let mut t = Tray { hwnd, icon: make_icon(status), added: false };
        t.add(tip);
        t
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        }
    }

    /// (Re)add the icon: at start, and when Explorer restarts ("TaskbarCreated").
    pub fn add(&mut self, tip: &str) {
        let mut d = self.data();
        d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        d.szTip = tip_buf(tip);
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &d).as_bool();
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        }
    }

    pub fn set(&mut self, status: Status, tip: &str) {
        let old = self.icon;
        self.icon = make_icon(status);
        let mut d = self.data();
        d.uFlags = NIF_ICON | NIF_TIP;
        d.szTip = tip_buf(tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
            let _ = DestroyIcon(old);
        }
    }

    /// Show `entries` at the pointer; the chosen tag, if any.
    pub fn popup(&self, entries: &[MenuEntry]) -> Option<u32> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let mut keep = Vec::new();
            fill(menu, entries, &mut keep);
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            // Required so the menu closes when clicking elsewhere.
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, Some(0), self.hwnd, None);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            (cmd.0 > 0).then_some(cmd.0 as u32)
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.added {
            let d = self.data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            }
        }
        unsafe {
            let _ = DestroyIcon(self.icon);
        }
    }
}

fn fill(menu: HMENU, entries: &[MenuEntry], keep: &mut Vec<HSTRING>) {
    for e in entries {
        unsafe {
            match e {
                MenuEntry::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                MenuEntry::Title(t) => {
                    let s = HSTRING::from(t.as_str());
                    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(s.as_ptr()));
                    keep.push(s);
                }
                MenuEntry::Item { title, tag, checked, enabled } => {
                    let s = HSTRING::from(title.as_str());
                    let mut f = MF_STRING;
                    if *checked {
                        f |= MF_CHECKED;
                    }
                    if !*enabled {
                        f |= MF_GRAYED;
                    }
                    let _ = AppendMenuW(menu, f, *tag as usize, PCWSTR(s.as_ptr()));
                    keep.push(s);
                }
                MenuEntry::Submenu { title, entries } => {
                    if let Ok(sub) = CreatePopupMenu() {
                        fill(sub, entries, keep);
                        let s = HSTRING::from(title.as_str());
                        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(s.as_ptr()));
                        keep.push(s);
                    }
                }
            }
        }
    }
}

// ----------------------------------------------------------------- icon

/// The oneCursor mark at `px` pixels, as premultiplied BGRA rows (top-down): a
/// screen outline cut by its right edge, with the pointer crossing it. Amber while
/// controlling a device, light otherwise, dimmed when paused or Bluetooth is off.
pub fn mark_pixels(px: usize, status: Status) -> Vec<u8> {
    let (fg, alpha_scale) = match status {
        Status::Idle => ([0xE6, 0xE6, 0xE6], 1.0),
        Status::Controlling => ([0x00, 0xB0, 0xFF], 1.0), // BGR of #ffb000
        Status::Paused => ([0xE6, 0xE6, 0xE6], 0.45),
        Status::Off => ([0x8C, 0x8C, 0x8C], 0.7),
    };
    let amber = [0x00, 0xB0, 0xFF];
    let s = px as f64 / 32.0;
    // Pointer arrow (classic cursor shape), in 32-unit space.
    let arrow = [(14.0, 5.0), (14.0, 27.0), (19.0, 22.0), (23.0, 30.0), (26.5, 28.5), (22.5, 20.5), (29.5, 20.5)];
    let inside = |pts: &[(f64, f64)], x: f64, y: f64| {
        let mut c = false;
        let n = pts.len();
        for i in 0..n {
            let (xi, yi) = pts[i];
            let (xj, yj) = pts[(i + n - 1) % n];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                c = !c;
            }
        }
        c
    };
    let mut out = vec![0u8; px * px * 4];
    const SS: usize = 4;
    for py in 0..px {
        for qx in 0..px {
            let (mut cov_screen, mut cov_arrow) = (0usize, 0usize);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (qx as f64 + (sx as f64 + 0.5) / SS as f64) / s;
                    let y = (py as f64 + (sy as f64 + 0.5) / SS as f64) / s;
                    if inside(&arrow, x, y) {
                        cov_arrow += 1;
                    } else {
                        // Screen: 2-unit outline of (2,6)-(20,24), open where the pointer crosses.
                        let in_outer = (2.0..=20.0).contains(&x) && (6.0..=24.0).contains(&y);
                        let in_inner = (4.2..=17.8).contains(&x) && (8.2..=21.8).contains(&y);
                        if in_outer && !in_inner && !(x > 12.0 && (5.0..=27.0).contains(&y) && x > 17.0) {
                            cov_screen += 1;
                        }
                    }
                }
            }
            let i = (py * px + qx) * 4;
            let total = (SS * SS) as f64;
            let (c, a) = if cov_arrow > 0 {
                (if status == Status::Idle || status == Status::Controlling { amber } else { fg }, cov_arrow as f64 / total)
            } else {
                (fg, cov_screen as f64 / total)
            };
            let a = (a * alpha_scale).clamp(0.0, 1.0);
            out[i] = (c[0] as f64 * a) as u8;
            out[i + 1] = (c[1] as f64 * a) as u8;
            out[i + 2] = (c[2] as f64 * a) as u8;
            out[i + 3] = (a * 255.0) as u8;
        }
    }
    out
}

/// An icon from premultiplied BGRA pixels (top-down).
pub fn icon_from_pixels(px: usize, pixels: &[u8]) -> HICON {
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: px as i32,
                biHeight: -(px as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { return HICON::default() };
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, px * px * 4);
        let mask = CreateBitmap(px as i32, px as i32, 1, 1, None);
        let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii).unwrap_or_default();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

pub fn make_icon(status: Status) -> HICON {
    let px = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as usize;
    icon_from_pixels(px, &mark_pixels(px, status))
}
