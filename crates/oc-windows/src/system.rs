//! Small Windows services: folders, single instance, open at login, clipboard,
//! process memory/CPU, and the panic/exit safety net.

use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetProcessTimes};
use windows::core::{HSTRING, PCWSTR, w};

/// A development switch from the environment (`ONECURSOR_…`). Release builds ignore them all.
pub fn dev_env(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) { std::env::var_os(name) } else { None }
}

/// A scripted test copy (`ONECURSOR_DRIVE`, development builds): it changes nothing on
/// this PC outside its own folder, stays off the air and never hooks input.
pub fn dry() -> bool {
    static DRY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DRY.get_or_init(|| dev_env("ONECURSOR_DRIVE").is_some())
}

/// What a dry run would have done outside its folder, for the test driver to report.
pub static WOULD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn would(what: String) {
    if let Ok(mut v) = WOULD.lock() {
        v.push(what);
    }
}

fn env_dir(var: &str) -> PathBuf {
    let home = || std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("AppData").join(if var == "APPDATA" { "Roaming" } else { "Local" }));
    std::env::var_os(var).map(PathBuf::from).or_else(home).unwrap_or_else(std::env::temp_dir)
}

/// `%APPDATA%\oneCursor`: settings (roams with the user, like the Mac's Application Support).
pub fn settings_dir() -> PathBuf {
    env_dir("APPDATA").join("oneCursor")
}

/// `%LOCALAPPDATA%\oneCursor`: log and machine-local state.
pub fn data_dir() -> PathBuf {
    if let Some(d) = dev_env("ONECURSOR_DRIVE") {
        return PathBuf::from(d);
    }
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

/// Running from a Microsoft Store (MSIX) package?
pub fn packaged() -> bool {
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| {
        let mut n = 0u32;
        // 15700 (APPMODEL_ERROR_NO_PACKAGE) outside a package.
        unsafe { GetCurrentPackageFullName(&mut n, None) }.0 != 15700
    })
}

/// Whether Windows started this copy at sign-in (Store package; a normal install is
/// started with `--login` instead).
pub fn started_by_startup_task() -> bool {
    use windows::ApplicationModel::{Activation::ActivationKind, AppInstance};
    packaged() && AppInstance::GetActivatedEventArgs().and_then(|a| a.Kind()).is_ok_and(|k| k == ActivationKind::StartupTask)
}

/// Must match the manifest (packaging/windows/AppxManifest.template.xml).
const STARTUP_TASK: PCWSTR = w!("oneCursorStartup");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("oneCursor");

fn run_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut k = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, access, &mut k).ok().ok()? };
    Some(k)
}

/// Whether oneCursor starts at sign-in, as last read (0 no, 1 yes).
static LOGIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Is oneCursor set to start at sign-in? The last known answer: never waits.
pub fn login_item() -> bool {
    LOGIN.load(std::sync::atomic::Ordering::Relaxed)
}

fn startup_task() -> windows::core::Result<windows::ApplicationModel::StartupTask> {
    windows::ApplicationModel::StartupTask::GetAsync(&HSTRING::from_wide(unsafe { STARTUP_TASK.as_wide() }))?.get()
}

/// Read the setting from Windows (may wait briefly: not on the core thread's hot path).
pub fn refresh_login_item() -> bool {
    use windows::ApplicationModel::StartupTaskState as S;
    let on = if dry() {
        login_item()
    } else if packaged() {
        startup_task().and_then(|t| t.State()).is_ok_and(|s| s == S::Enabled || s == S::EnabledByPolicy)
    } else {
        run_key(KEY_READ).is_some_and(|k| unsafe {
            let found = RegQueryValueExW(k, RUN_VALUE, None, None, None, None).is_ok();
            let _ = RegCloseKey(k);
            found
        })
    };
    LOGIN.store(on, std::sync::atomic::Ordering::Relaxed);
    on
}

