//! Minimal logger: stderr + a log file in the data directory (release builds have no console).

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

static SINK: OnceLock<Mutex<File>> = OnceLock::new();

pub fn init(path: &Path) {
    if let Ok(f) = File::create(path) {
        let _ = SINK.set(Mutex::new(f));
    }
}

pub fn write(msg: &str) {
    eprintln!("{msg}");
    if let Some(m) = SINK.get() {
        if let Ok(mut f) = m.lock() {
            let _ = writeln!(f, "[{}] {msg}", crate::util::now_secs());
        }
    }
}

#[macro_export]
macro_rules! logln {
    ($($t:tt)*) => { $crate::logger::write(&format!($($t)*)) };
}
