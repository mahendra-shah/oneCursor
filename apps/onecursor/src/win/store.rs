//! Settings on disk, so that no accident loses them: a file that can't be read is set
//! aside (never overwritten), the previous version is kept, and saving happens on a
//! thread of its own. Also the few settings only the Windows app has.

use oc_config::{ConfigError, Settings};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

fn beside(path: &Path, ext: &str) -> PathBuf {
    path.with_extension(ext)
}

fn read(path: &Path) -> Result<Option<Settings>, String> {
    // Antivirus, backup and sync tools hold files for a moment, often right at sign-in.
    let mut last = String::new();
    for i in 0..12 {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(120));
        }
        match std::fs::read_to_string(path) {
            Ok(s) if s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).is_empty() => return Err("the file is empty".into()),
            Ok(s) => return Settings::from_toml(&s).map(Some).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(ConfigError::Io(e).to_string()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

/// Load the settings, and what to say about it if something was wrong. An unreadable
/// file is kept as `config.bad.toml`; the previous good version takes its place.
pub fn load(path: &Path) -> (Settings, Option<String>) {
    let why = match read(path) {
        Ok(Some(s)) => return (s, None),
        Ok(None) => return (Settings::default(), None),
        Err(e) => e,
    };
    let bad = beside(path, "bad.toml");
    if std::fs::copy(path, &bad).is_err() {
        let _ = std::fs::rename(path, &bad);
    }
    match read(&beside(path, "bak.toml")) {
        Ok(Some(s)) => (s, Some(format!("settings unreadable ({why}); using the previous version, the unreadable file is {}", bad.display()))),
        _ => (Settings::default(), Some(format!("settings unreadable ({why}) and no earlier version; starting fresh, the unreadable file is {}", bad.display()))),
    }
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    let tmp = beside(path, "toml.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    // On disk before it replaces the old one: a power cut must not leave an empty file.
    f.sync_all()?;
    drop(f);
    if std::fs::read_to_string(path).is_ok_and(|s| Settings::from_toml(&s).is_ok() && !s.trim().is_empty()) {
        let _ = std::fs::copy(path, beside(path, "bak.toml"));
    }
    std::fs::rename(&tmp, path)
}

/// Saves on its own thread; the newest version wins, and a failed save is tried again.
pub struct Saver {
    tx: Option<Sender<String>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Saver {
    pub fn new(path: PathBuf) -> Saver {
        let (tx, rx) = channel::<String>();
        let thread = std::thread::Builder::new().name("oneCursor settings".into()).spawn(move || run(&path, &rx)).ok();
        Saver { tx: Some(tx), thread }
    }

    pub fn save(&self, s: &Settings) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(s.to_toml());
        }
    }
}

fn run(path: &Path, rx: &Receiver<String>) {
    while let Ok(mut text) = rx.recv() {
        let mut tries = 0;
        loop {
            while let Ok(newer) = rx.try_recv() {
                text = newer;
            }
            match write(path, &text) {
                Ok(()) => break,
                Err(e) => {
                    tries += 1;
                    if tries == 1 || tries == 10 {
                        log!("could not save settings: {e}{}", if tries == 1 { "; trying again" } else { "; giving up for now" });
                    }
                    if tries >= 10 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        // Quitting: finish what is still to be written.
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeChoice {
    #[default]
    Windows,
    Light,
    Dark,
}

/// Settings of the Windows app alone, in a small file of their own (`windows.txt`,
/// `name = value` lines).
#[derive(Clone, PartialEq, Debug)]
pub struct Prefs {
    pub theme: ThemeChoice,
    /// Size of everything in the window, in percent.
    pub size: u32,
    /// Full-screen games keep the pointer.
    pub games: bool,
    /// Ctrl+Alt+1…9 and Ctrl+Alt+W work from this PC (on a device they always do).
    pub keys: bool,
    /// The user has read what the app does and turned it on.
    pub welcomed: bool,
    /// The user has been on a device and back: no more "how to come back" reminders.
    pub been_back: bool,
    /// The iPhone's last step (AssistiveTouch) is done: stop asking.
    pub touch_done: bool,
    /// "Closing keeps it running" has been said.
    pub closed_told: bool,
    /// Devices reached by shortcut or "Control now" only, by Bluetooth id.
    pub no_edge: Vec<String>,
}

pub const SIZES_PCT: [u32; 5] = [100, 115, 130, 150, 175];

impl Default for Prefs {
    fn default() -> Self {
        Prefs { theme: ThemeChoice::Windows, size: 100, games: true, keys: true, welcomed: false, been_back: false, touch_done: false, closed_told: false, no_edge: Vec::new() }
    }
}

impl Prefs {
    pub fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        for (k, v) in s.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())) {
            let on = v == "yes";
            match k {
                "theme" => p.theme = match v { "light" => ThemeChoice::Light, "dark" => ThemeChoice::Dark, _ => ThemeChoice::Windows },
                "size" => p.size = v.parse().ok().filter(|n| (100..=250).contains(n)).unwrap_or(100),
                "games_keep_pointer" => p.games = on,
                "shortcuts" => p.keys = on,
                "welcomed" => p.welcomed = on,
                "been_back" => p.been_back = on,
                "iphone_pointer_on" => p.touch_done = on,
                "told_about_closing" => p.closed_told = on,
                "no_edge" if !v.is_empty() => p.no_edge.push(v.to_string()),
                _ => {}
            }
        }
        p
    }

    pub fn text(&self) -> String {
        let yn = |b: bool| if b { "yes" } else { "no" };
        let theme = match self.theme { ThemeChoice::Windows => "windows", ThemeChoice::Light => "light", ThemeChoice::Dark => "dark" };
        let mut s = format!(
            "theme = {theme}\nsize = {}\ngames_keep_pointer = {}\nshortcuts = {}\nwelcomed = {}\nbeen_back = {}\niphone_pointer_on = {}\ntold_about_closing = {}\n",
            self.size, yn(self.games), yn(self.keys), yn(self.welcomed), yn(self.been_back), yn(self.touch_done), yn(self.closed_told)
        );
        for p in &self.no_edge {
            s.push_str(&format!("no_edge = {p}\n"));
        }
        s
    }

    pub fn load(path: &Path) -> Prefs {
        std::fs::read_to_string(path).map(|s| Prefs::parse(&s)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        let tmp = beside(path, "tmp");
        if let Err(e) = std::fs::write(&tmp, self.text()).and_then(|()| std::fs::rename(&tmp, path)) {
            log!("could not save {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("onecursor-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn with_device() -> Settings {
        let mut s = Settings::default();
        s.register("peer-1");
        s
    }

    #[test]
    fn a_damaged_file_is_kept_and_the_previous_version_used() {
        let d = folder("damaged");
        let p = d.join("config.toml");
        {
            let s = Saver::new(p.clone());
            s.save(&with_device());
        }
        let mut two = with_device();
        two.register("peer-2");
        write(&p, &two.to_toml()).unwrap();
        for broken in ["", "\0\0\0\0", "devices = 7"] {
            std::fs::write(&p, broken).unwrap();
            let (s, why) = load(&p);
            assert_eq!(s.devices.len(), 1, "the version before the last save");
            assert!(why.is_some());
            assert_eq!(std::fs::read_to_string(d.join("config.bad.toml")).unwrap(), broken);
        }
        // Saving over a damaged file must not replace the good backup with it.
        write(&p, &two.to_toml()).unwrap();
        assert_eq!(read(&d.join("config.bak.toml")).unwrap().unwrap().devices.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_first_start_has_no_file_and_no_complaint() {
        let d = folder("first");
        let (s, why) = load(&d.join("config.toml"));
        assert!(s.devices.is_empty() && why.is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn windows_settings_round_trip() {
        let p = Prefs { theme: ThemeChoice::Light, size: 150, games: false, keys: false, welcomed: true, been_back: true, touch_done: true, closed_told: true, no_edge: vec!["BluetoothLE#a-b".into()] };
        assert_eq!(Prefs::parse(&p.text()), p);
        assert_eq!(Prefs::parse("nonsense\nsize = 9000"), Prefs::default());
    }
}