/// Turn starting at sign-in on or off (per user, no admin needed). False if Windows
/// kept it as it was: the user or their organisation turned it off in Settings, and
/// only they can turn it on again there.
pub fn set_login_item(on: bool) -> bool {
    use windows::ApplicationModel::StartupTaskState as S;
    if dry() {
        LOGIN.store(on, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    if packaged() {
        let _ = startup_task().and_then(|t| if on { t.RequestEnableAsync()?.get() } else { t.Disable().map(|()| S::Disabled) });
        return refresh_login_item() == on;
    }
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
    refresh_login_item();
    ok
}

/// Where a file really is. Inside a Store package `%APPDATA%` is redirected, and other
/// apps (Notepad, Explorer) only find the file at its real place.
pub fn real_path(p: &std::path::Path) -> PathBuf {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
    let Ok(f) = std::fs::File::open(p) else { return p.to_path_buf() };
    let mut buf = [0u16; 1024];
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= buf.len() {
        return p.to_path_buf();
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    match s.strip_prefix(r"\\?\") {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => p.to_path_buf(),
    }
}

/// This PC's clipboard as plain text.
pub fn clipboard_text() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        // Clipboard managers and remote desktop hold it for a moment now and then.
        let open = (0..8).any(|i| {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            OpenClipboard(None).is_ok()
        });
        if !open {
            return None;
        }
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            let max = GlobalSize(g) / 2;
            while n < max && *p.add(n) != 0 {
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

/// Open something with its default app. On a thread of its own: starting Settings can
/// take a second, and the caller may be the thread every key and mouse move waits for.
fn shell_open(what: HSTRING) {
    let _ = std::thread::Builder::new().name("oneCursor open".into()).spawn(move || unsafe {
        use windows::Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let _ = RoInitialize(RO_INIT_SINGLETHREADED);
        ShellExecuteW(None, w!("open"), &what, None, None, SW_SHOWNORMAL);
    });
}

/// Put text on this PC's clipboard. `h`: a window of the calling thread.
pub fn set_clipboard_text(h: windows::Win32::Foundation::HWND, text: &str) -> bool {
    use windows::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc};
    let t: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(h)).is_err() {
            return false;
        }
        let done = EmptyClipboard().and_then(|_| GlobalAlloc(GMEM_MOVEABLE, t.len() * 2)).and_then(|g| {
            let p = GlobalLock(g) as *mut u16;
            if p.is_null() {
                return Err(windows::core::Error::from_win32());
            }
            std::ptr::copy_nonoverlapping(t.as_ptr(), p, t.len());
            let _ = GlobalUnlock(g);
            // The clipboard owns it from here on.
            SetClipboardData(13, Some(HANDLE(g.0)))
        });
        let _ = CloseClipboard();
        done.is_ok()
    }
}

/// Control Panel's list of programs allowed through the firewall.
pub fn open_firewall_apps() {
    if dry() {
        return would("open the firewall's list of allowed apps".into());
    }
    let _ = std::process::Command::new("control.exe").args(["/name", "Microsoft.WindowsFirewall", "/page", "pageConfigureApps"]).spawn();
}

/// Open a file or folder with its default app.
pub fn open_path(p: &std::path::Path) {
    if dry() {
        return would(format!("open the file {}", p.display()));
    }
    shell_open(HSTRING::from(real_path(p).as_os_str()));
}

/// Open a Settings page (`ms-settings:bluetooth`) or a web page.
pub fn open_uri(uri: &str) {
    if dry() {
        return would(format!("open Windows at {uri}"));
    }
    shell_open(HSTRING::from(uri));
}

/// A value from the user's Windows colour settings (0 or 1).
pub fn theme_value(name: &str) -> Option<u32> {
    let mut k = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"), None, KEY_READ, &mut k).ok().ok()? };
    let v = read_dword(k, name);
    unsafe {
        let _ = RegCloseKey(k);
    }
    v
}

/// Settings › Accessibility › Text size, as a factor (1.0 to 2.25).
pub fn text_size() -> f32 {
    let mut k = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Accessibility"), None, KEY_READ, &mut k).is_err() {
            return 1.0;
        }
        let v = read_dword(k, "TextScaleFactor").unwrap_or(100);
        let _ = RegCloseKey(k);
        (v as f32 / 100.0).clamp(1.0, 2.25)
    }
}

/// A Windows contrast theme is on.
pub fn high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut hc = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some(&mut hc as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
            && hc.dwFlags.0 & HCF_HIGHCONTRASTON.0 != 0
    }
}

