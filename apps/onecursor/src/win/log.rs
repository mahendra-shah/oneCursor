//! Log lines to `%LOCALAPPDATA%\oneCursor\oneCursor.log` (and stderr), from any thread.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static T0: OnceLock<Instant> = OnceLock::new();
static FILE: OnceLock<Mutex<Option<File>>> = OnceLock::new();

/// Keep the log from growing without bound: start over past this size.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub fn init(path: &std::path::Path) {
    T0.get_or_init(Instant::now);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("old.log"));
    }
    let f = OpenOptions::new().create(true).append(true).open(path).ok();
    let _ = FILE.set(Mutex::new(f));
}

pub fn line(s: &str) {
    let t = T0.get_or_init(Instant::now).elapsed().as_secs_f64();
    let l = format!("[{t:9.3}] {s}\n");
    eprint!("{l}");
    if let Some(m) = FILE.get()
        && let Ok(mut g) = m.lock()
        && let Some(f) = g.as_mut()
    {
        let _ = f.write_all(l.as_bytes());
        let _ = f.flush();
    }
}
