use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType, WriteFile};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
    STD_OUTPUT_HANDLE,
};

use crate::config;
use crate::daemon::ipc;
use crate::setup;

pub fn ensure_console(allow_alloc: bool) {
    unsafe {
        let h_out = GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or(INVALID_HANDLE_VALUE);
        let ftype = if h_out != INVALID_HANDLE_VALUE && !h_out.0.is_null() {
            GetFileType(h_out)
        } else {
            FILE_TYPE_UNKNOWN
        };

        // If already redirected to pipe or file, keep existing handles untouched
        if ftype != FILE_TYPE_UNKNOWN {
            return;
        }

        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() && allow_alloc {
            let _ = AllocConsole();
        }
    }
}

pub fn print_out(s: &str) {
    unsafe {
        if let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE)
            && h != INVALID_HANDLE_VALUE
            && !h.0.is_null()
        {
            let mut written = 0u32;
            let _ = WriteFile(h, Some(s.as_bytes()), Some(&mut written), None);
            return;
        }
    }
    print!("{s}");
}

pub fn print_err(s: &str) {
    unsafe {
        if let Ok(h) = GetStdHandle(STD_ERROR_HANDLE)
            && h != INVALID_HANDLE_VALUE
            && !h.0.is_null()
        {
            let mut written = 0u32;
            let _ = WriteFile(h, Some(s.as_bytes()), Some(&mut written), None);
            return;
        }
    }
    eprint!("{s}");
}

pub fn run(args: &[String]) -> i32 {
    let first = args[0].to_ascii_lowercase();
    let has_json = args.iter().any(|a| a == "--json");
    let is_quiet = args.iter().any(|a| a == "--quiet" || a == "-q");

    match first.as_str() {
        "-h" | "--help" | "help" => {
            ensure_console(false);
            print_help();
            0
        }
        "-v" | "--version" | "version" => {
            ensure_console(false);
            print_out(&format!("KerkenezSpeech v{}\n", config::CURRENT_VERSION));
            0
        }
        "--install" | "install" => {
            ensure_console(!is_quiet);
            setup::run_install(is_quiet)
        }
        "--uninstall" | "-u" | "/uninstall" | "uninstall" => {
            ensure_console(false);
            setup::run_uninstall(is_quiet)
        }
        "download-model" => {
            ensure_console(false);
            let id = args.get(1).map(String::as_str).unwrap_or("nemotron-int8");
            setup::run_download_model_cmd(id)
        }
        "toggle" | "start" | "stop" | "status" | "unload" | "reload" | "quit" | "exit" => {
            ensure_console(false);
            match ipc::send_ipc_request(&first) {
                Ok(resp) => {
                    if has_json {
                        let json = serde_json::to_string_pretty(&resp).unwrap_or_default();
                        print_out(&format!("{json}\n"));
                    } else if first == "status" {
                        if let Some(snap) = resp.snapshot {
                            print_out(&format!(
                                "State: {} | Model: {} | Lang: {} | Hotkey: {} | Daemon RAM: {:.1} MB\n",
                                snap.state,
                                snap.model_id,
                                snap.language,
                                snap.hotkey_active.as_deref().unwrap_or("none"),
                                snap.private_mb
                            ));
                        } else {
                            print_out(&format!("{}\n", resp.message));
                        }
                    } else {
                        print_out(&format!("{}\n", resp.message));
                    }
                    if resp.ok { 0 } else { 1 }
                }
                Err(err) => {
                    if has_json {
                        let payload = serde_json::json!({
                            "ok": false,
                            "running": false,
                            "message": err
                        });
                        print_out(&format!("{}\n", serde_json::to_string_pretty(&payload).unwrap()));
                    } else {
                        print_err(&format!("{err}\n"));
                    }
                    1
                }
            }
        }
        other => {
            ensure_console(false);
            print_err(&format!("Unknown command '{other}'. Run with --help for usage.\n"));
            2
        }
    }
}

fn print_help() {
    let help = format!(
        "KerkenezSpeech v{} — Always-On Windows Voice Keyboard Daemon\n\
         \n\
         USAGE:\n\
           KerkenezSpeech.exe                 Start tray daemon (default)\n\
           KerkenezSpeech.exe <COMMAND>       Control running daemon or setup\n\
         \n\
         DAEMON COMMANDS:\n\
           status [--json]    Query daemon state, active hotkey, worker PID & RAM\n\
           toggle             Toggle dictation listening\n\
           start              Start dictation\n\
           stop               Stop dictation\n\
           unload             Unload ASR worker process from RAM\n\
           reload             Reload %APPDATA%\\Kerkenez\\speech\\config.json\n\
           quit               Stop daemon cleanly\n\
         \n\
         SETUP COMMANDS:\n\
           --install [--quiet]     Install binaries, shortcuts, and ASR model\n\
           --uninstall [--quiet]   Uninstall application and remove shortcuts/config\n\
           download-model <id>     Download nemotron-int8 | zipformer-en | zipformer-bilingual\n\
           --version               Print version\n\
           --help                  Show this help\n",
        config::CURRENT_VERSION
    );
    print_out(&help);
}
