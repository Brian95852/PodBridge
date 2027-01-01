//! Log file in %LOCALAPPDATA%\PodBridge. Failing to write it must not affect audio, so errors are ignored.

use crate::settings;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use windows::Win32::System::SystemInformation::GetLocalTime;

const MAX_BYTES: u64 = 1024 * 1024;
static GATE: Mutex<()> = Mutex::new(());

pub fn write(line: &str) {
    let _gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let folder = settings::folder();
    let path = folder.join("log.txt");
    let _ = fs::create_dir_all(folder);
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = fs::rename(&path, folder.join("log.txt.1"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{} {line}\r", timestamp());
    }
}

fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}
