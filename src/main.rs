#![windows_subsystem = "windows"]

mod audio;
mod cli;
mod config;
mod daemon;
mod hotkey;
mod input;
mod languages;
mod lazy_win;
mod logging;
mod setup;
mod win_util;
mod worker;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

use crate::win_util::{last_win32_error_code, to_wide};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // 1. Internal isolated ASR worker mode
    if args.first().map(String::as_str) == Some("--worker") {
        let pipe_idx = args.iter().position(|a| a == "--pipe");
        let Some(pipe_name) = pipe_idx.and_then(|i| args.get(i + 1)) else {
            std::process::exit(2);
        };
        let code = worker::process::run_worker(pipe_name);
        std::process::exit(code);
    }

    // 2. CLI / Setup mode
    if !args.is_empty() {
        let code = cli::run(&args);
        std::process::exit(code);
    }

    // 3. Single-instance tray daemon mode
    let mutex_name = to_wide(r"Local\KerkenezSpeech_Daemon_Mutex");
    let mutex = unsafe { CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) };
    let Ok(hmutex) = mutex else {
        std::process::exit(1);
    };

    if last_win32_error_code() == ERROR_ALREADY_EXISTS.0 {
        unsafe {
            let _ = CloseHandle(hmutex);
        }
        std::process::exit(0);
    }

    let exit_code = daemon::tray::run_daemon();

    unsafe {
        let _ = CloseHandle(hmutex);
    }
    std::process::exit(exit_code);
}
