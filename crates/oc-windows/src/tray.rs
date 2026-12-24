//! Notification-area (tray) icon and its menu, plus the hidden windows the app's
//! threads use to receive messages.
//!
//! Like the Mac's menu-bar module, this knows nothing about devices: the app gives
//! a menu model, this shows it and returns the chosen tag.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIIF_INFO, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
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
    status: Status,
    added: bool,
}

fn tip_buf(s: &str) -> [u16; 128] {
    let mut b = [0u16; 128];
    for (i, c) in crate::gfx::brand(s).encode_utf16().take(127).enumerate() {
        b[i] = c;
    }
    b
}

impl Tray {
    pub fn new(hwnd: HWND, status: Status, tip: &str) -> Self {
        let mut t = Tray { hwnd, icon: make_icon(status), status, added: false };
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
        d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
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
        self.status = status;
        let mut d = self.data();
        d.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        d.szTip = tip_buf(tip);
        unsafe {
            // Explorer may have been too busy at sign-in to take the icon: try again.
            if !self.added || !Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() {
                self.add(tip);
            }
            let _ = DestroyIcon(old);
        }
    }

    /// Draw the icon again (the taskbar changed colour).
    pub fn refresh(&mut self) {
        let old = self.icon;
        self.icon = make_icon(self.status);
        let mut d = self.data();
        d.uFlags = NIF_ICON;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
            let _ = DestroyIcon(old);
        }
    }

    /// A Windows notification from the icon. Windows holds it back during games,
    /// presentations and Do not disturb.
    pub fn notify(&self, title: &str, message: &str) {
        let mut d = self.data();
        d.uFlags = NIF_INFO;
        d.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
        for (i, c) in crate::gfx::brand(title).encode_utf16().take(63).enumerate() {
            d.szInfoTitle[i] = c;
        }
        for (i, c) in crate::gfx::brand(message).encode_utf16().take(255).enumerate() {
            d.szInfo[i] = c;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    /// The window the icon belongs to (for [`popup`]).
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

/// Show `entries` at the pointer; the chosen tag, if any. Runs a message loop until
/// the menu closes: the caller must not hold anything its window procedure needs.
pub fn popup(hwnd: HWND, entries: &[MenuEntry]) -> Option<u32> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let mut keep = Vec::new();
            fill(menu, entries, &mut keep);
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            // Required so the menu closes when clicking elsewhere.
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, Some(0), hwnd, None);
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            (cmd.0 > 0).then_some(cmd.0 as u32)
        }
}

/// Menu text as Windows wants it: `&` would underline the next letter.
fn menu_text(s: &str) -> HSTRING {
    HSTRING::from(crate::gfx::brand(s).replace('&', "&&"))
}

/// Is the taskbar light? (Its colour is a setting of its own.)
fn light_taskbar() -> bool {
    crate::system::theme_value("SystemUsesLightTheme") == Some(1)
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
                    let s = menu_text(t);
                    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(s.as_ptr()));
                    keep.push(s);
                }
                MenuEntry::Item { title, tag, checked, enabled } => {
                    let s = menu_text(title);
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
                        let s = menu_text(title);
                        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(s.as_ptr()));
                        keep.push(s);
                    }
                }
            }
        }
    }
}

// ----------------------------------------------------------------- icon

/// The classic pointer, tip at (0, 0) (same as the Mac's, `oc-macos/src/logo.rs`).
pub(crate) const POINTER: [(f64, f64); 7] = [(0.0, 0.0), (0.0, 16.8), (3.9, 13.1), (6.5, 18.8), (9.3, 17.5), (6.7, 12.0), (12.0, 12.0)];

