use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};

use crate::daemon::IPC_PIPE_NAME;
use crate::daemon::lifecycle::{DaemonSnapshot, LifecycleHandle, UiNotification};
use crate::win_util::{last_win32_error_code, to_wide};
use crate::{log_info, log_warn};

#[derive(Debug, Serialize, Deserialize)]
pub struct IpcRequest {
    pub cmd: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<DaemonSnapshotJson>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonSnapshotJson {
    pub version: String,
    pub state: String,
    pub model_id: String,
    pub model_name: String,
    pub language: String,
    pub typing_mode: String,
    pub open_mic_mode: bool,
    pub hotkey: String,
    pub hotkey_active: Option<String>,
    pub hotkey_error: Option<String>,
    pub ram_cache_seconds: i32,
    pub standby_remaining_seconds: Option<i32>,
    pub worker_pid: Option<u32>,
    pub daemon_pid: u32,
    pub private_mb: f64,
}

impl From<DaemonSnapshot> for DaemonSnapshotJson {
    fn from(s: DaemonSnapshot) -> Self {
        Self {
            version: s.version,
            state: s.state.as_str().to_string(),
            model_id: s.model_id,
            model_name: s.model_name,
            language: s.language,
            typing_mode: s.typing_mode,
            open_mic_mode: s.open_mic_mode,
            hotkey: s.hotkey,
            hotkey_active: s.hotkey_active,
            hotkey_error: s.hotkey_error,
            ram_cache_seconds: s.ram_cache_seconds,
            standby_remaining_seconds: s.standby_remaining_seconds,
            worker_pid: s.worker_pid,
            daemon_pid: s.daemon_pid,
            private_mb: s.private_mb,
        }
    }
}

pub struct IpcServer {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl IpcServer {
    pub fn start(
        lifecycle: LifecycleHandle,
        notify_activity: impl Fn() + Send + 'static,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&stop_flag);

        let join_handle = thread::Builder::new()
            .name("ipc-server".to_string())
            .stack_size(64 * 1024)
            .spawn(move || {
                ipc_loop(lifecycle, flag_clone, notify_activity);
            })
            .ok();

        Self {
            stop_flag,
            join_handle,
        }
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        // Unblock ConnectNamedPipe by briefly connecting as a dummy client
        let wname = to_wide(IPC_PIPE_NAME);
        unsafe {
            if let Ok(h) = CreateFileW(
                windows::core::PCWSTR(wname.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                let _ = CloseHandle(h);
            }
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn ipc_loop(
    lifecycle: LifecycleHandle,
    stop_flag: Arc<AtomicBool>,
    notify_activity: impl Fn(),
) {
    let wname = to_wide(IPC_PIPE_NAME);

    let pipe_handle = unsafe {
        CreateNamedPipeW(
            windows::core::PCWSTR(wname.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            4,
            4096,
            4096,
            0,
            None,
        )
    };

    if pipe_handle == INVALID_HANDLE_VALUE {
        log_warn!(
            "Failed to create IPC named pipe '{}' (Win32={})",
            IPC_PIPE_NAME,
            last_win32_error_code()
        );
        return;
    }

    log_info!("IPC server listening on {}", IPC_PIPE_NAME);

    // Wrap once in File; we call DisconnectNamedPipe between clients.
    // Note: keep handle alive until loop ends.
    while !stop_flag.load(Ordering::Acquire) {
        let connected = match unsafe { ConnectNamedPipe(pipe_handle, None) } {
            Ok(()) => true,
            Err(_) => last_win32_error_code() == 535, // ERROR_PIPE_CONNECTED
        };

        if stop_flag.load(Ordering::Acquire) {
            unsafe {
                let _ = DisconnectNamedPipe(pipe_handle);
            }
            break;
        }

        if connected {
            handle_ipc_client(pipe_handle, &lifecycle);
            unsafe {
                let _ = FlushFileBuffers(pipe_handle);
                let _ = DisconnectNamedPipe(pipe_handle);
            }
            if !stop_flag.load(Ordering::Acquire) {
                notify_activity();
            }
        }
    }

    unsafe {
        let _ = CloseHandle(pipe_handle);
    }
}

fn handle_ipc_client(pipe_handle: HANDLE, lifecycle: &LifecycleHandle) {
    // Borrow handle without taking ownership so File::drop doesn't close our server pipe!
    let mut file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(pipe_handle.0 as *mut _) });
    let mut reader = BufReader::new(&mut *file);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }

    let req: IpcRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let resp = IpcResponse {
                ok: false,
                message: format!("Invalid IPC JSON: {e}"),
                snapshot: None,
            };
            let _ = write_json_line(&mut *file, &resp);
            return;
        }
    };

