//! Monitors and the cursor, in physical pixels.
//!
//! The process is per-monitor DPI aware (V2), so monitor rectangles, the low-level
//! hook's points and `Get/SetCursorPos` all share one physical-pixel space. Without
//! that, a scaled laptop panel would put every edge and park point in the wrong place.

use oc_engine::{Point, Rect};
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
use windows::core::BOOL;

/// One monitor: its rectangle (physical pixels) and scale (1.0 = 96 dpi).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub rect: Rect,
    pub scale: f64,
    pub primary: bool,
}

/// Call first thing in `main`, before any window or hook exists.
pub fn set_dpi_aware() -> bool {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let out = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
        let r = mi.rcMonitor;
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        out.push(Monitor {
            rect: Rect::new(r.left as f64, r.top as f64, (r.right - r.left) as f64, (r.bottom - r.top) as f64),
            scale: (dx.max(48) as f64) / 96.0,
            primary: mi.dwFlags & 1 != 0,
        });
    }
    true.into()
}

/// Every monitor, primary first.
pub fn monitors() -> Vec<Monitor> {
    let mut v: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| !m.primary);
    v
}

pub fn cursor_position() -> Point {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    Point::new(p.x as f64, p.y as f64)
}

/// The monitor holding `p`, or the nearest one.
pub fn monitor_at(mons: &[Monitor], p: Point) -> Option<Monitor> {
    mons.iter().find(|m| m.rect.contains(p)).copied().or_else(|| mons.iter().copied().min_by(|a, b| a.rect.dist2(p).total_cmp(&b.rect.dist2(p))))
}

/// `p` pulled onto the nearest monitor (where the system would clamp the cursor).
pub fn clamp_to(mons: &[Monitor], p: Point) -> Point {
    match monitor_at(mons, p) {
        Some(m) => Point::new(p.x.clamp(m.rect.x, m.rect.max_x() - 1.0), p.y.clamp(m.rect.y, m.rect.max_y() - 1.0)),
        None => p,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_past_an_edge_clamp_onto_the_nearest_monitor() {
        let m = [
            Monitor { rect: Rect::new(0.0, 0.0, 1920.0, 1080.0), scale: 1.0, primary: true },
            Monitor { rect: Rect::new(1920.0, 0.0, 2560.0, 1440.0), scale: 1.5, primary: false },
        ];
        assert_eq!(clamp_to(&m, Point::new(4490.0, 50.0)), Point::new(4479.0, 50.0));
        assert_eq!(clamp_to(&m, Point::new(-4.0, 500.0)), Point::new(0.0, 500.0));
        assert_eq!(clamp_to(&m, Point::new(100.0, 1200.0)), Point::new(100.0, 1079.0));
        assert_eq!(monitor_at(&m, Point::new(2000.0, 10.0)).unwrap().scale, 1.5);
    }
}
