//! Small Windows services: folders, single instance, open at login, clipboard,
//! process memory/CPU, and the panic/exit safety net.

use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetProcessTimes};
use windows::core::{HSTRING, PCWSTR, w};

fn env_dir(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_else(|| ".".into()))
}

/// `%APPDATA%\oneCursor`: settings (roams with the user, like the Mac's Application Support).
pub fn settings_dir() -> PathBuf {
    env_dir("APPDATA").join("oneCursor")
}

/// `%LOCALAPPDATA%\oneCursor`: log and machine-local state.
pub fn data_dir() -> PathBuf {
    let d = env_dir("LOCALAPPDATA").join("oneCursor");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Holds the single-instance mutex for the life of the process.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `None` if another oneCursor already runs in this session.
pub fn single_instance() -> Option<Instance> {
    single_instance_named("Local\\oneCursor.instance")
}

/// As `single_instance`, under another name (test copies).
pub fn single_instance_named(name: &str) -> Option<Instance> {
    unsafe {
        let h = CreateMutexW(None, true, &HSTRING::from(name)).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return None;
        }
        Some(Instance(h))
    }
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("oneCursor");

fn run_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut k = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut k).ok().ok()? };
    Some(k)
}

/// Is oneCursor set to start at sign-in (per user, no admin needed)?
pub fn login_item() -> bool {
    let Some(k) = run_key(KEY_READ) else { return false };
    let found = unsafe { RegQueryValueExW(k, RUN_VALUE, None, None, None, None).is_ok() };
    unsafe {
        let _ = RegCloseKey(k);
    }
    found
}

pub fn set_login_item(on: bool) -> bool {
    let Some(k) = run_key(KEY_SET_VALUE) else { return false };
    let ok = unsafe {
        if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let cmd = format!("\"{exe}\" --login");
            let wide: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(k, RUN_VALUE, None, REG_SZ, Some(bytes)).is_ok()
        } else {
            let r = RegDeleteValueW(k, RUN_VALUE);
            r.is_ok() || r == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND
        }
    };
    unsafe {
        let _ = RegCloseKey(k);
    }
    ok
}

/// This PC's clipboard as plain text.
pub fn clipboard_text() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

/// Memory in use (MB): the working set, as Task Manager's details show it.
pub fn memory_mb() -> f64 {
    let mut c = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
    }
    c.WorkingSetSize as f64 / 1_048_576.0
}

/// CPU seconds used by this process so far (user + kernel).
pub fn cpu_seconds() -> f64 {
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    t(k) + t(u)
}

/// Open a file or folder with its default app.
pub fn open_path(p: &std::path::Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(p.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// Open a Settings page (`ms-settings:bluetooth`).
pub fn open_uri(uri: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(uri), None, None, SW_SHOWNORMAL);
    }
}

/// False while a secure screen has the input (Ctrl+Alt+Del, UAC prompt, lock
/// screen): the hooks see nothing then, so control must be back on this PC.
pub fn input_desktop_is_default() -> bool {
    use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME};
    unsafe {
        let Ok(d) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else { return false };
        let mut buf = [0u16; 64];
        let mut n = 0u32;
        let ok = GetUserObjectInformationW(windows::Win32::Foundation::HANDLE(d.0), UOI_NAME, Some(buf.as_mut_ptr() as _), (buf.len() * 2) as u32, Some(&mut n)).is_ok();
        let _ = CloseDesktop(d);
        let name = String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1).min(buf.len())]);
        !ok || name.eq_ignore_ascii_case("Default")
    }
}

// ------------------------------------------------------- touchpad gestures

/// Three- and four-finger touchpad gestures are run by Windows itself, before any
/// app sees them, and Windows doesn't apply a settings change made by another app
/// until sign-out. Earlier builds switched them off per session; this puts back
/// what such a build saved, if anything.
const TOUCHPAD_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad");
const GESTURES: [&str; 4] = ["ThreeFingerSlideEnabled", "FourFingerSlideEnabled", "ThreeFingerTapEnabled", "FourFingerTapEnabled"];

fn gestures_marker() -> PathBuf {
    data_dir().join("touchpad-gestures-saved")
}

fn touchpad_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut k = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, TOUCHPAD_KEY, None, access, &mut k).ok().ok()? };
    Some(k)
}

fn read_dword(k: HKEY, name: &str) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 4u32;
    let ok = unsafe { RegQueryValueExW(k, &HSTRING::from(name), None, None, Some(&mut v as *mut u32 as *mut u8), Some(&mut n)).is_ok() };
    ok.then_some(v)
}