/// The oneCursor mark at `px` pixels, as premultiplied BGRA rows (top-down): a computer
/// screen and a phone, the pointer on its way across. The pointer is amber while
/// oneCursor is ready; everything is grey when paused or Bluetooth is off. `light`:
/// it sits on a light taskbar.
pub fn mark_pixels(px: usize, status: Status, light: bool) -> Vec<u8> {
    let ink: [u8; 3] = match (light, status) {
        (false, Status::Off | Status::Paused) => [0x9A, 0x9A, 0x9A],
        (false, _) => [0xE6, 0xE6, 0xE6],
        (true, Status::Off | Status::Paused) => [0x77, 0x77, 0x77],
        (true, _) => [0x1E, 0x1E, 0x1E],
    };
    // BGR of #ffb000, and of a deeper amber for light taskbars.
    let amber = if light { [0x00, 0x74, 0xD0] } else { [0x00, 0xB0, 0xFF] };
    let pointer = if matches!(status, Status::Idle | Status::Controlling) { amber } else { ink };
    // The mark fills x 1.2…22.8, y 4.7…21.5 of its 24-unit grid; use the whole icon.
    let (ux, uy, unit) = (1.2, 1.8, 21.6);
    let s = px as f64 / unit;
    let rounded = |x: f64, y: f64, rx: f64, ry: f64, w: f64, h: f64, r: f64| {
        let (dx, dy) = ((rx + r - x).max(x - (rx + w - r)).max(0.0), (ry + r - y).max(y - (ry + h - r)).max(0.0));
        x >= rx && x <= rx + w && y >= ry && y <= ry + h && dx * dx + dy * dy <= r * r
    };
    let ring = |x: f64, y: f64, rx: f64, ry: f64, w: f64, h: f64, r: f64, t: f64| {
        rounded(x, y, rx - t / 2.0, ry - t / 2.0, w + t, h + t, r + t / 2.0) && !rounded(x, y, rx + t / 2.0, ry + t / 2.0, w - t, h - t, (r - t / 2.0).max(0.1))
    };
    let k = 0.68;
    let tip = (12.0, 9.2);
    let pts: Vec<(f64, f64)> = POINTER.iter().map(|(x, y)| (tip.0 + x * k, tip.1 + y * k)).collect();
    let inside = |x: f64, y: f64| {
        let mut c = false;
        for i in 0..pts.len() {
            let ((xi, yi), (xj, yj)) = (pts[i], pts[(i + pts.len() - 1) % pts.len()]);
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                c = !c;
            }
        }
        c
    };
    let near = |x: f64, y: f64, d: f64| {
        (0..pts.len()).any(|i| {
            let ((ax, ay), (bx, by)) = (pts[i], pts[(i + 1) % pts.len()]);
            let (vx, vy) = (bx - ax, by - ay);
            let t = (((x - ax) * vx + (y - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            (ax + t * vx - x).hypot(ay + t * vy - y) <= d
        })
    };
    // Lines at least about a pixel wide, however small the icon.
    let line = (1.5f64).max(1.15 * unit / px as f64);
    let mut out = vec![0u8; px * px * 4];
    const SS: usize = 4;
    for py in 0..px {
        for qx in 0..px {
            let (mut n_ink, mut n_ptr) = (0usize, 0usize);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (qx as f64 + (sx as f64 + 0.5) / SS as f64) / s + ux;
                    let y = (py as f64 + (sy as f64 + 0.5) / SS as f64) / s + uy;
                    if inside(x, y) || near(x, y, 0.35) {
                        n_ptr += 1;
                    } else if near(x, y, 1.3) {
                        // A clear gap around the pointer.
                    } else if ring(x, y, 2.0, 5.5, 12.5, 9.0, 1.6, line) || rounded(x, y, 6.0, 16.2, 4.5, 1.4, 0.7) || ring(x, y, 16.6, 7.0, 5.4, 10.5, 1.4, line) {
                        n_ink += 1;
                    }
                }
            }
            let i = (py * px + qx) * 4;
            let total = (SS * SS) as f64;
            for c in 0..3 {
                out[i + c] = ((ink[c] as f64 * n_ink as f64 + pointer[c] as f64 * n_ptr as f64) / total) as u8;
            }
            out[i + 3] = (255.0 * (n_ink + n_ptr) as f64 / total) as u8;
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
    icon_from_pixels(px, &mark_pixels(px, status, light_taskbar()))
}