    let cmd = req.cmd.trim().to_ascii_lowercase();
    let resp = match cmd.as_str() {
        "toggle" => {
            lifecycle.toggle();
            IpcResponse {
                ok: true,
                message: "Toggled dictation".to_string(),
                snapshot: lifecycle.snapshot().map(Into::into),
            }
        }
        "start" => {
            lifecycle.start();
            IpcResponse {
                ok: true,
                message: "Started dictation".to_string(),
                snapshot: lifecycle.snapshot().map(Into::into),
            }
        }
        "stop" => {
            lifecycle.stop();
            IpcResponse {
                ok: true,
                message: "Stopped dictation".to_string(),
                snapshot: lifecycle.snapshot().map(Into::into),
            }
        }
        "unload" => {
            lifecycle.unload();
            IpcResponse {
                ok: true,
                message: "Unloaded model from RAM".to_string(),
                snapshot: lifecycle.snapshot().map(Into::into),
            }
        }
        "reload" => {
            lifecycle.reload_config();
            IpcResponse {
                ok: true,
                message: "Reloaded configuration".to_string(),
                snapshot: lifecycle.snapshot().map(Into::into),
            }
        }
        "status" => match lifecycle.snapshot() {
            Some(snap) => IpcResponse {
                ok: true,
                message: "ok".to_string(),
                snapshot: Some(snap.into()),
            },
            None => IpcResponse {
                ok: false,
                message: "Coordinator unresponsive".to_string(),
                snapshot: None,
            },
        },
        "quit" | "exit" => {
            lifecycle.mailbox().push(UiNotification::QuitDaemon);
            IpcResponse {
                ok: true,
                message: "Daemon exiting".to_string(),
                snapshot: None,
            }
        }
        other => IpcResponse {
            ok: false,
            message: format!("Unknown command '{other}'"),
            snapshot: None,
        },
    };

    let _ = write_json_line(&mut *file, &resp);
}

fn write_json_line<W: Write>(w: &mut W, resp: &IpcResponse) -> std::io::Result<()> {
    let s = serde_json::to_string(resp)?;
    w.write_all(s.as_bytes())?;
    w.write_all(b"\n")?;
    w.flush()
}

pub fn send_ipc_request(cmd: &str) -> Result<IpcResponse, String> {
    let wname = to_wide(IPC_PIPE_NAME);
    let handle = unsafe {
        CreateFileW(
            windows::core::PCWSTR(wname.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|_| "KerkenezSpeech daemon is not running.".to_string())?;

    if handle == INVALID_HANDLE_VALUE {
        return Err("KerkenezSpeech daemon is not running.".to_string());
    }

    let mut file = unsafe { File::from_raw_handle(handle.0 as *mut _) };
    let req = IpcRequest {
        cmd: cmd.to_string(),
    };
    let req_json = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    file.write_all(req_json.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.flush())
        .map_err(|e| format!("Failed writing to daemon IPC pipe: {e}"))?;

    let mut reader = BufReader::new(file);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("Failed reading daemon IPC response: {e}"))?;

    serde_json::from_str::<IpcResponse>(line.trim())
        .map_err(|e| format!("Malformed IPC response: {e}"))
}
