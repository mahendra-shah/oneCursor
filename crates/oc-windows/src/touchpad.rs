//! Raw fingers from a precision touchpad, and a window that soaks up its scrolling.
//!
//! Windows runs three- and four-finger gestures in the shell and sends two-finger
//! scrolling and pinching straight to the window under the pointer: none of it
//! passes the low-level hooks. While a device is controlled, oneCursor therefore:
//! - reads the fingers themselves (Raw Input from the touchpad's HID digitizer
//!   collection), so gestures can be recognised and sent to the device; and
//! - keeps a small invisible window under the parked pointer, so the touchpad's
//!   scrolling lands there (and is sent to the device) instead of scrolling
//!   whatever app sits at the screen edge.

use oc_engine::Point;
use oc_engine::gesture::Touch;
use std::collections::HashMap;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const PAGE_DIGITIZER: u16 = 0x0D;
const USAGE_TOUCHPAD: u16 = 0x05;
const USAGE_TIP: u16 = 0x42;
/// Set while a contact is a finger; clear for a palm. Every precision touchpad has it.
const USAGE_CONFIDENCE: u16 = 0x47;
const USAGE_CONTACT_ID: u16 = 0x51;
const USAGE_CONTACT_COUNT: u16 = 0x54;
const PAGE_DESKTOP: u16 = 0x01;
const USAGE_X: u16 = 0x30;
const USAGE_Y: u16 = 0x31;

