//! Log lines to `%LOCALAPPDATA%\oneCursor\oneCursor.log` (and stderr), from any thread.
//!
//! Lines are written by a thread of their own: the input hooks log too, and must never
//! wait for a disk. What is never logged: typed keys, clipboard text, anything sent to
//! a device.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static T0: OnceLock<Instant> = OnceLock::new();
static OUT: OnceLock<Sender<Msg>> = OnceLock::new();
static FILE: Mutex<Option<Log>> = Mutex::new(None);

/// The log starts over past this size (the previous one is kept as `oneCursor.old.log`).
const MAX_BYTES: u64 = 1024 * 1024;

enum Msg {
    Line(String),
    Flush(Sender<()>),
}

struct Log {
    path: PathBuf,
    file: File,
    bytes: u64,
}

impl Log {
    fn open(path: PathBuf) -> Option<Log> {
        let file = OpenOptions::new().create(true).append(true).open(&path).ok()?;
        let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        Some(Log { path, file, bytes })
    }
}

fn write(l: &str) {
    let _ = std::io::stderr().write_all(l.as_bytes());
    let mut g = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|f| f.bytes > MAX_BYTES) {
        let path = g.take().map(|f| f.path).unwrap_or_default();
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
        *g = Log::open(path);
    }
    if let Some(f) = g.as_mut() {
        f.bytes += l.len() as u64;
        let _ = f.file.write_all(l.as_bytes());
    }
}

pub fn init(path: &std::path::Path) {
    T0.get_or_init(Instant::now);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Log::open(path.to_path_buf());
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new().name("oneCursor log".into()).spawn(move || {
        while let Ok(m) = rx.recv() {
            match m {
                Msg::Line(l) => write(&l),
                Msg::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    if spawned.is_ok() {
        let _ = OUT.set(tx);
    }
}

fn stamp(s: &str) -> String {
    format!("[{:9.3}] {s}\n", T0.get_or_init(Instant::now).elapsed().as_secs_f64())
}

pub fn line(s: &str) {
    let l = stamp(s);
    match OUT.get() {
        Some(tx) => {
            let _ = tx.send(Msg::Line(l));
        }
        None => write(&l),
    }
}

/// Write at once, from this thread (the app is about to end).
pub fn last_words(s: &str) {
    flush();
    write(&stamp(s));
}

/// Wait until everything logged so far is in the file.
pub fn flush() {
    if let Some(tx) = OUT.get() {
        let (done, wait) = channel();
        if tx.send(Msg::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_millis(500));
        }
    }
}