/// Settings › Accessibility › Visual effects › Animation effects.
pub fn animations_on() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = windows::core::BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

/// A full-screen game has the pointer: one that Windows runs full screen, or a
/// full-screen app that keeps the pointer inside its window or hides it. (A film or a
/// browser in full screen does neither while the mouse moves.)
pub fn game_has_pointer() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    use windows::Win32::UI::WindowsAndMessaging::*;
    if dry() {
        return false;
    }
    unsafe {
        let Ok(state) = SHQueryUserNotificationState() else { return false };
        if state == QUNS_RUNNING_D3D_FULL_SCREEN {
            return true;
        }
        if state != QUNS_BUSY {
            return false;
        }
        let mut clip = RECT::default();
        let clipped = GetClipCursor(&mut clip).is_ok()
            && ((clip.right - clip.left) < GetSystemMetrics(SM_CXVIRTUALSCREEN) - 1 || (clip.bottom - clip.top) < GetSystemMetrics(SM_CYVIRTUALSCREEN) - 1);
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        clipped || (GetCursorInfo(&mut ci).is_ok() && ci.flags.0 == 0)
    }
}

/// The window in front belongs to a program run as administrator. Windows keeps its
/// keys from every ordinary app, oneCursor included, so what is typed would go to that
/// window and not to the device.
pub fn admin_window_in_front() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    if dry() {
        return false;
    }
    let elevated = |p: HANDLE| unsafe {
        let mut t = HANDLE::default();
        // An ordinary app may not even ask about an elevated one's token.
        if OpenProcessToken(p, TOKEN_QUERY, &mut t).is_err() {
            return GetLastError() == windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0u32;
        let ok = GetTokenInformation(t, TokenElevation, Some(&mut e as *mut _ as _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok();
        let _ = CloseHandle(t);
        ok && e.TokenIsElevated != 0
    };
    static SELF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *SELF.get_or_init(|| elevated(unsafe { GetCurrentProcess() })) {
        return false;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let e = elevated(p);
        let _ = CloseHandle(p);
        e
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

/// Windows runs three- and four-finger swipes itself, before any app sees them, and
/// applies a change to them only when it is made in its own Settings app (a registry
/// write waits for sign-out, and inside a Store package never leaves the package). So
/// oneCursor only reads the setting and takes the user to the right Settings page.
const TOUCHPAD_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad");
const SWIPES: [&str; 2] = ["ThreeFingerSlideEnabled", "FourFingerSlideEnabled"];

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

/// Are Windows' own 3- and 4-finger swipes set to "Nothing"?
pub fn swipes_off() -> bool {
    if dry() {
        return false;
    }
    let Some(k) = touchpad_key(KEY_READ) else { return false };
    let off = SWIPES.iter().all(|n| read_dword(k, n) == Some(0));
    unsafe {
        let _ = RegCloseKey(k);
    }
    off
}

/// Put back touchpad settings that an earlier development build changed and saved
/// (`name=value` lines, `-` for "wasn't set"). Released versions never change them.
pub fn restore_touchpad_gestures() -> bool {
    let mut any = false;
    // A Store package writes to a registry of its own: nothing to put back from there.
    if packaged() {
        return false;
    }
    for marker in ["touchpad-gestures-saved", "touchpad-swipes-original"].map(|m| data_dir().join(m)) {
        let Ok(saved) = std::fs::read_to_string(&marker) else { continue };
        let Some(k) = touchpad_key(KEY_SET_VALUE) else { continue };
        for (name, v) in saved.lines().filter_map(|l| l.split_once('=')).filter(|(n, _)| n.starts_with("ThreeFinger") || n.starts_with("FourFinger")) {
            unsafe {
                let _ = match v.trim().parse::<u32>() {
                    Ok(v) => RegSetValueExW(k, &HSTRING::from(name), None, windows::Win32::System::Registry::REG_DWORD, Some(&v.to_le_bytes())),
                    Err(_) => RegDeleteValueW(k, &HSTRING::from(name)),
                };
            }
        }
        unsafe {
            let _ = RegCloseKey(k);
        }
        let _ = std::fs::remove_file(&marker);
        any = true;
    }
    any
}