/// Ask for the touchpad's raw reports, delivered to `hwnd` as `WM_INPUT` even when
/// it isn't in front.
pub fn register(hwnd: HWND) -> bool {
    let dev = RAWINPUTDEVICE { usUsagePage: PAGE_DIGITIZER, usUsage: USAGE_TOUCHPAD, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
    unsafe { RegisterRawInputDevices(&[dev], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}

/// One finger collection in a touchpad's reports.
struct Finger {
    link: u16,
    max_x: f64,
    max_y: f64,
    /// Reports whether the contact is a finger or a palm.
    confidence: bool,
}

struct Device {
    preparsed: Vec<u8>,
    fingers: Vec<Finger>,
}

/// Turns `WM_INPUT` touchpad reports into the fingers on the pad, frame by frame.
#[derive(Default)]
pub struct Touchpad {
    devices: HashMap<isize, Option<Device>>,
    /// Contacts of the frame being assembled (hybrid mode spreads a frame over
    /// several reports), and how many the frame has.
    frame: HashMap<u32, (bool, f64, f64)>,
    expect: usize,
    seen: usize,
}

fn device(h: HANDLE) -> Option<Device> {
    unsafe {
        let mut size = 0u32;
        GetRawInputDeviceInfoW(Some(h), RIDI_PREPARSEDDATA, None, &mut size);
        if size == 0 {
            return None;
        }
        let mut preparsed = vec![0u8; size as usize];
        if GetRawInputDeviceInfoW(Some(h), RIDI_PREPARSEDDATA, Some(preparsed.as_mut_ptr() as _), &mut size) == u32::MAX {
            return None;
        }
        let pp = PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize);
        let mut caps = HIDP_CAPS::default();
        if HidP_GetCaps(pp, &mut caps) != HIDP_STATUS_SUCCESS {
            return None;
        }
        let mut n = caps.NumberInputValueCaps;
        let mut vcaps = vec![HIDP_VALUE_CAPS::default(); n as usize];
        if HidP_GetValueCaps(HidP_Input, vcaps.as_mut_ptr(), &mut n, pp) != HIDP_STATUS_SUCCESS {
            return None;
        }
        let usage = |c: &HIDP_VALUE_CAPS| if c.IsRange { c.Anonymous.Range.UsageMin } else { c.Anonymous.NotRange.Usage };
        let mut bn = caps.NumberInputButtonCaps;
        let mut bcaps = vec![HIDP_BUTTON_CAPS::default(); bn as usize];
        if bn > 0 && HidP_GetButtonCaps(HidP_Input, bcaps.as_mut_ptr(), &mut bn, pp) != HIDP_STATUS_SUCCESS {
            bn = 0;
        }
        let has_confidence = |link: u16| {
            bcaps.iter().take(bn as usize).any(|b| {
                b.UsagePage == PAGE_DIGITIZER
                    && b.LinkCollection == link
                    && if b.IsRange {
                        (b.Anonymous.Range.UsageMin..=b.Anonymous.Range.UsageMax).contains(&USAGE_CONFIDENCE)
                    } else {
                        b.Anonymous.NotRange.Usage == USAGE_CONFIDENCE
                    }
            })
        };
        let mut fingers: Vec<Finger> = Vec::new();
        for c in vcaps.iter().take(n as usize).filter(|c| c.UsagePage == PAGE_DESKTOP && usage(c) == USAGE_X) {
            let max_y = vcaps
                .iter()
                .find(|y| y.UsagePage == PAGE_DESKTOP && usage(y) == USAGE_Y && y.LinkCollection == c.LinkCollection)
                .map_or(1.0, |y| y.LogicalMax.max(1) as f64);
            if !fingers.iter().any(|f| f.link == c.LinkCollection) {
                fingers.push(Finger { link: c.LinkCollection, max_x: c.LogicalMax.max(1) as f64, max_y, confidence: has_confidence(c.LinkCollection) });
            }
        }
        (!fingers.is_empty()).then_some(Device { preparsed, fingers })
    }
}

impl Touchpad {
    /// Feed a `WM_INPUT`; returns the fingers on the pad when a frame is complete
    /// (x 0 left … 1 right, y 0 bottom … 1 top, like the Mac's touches).
    pub fn on_input(&mut self, lparam: LPARAM) -> Option<Vec<Touch>> {
        let mut size = 0u32;
        let hdr = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        unsafe {
            GetRawInputData(HRAWINPUT(lparam.0 as _), RID_INPUT, None, &mut size, hdr);
        }
        if size == 0 {
            return None;
        }
        // Aligned buffer for the RAWINPUT header and its HID payload.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let got = unsafe { GetRawInputData(HRAWINPUT(lparam.0 as _), RID_INPUT, Some(buf.as_mut_ptr() as _), &mut size, hdr) };
        if got == u32::MAX || got == 0 {
            return None;
        }
        let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
        if raw.header.dwType != RIM_TYPEHID.0 {
            return None;
        }
        let key = raw.header.hDevice.0 as isize;
        let dev = self.devices.entry(key).or_insert_with(|| device(raw.header.hDevice)).as_ref()?;
        let hid = unsafe { &raw.data.hid };
        let (each, count) = (hid.dwSizeHid as usize, hid.dwCount as usize);
        // The reports follow the header and RAWHID's two counts, in the buffer itself.
        let start = hdr as usize + std::mem::offset_of!(RAWHID, bRawData);
        if start + each * count > size as usize {
            return None;
        }
        let base = unsafe { (buf.as_ptr() as *const u8).add(start) };
        let pp = PHIDP_PREPARSED_DATA(dev.preparsed.as_ptr() as isize);
        let mut done = None;
        for i in 0..count {
            let mut report = unsafe { std::slice::from_raw_parts(base.add(i * each), each) }.to_vec();
            let mut contacts = 0u32;
            unsafe {
                let _ = HidP_GetUsageValue(HidP_Input, PAGE_DIGITIZER, Some(0), USAGE_CONTACT_COUNT, &mut contacts, pp, &report);
            }
            if contacts > 0 {
                // A new frame starts.
                self.frame.clear();
                self.expect = contacts as usize;
                self.seen = 0;
            }
            for f in &dev.fingers {
                if self.seen >= self.expect {
                    break;
                }
                let (mut x, mut y, mut id) = (0u32, 0u32, 0u32);
                let mut usages = [0u16; 8];
                let mut n = usages.len() as u32;
                let tip = unsafe {
                    let _ = HidP_GetUsageValue(HidP_Input, PAGE_DESKTOP, Some(f.link), USAGE_X, &mut x, pp, &report);
                    let _ = HidP_GetUsageValue(HidP_Input, PAGE_DESKTOP, Some(f.link), USAGE_Y, &mut y, pp, &report);
                    let _ = HidP_GetUsageValue(HidP_Input, PAGE_DIGITIZER, Some(f.link), USAGE_CONTACT_ID, &mut id, pp, &report);
                    HidP_GetUsages(HidP_Input, PAGE_DIGITIZER, Some(f.link), usages.as_mut_ptr(), &mut n, pp, &mut report) == HIDP_STATUS_SUCCESS
                        && usages[..n as usize].contains(&USAGE_TIP)
                        && (!f.confidence || usages[..n as usize].contains(&USAGE_CONFIDENCE))
                };
                self.frame.insert(id, (tip, x as f64 / f.max_x, 1.0 - y as f64 / f.max_y));
                self.seen += 1;
            }
            if self.expect > 0 && self.seen >= self.expect {
                let mut ids: Vec<&u32> = self.frame.keys().collect();
                ids.sort();
                done = Some(
                    ids.into_iter()
                        .filter_map(|id| self.frame.get(id))
                        .filter(|c| c.0)
                        .map(|c| Touch { x: c.1.clamp(0.0, 1.0), y: c.2.clamp(0.0, 1.0) })
                        .collect(),
                );
                self.expect = 0;
            }
        }
        done
    }
}

// ---------------------------------------------------------------- scroll sink

/// A small invisible window kept under the parked pointer while a device is used.
pub struct Sink {
    hwnd: HWND,
}

/// Messages the sink window passes on to its owner (wParam/lParam as received).
pub const WM_SINK_WHEEL: u32 = WM_APP + 30;

unsafe extern "system" fn sink_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Hand the scroll to the owner window (the core thread's), tagged with
            // its direction (0 vertical, 1 horizontal).
            let owner = unsafe { GetWindow(h, GW_OWNER) }.ok();
            if let Some(o) = owner {
                // wParam as received (keys in the low word, delta in the high word);
                // lParam: 0 vertical, 1 horizontal.
                let _ = l;
                unsafe {
                    let _ = PostMessageW(Some(o), WM_SINK_WHEEL, w, LPARAM((m == WM_MOUSEHWHEEL) as isize));
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            unsafe { SetCursor(None) };
            LRESULT(1)
        }
        _ => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

impl Sink {
    /// Created hidden, owned by `owner` (which gets `WM_SINK_WHEEL`).
    pub fn new(owner: HWND) -> Option<Self> {
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let class = w!("oneCursorSink");
            let wc = WNDCLASSW { lpfnWndProc: Some(sink_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                Some(inst.into()),
                None,
            )
            .ok()?;
            // Nearly transparent, but still there for the pointer (fully transparent
            // windows don't receive mouse input).
            let _ = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 1, LWA_ALPHA);
            Some(Sink { hwnd })
        }
    }

    pub fn show_at(&self, p: Point) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), p.x as i32 - 48, p.y as i32 - 48, 96, 96, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
