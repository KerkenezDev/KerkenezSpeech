use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::win_util::local_appdata_dir;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MB

struct LogState {
    path: PathBuf,
    backup_path: PathBuf,
    file: Option<File>,
    written_bytes: u64,
}

static LOGGER: Mutex<Option<LogState>> = Mutex::new(None);

pub fn log_file_path() -> PathBuf {
    local_appdata_dir()
        .join("Kerkenez")
        .join("speech")
        .join("daemon.log")
}

pub fn init(role: &str) {
    let path = log_file_path();
    let backup_path = path.with_extension("log.1");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let existing_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if existing_len > MAX_LOG_BYTES {
        let _ = fs::remove_file(&backup_path);
        let _ = fs::rename(&path, &backup_path);
    }

    let file = OpenOptions::new().create(true).append(true).open(&path).ok();
    let written_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

    if let Ok(mut guard) = LOGGER.lock() {
        *guard = Some(LogState {
            path,
            backup_path,
            file,
            written_bytes,
        });
    }

    write_line("INFO", &format!("=== KerkenezSpeech ({role}) started (pid={}) ===", std::process::id()));
}

fn format_timestamp() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

pub fn write_line(level: &str, msg: &str) {
    if cfg!(test) {
        return;
    }
    let line = format!("[{}] [{}] {}\n", format_timestamp(), level, msg);

    let Ok(mut guard) = LOGGER.lock() else {
        return;
    };

    if guard.is_none() {
        // Lazy-initialize if called before init()
        let path = log_file_path();
        let backup_path = path.with_extension("log.1");
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        let written_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        *guard = Some(LogState {
            path,
            backup_path,
            file,
            written_bytes,
        });
    }

    if let Some(state) = guard.as_mut() {
        if state.written_bytes > MAX_LOG_BYTES {
            state.file = None;
            let _ = fs::remove_file(&state.backup_path);
            let _ = fs::rename(&state.path, &state.backup_path);
            state.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&state.path)
                .ok();
            state.written_bytes = 0;
        }

        if let Some(f) = state.file.as_mut() {
            if f.write_all(line.as_bytes()).is_ok() {
                let _ = f.flush();
                state.written_bytes += line.len() as u64;
            }
        }
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::logging::write_line("INFO", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::logging::write_line("WARN", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::logging::write_line("ERROR", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::logging::write_line("DEBUG", &format!($($arg)*))
    };
}