fn write_dword(k: HKEY, name: &str, v: u32) -> bool {
    use windows::Win32::System::Registry::REG_DWORD;
    unsafe { RegSetValueExW(k, &HSTRING::from(name), None, REG_DWORD, Some(&v.to_le_bytes())).is_ok() }
}

/// `SPI_GETTOUCHPADPARAMETERS` / `SPI_SETTOUCHPADPARAMETERS` (Windows 11; not in
/// this `windows` crate version). `TOUCHPAD_PARAMETERS` v1 is 11 32-bit fields.
const SPI_GETTOUCHPADPARAMETERS: u32 = 0x00AE;
const SPI_SETTOUCHPADPARAMETERS: u32 = 0x00AF;

/// Ask Windows to apply the touchpad settings again: read them and write them back
/// unchanged through the official call, so the touchpad picks up the registry.
fn reapply_touchpad_settings() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPIF_SENDCHANGE, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut p = [0u32; 11];
    p[0] = 1; // version 1
    unsafe {
        SystemParametersInfoW(SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETTOUCHPADPARAMETERS), 44, Some(p.as_mut_ptr() as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
            && SystemParametersInfoW(SYSTEM_PARAMETERS_INFO_ACTION(SPI_SETTOUCHPADPARAMETERS), 44, Some(p.as_mut_ptr() as _), SPIF_SENDCHANGE).is_ok()
    }
}

/// Tell the touchpad settings to re-read (the Settings app does the same broadcast).
fn announce_touchpad_change() {
    reapply_touchpad_settings();
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
    let area = HSTRING::from("PrecisionTouchPad");
    unsafe {
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(area.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None);
    }
}

/// Put back gesture settings an earlier build saved (no-op otherwise).
pub fn restore_touchpad_gestures() -> bool {
    let Ok(saved) = std::fs::read_to_string(gestures_marker()) else { return false };
    let Some(k) = touchpad_key(KEY_SET_VALUE) else { return false };
    for line in saved.lines() {
        let Some((name, v)) = line.split_once('=') else { continue };
        if !GESTURES.contains(&name) {
            continue;
        }
        match v.trim().parse::<u32>() {
            Ok(v) => {
                write_dword(k, name, v);
            }
            Err(_) => unsafe {
                let _ = RegDeleteValueW(k, &HSTRING::from(name));
            },
        }
    }
    unsafe {
        let _ = RegCloseKey(k);
    }
    let _ = std::fs::remove_file(gestures_marker());
    announce_touchpad_change();
    true
}

// ------------------------------------------- swipes for devices only (user choice)

const SWIPES: [&str; 2] = ["ThreeFingerSlideEnabled", "FourFingerSlideEnabled"];

fn swipes_marker() -> PathBuf {
    data_dir().join("touchpad-swipes-original")
}

/// Are Windows' own 3- and 4-finger swipes set to "Nothing"?
pub fn swipes_off() -> bool {
    use windows::Win32::System::Registry::KEY_QUERY_VALUE;
    let Some(k) = touchpad_key(KEY_QUERY_VALUE) else { return false };
    let off = SWIPES.iter().all(|n| read_dword(k, n) == Some(0));
    unsafe {
        let _ = RegCloseKey(k);
    }
    off
}

/// Set Windows' 3- and 4-finger swipes to "Nothing" (so a swipe only reaches the
/// device) or back to what they were. Windows may apply it only after sign-out;
/// the Settings app applies it at once.
pub fn set_swipes_off(off: bool) -> bool {
    use windows::Win32::System::Registry::KEY_QUERY_VALUE;
    let Some(k) = touchpad_key(KEY_QUERY_VALUE | KEY_SET_VALUE) else { return false };
    let ok = if off {
        if !swipes_marker().exists() {
            let saved: Vec<String> = SWIPES.iter().map(|n| format!("{n}={}", read_dword(k, n).map_or("-".to_string(), |v| v.to_string()))).collect();
            let _ = std::fs::write(swipes_marker(), saved.join("\n"));
        }
        SWIPES.iter().all(|n| write_dword(k, n, 0))
    } else {
        let saved = std::fs::read_to_string(swipes_marker()).unwrap_or_default();
        for n in SWIPES {
            let v = saved.lines().find_map(|l| l.strip_prefix(&format!("{n}="))).and_then(|v| v.trim().parse::<u32>().ok());
            match v {
                // Back to what it was; with nothing saved, back to "switch apps" (Windows' default).
                Some(v) if v != 0 => {
                    write_dword(k, n, v);
                }
                Some(_) => {}
                None => unsafe {
                    let _ = RegDeleteValueW(k, &HSTRING::from(n));
                },
            }
        }
        let _ = std::fs::remove_file(swipes_marker());
        true
    };
    unsafe {
        let _ = RegCloseKey(k);
    }
    announce_touchpad_change();
    ok
}
