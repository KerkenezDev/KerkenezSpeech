use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Sender, bounded};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, INVALID_HANDLE_VALUE,
    SetHandleInformation,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, CreatePipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};

use crate::win_util::to_wide;
use crate::worker::{ParentToWorker, WorkerInitConfig, WorkerToParent};
use crate::{log_error, log_info, log_warn};

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    SessionStarted,
    Interim(String),
    Final(String),
    SessionEnded,
    Error(String),
    Exited(Option<String>),
}

struct HandleWrapper(HANDLE);
unsafe impl Send for HandleWrapper {}
unsafe impl Sync for HandleWrapper {}
impl Drop for HandleWrapper {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct WorkerClient {
    pid: u32,
    tx: Arc<Mutex<Option<File>>>,
    process_handle: HandleWrapper,
    _job_handle: HandleWrapper,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl WorkerClient {
    pub fn spawn_and_init(
        init_cfg: WorkerInitConfig,
        event_tx: Sender<WorkerEvent>,
    ) -> Result<Self, String> {
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_base = format!(r"\\.\pipe\KerkenezSpeech_W_{}_{}", std::process::id(), seq);
        let c2w_name = format!("{pipe_base}_c2w");
        let w2c_name = format!("{pipe_base}_w2c");

        let c2w_handle = create_pipe_server(&c2w_name, true)?;
        let w2c_handle = create_pipe_server(&w2c_name, false)?;

        let job = unsafe { CreateJobObjectW(None, None) }
            .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
        let job_wrap = HandleWrapper(job);

        let mut limit_info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limit_info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job_wrap.0,
                JobObjectExtendedLimitInformation,
                &limit_info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|e| format!("SetInformationJobObject failed: {e}"))?;
        }

        let current_exe = std::env::current_exe()
            .map_err(|e| format!("Cannot resolve current_exe: {e}"))?;
        let cmd_line = format!(
            "\"{}\" --worker --pipe \"{}\"",
            current_exe.display(),
            pipe_base
        );
        let mut wcmd = to_wide(&cmd_line);

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        let mut stderr_read = HANDLE::default();
        let mut stderr_write = HANDLE::default();
        unsafe {
            CreatePipe(&mut stderr_read, &mut stderr_write, Some(&sa), 0)
                .map_err(|e| format!("CreatePipe for worker stderr failed: {e}"))?;
            if let Err(e) = SetHandleInformation(stderr_read, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            {
                let _ = CloseHandle(stderr_read);
                let _ = CloseHandle(stderr_write);
                return Err(format!("SetHandleInformation failed: {e}"));
            }
        }

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: INVALID_HANDLE_VALUE,
            hStdOutput: stderr_write,
            hStdError: stderr_write,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();

        let spawn_res = unsafe {
            CreateProcessW(
                None,
                windows::core::PWSTR(wcmd.as_mut_ptr()),
                None,
                None,
                true,
                CREATE_NO_WINDOW,
                None,
                None,
                &si,
                &mut pi,
            )
        };
        unsafe {
            let _ = CloseHandle(stderr_write);
        }
        if let Err(e) = spawn_res {
            unsafe {
                let _ = CloseHandle(stderr_read);
            }
            return Err(format!("Failed to spawn ASR worker process: {e}"));
        }
        unsafe {
            let _ = CloseHandle(pi.hThread);
        }

        let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_lines_ref = Arc::clone(&stderr_lines);
        let stderr_file = unsafe { File::from_raw_handle(stderr_read.0 as *mut _) };
        let stderr_thread = thread::Builder::new()
            .name("worker-stderr-reader".to_string())
            .spawn(move || {
                let reader = BufReader::new(stderr_file);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    log_warn!("ASR worker stderr: {trimmed}");
                    if let Ok(mut guard) = stderr_lines_ref.lock() {
                        if guard.len() >= 8 {
                            guard.remove(0);
                        }
                        guard.push(trimmed.to_string());
                    }
                }
            })
            .ok();

        let proc_wrap = HandleWrapper(pi.hProcess);
        let worker_pid = pi.dwProcessId;
        unsafe {
            if let Err(e) = AssignProcessToJobObject(job_wrap.0, proc_wrap.0) {
                log_warn!("AssignProcessToJobObject warning: {e}");
            }
        }

        // Wait for worker to connect to both unidirectional pipes
        connect_client_pipe(c2w_handle)?;
        connect_client_pipe(w2c_handle)?;

        let mut tx_file = unsafe { File::from_raw_handle(c2w_handle.0 as *mut _) };
        let mut rx_file = unsafe { File::from_raw_handle(w2c_handle.0 as *mut _) };

        ParentToWorker::Init(init_cfg)
            .write_to(&mut tx_file)
            .map_err(|e| format!("Failed sending Init to worker: {e}"))?;

        let (ready_tx, ready_rx) = bounded::<Result<(), String>>(1);

        let reader_thread = thread::Builder::new()
            .name("worker-pipe-reader".to_string())
            .spawn(move || {
                let mut signaled_ready = false;
                loop {
                    match WorkerToParent::read_from(&mut rx_file) {
                        Ok(msg) => match msg {
                            WorkerToParent::Ready => {
                                signaled_ready = true;
                                let _ = ready_tx.send(Ok(()));
                            }
                            WorkerToParent::SessionStarted => {
                                let _ = event_tx.send(WorkerEvent::SessionStarted);
                            }
                            WorkerToParent::Interim(t) => {
                                let _ = event_tx.send(WorkerEvent::Interim(t));
                            }
                            WorkerToParent::Final(t) => {
                                let _ = event_tx.send(WorkerEvent::Final(t));
                            }
                            WorkerToParent::SessionEnded => {
                                let _ = event_tx.send(WorkerEvent::SessionEnded);
                            }
                            WorkerToParent::Error(e) => {
                                if !signaled_ready {
                                    signaled_ready = true;
                                    let _ = ready_tx.send(Err(e.clone()));
                                }
                                let _ = event_tx.send(WorkerEvent::Error(e));
                            }
                        },
                        Err(e) => {
                            if !signaled_ready {
                                let _ = ready_tx.send(Err(format!(
                                    "ASR worker exited during startup ({e})"
                                )));
                            } else {
                                let _ = event_tx.send(WorkerEvent::Exited(Some(e.to_string())));
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn worker reader thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                log_info!("ASR worker ready (pid={worker_pid})");
                Ok(Self {
                    pid: worker_pid,
                    tx: Arc::new(Mutex::new(Some(tx_file))),
                    process_handle: proc_wrap,
                    _job_handle: job_wrap,
                    reader_thread: Some(reader_thread),
                    stderr_thread,
                })
            }
            Ok(Err(e)) => {
                unsafe {
                    let _ = TerminateProcess(proc_wrap.0, 1);
                    let _ = WaitForSingleObject(proc_wrap.0, 1000);
                }
                let _ = reader_thread.join();
                if let Some(st) = stderr_thread {
                    let _ = st.join();
                }
                Err(format_startup_error(e, &stderr_lines))
            }
            Err(_) => {
                unsafe {
                    let _ = TerminateProcess(proc_wrap.0, 1);
                    let _ = WaitForSingleObject(proc_wrap.0, 1000);
                }
                let _ = reader_thread.join();
                if let Some(st) = stderr_thread {
                    let _ = st.join();
                }
                Err(format_startup_error(
                    "ASR worker startup channel closed unexpectedly".to_string(),
                    &stderr_lines,
                ))
            }
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn send(&self, msg: &ParentToWorker) -> Result<(), String> {
        let mut guard = self
            .tx
            .lock()
            .map_err(|_| "Worker TX mutex poisoned".to_string())?;
        let Some(file) = guard.as_mut() else {
            return Err("Worker pipe already closed".to_string());
        };
        msg.write_to(file)
            .map_err(|e| format!("Failed writing to worker pipe: {e}"))
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Ok(mut guard) = self.tx.lock() {
            if let Some(mut file) = guard.take() {
                let _ = ParentToWorker::Shutdown.write_to(&mut file);
                drop(file);
            }
        }

        let wait = unsafe { WaitForSingleObject(self.process_handle.0, 1500) };
        if wait != windows::Win32::Foundation::WAIT_OBJECT_0 {
            log_warn!("ASR worker pid={} did not exit cleanly within 1.5s; terminating", self.pid);
            unsafe {
                let _ = TerminateProcess(self.process_handle.0, 0);
                let _ = WaitForSingleObject(self.process_handle.0, 500);
            }
        }

        if let Some(jh) = self.reader_thread.take() {
            let _ = jh.join();
        }
        if let Some(st) = self.stderr_thread.take() {
            let _ = st.join();
        }
        log_info!("ASR worker pid={} shut down (100% RAM reclaimed by OS)", self.pid);
    }
}

impl Drop for WorkerClient {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn create_pipe_server(name: &str, outbound: bool) -> Result<HANDLE, String> {
    let wname = to_wide(name);
    let open_mode = if outbound {
        PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
    };

    let handle = unsafe {
        CreateNamedPipeW(
            windows::core::PCWSTR(wname.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            65536,
            65536,
            0,
            None,
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = crate::win_util::last_win32_error_code();
        log_error!("CreateNamedPipeW('{name}') failed: Win32={err}");
        return Err(format!("CreateNamedPipeW('{name}') failed: Win32={err}"));
    }

    Ok(handle)
}

fn connect_client_pipe(handle: HANDLE) -> Result<(), String> {
    let res = unsafe { ConnectNamedPipe(handle, None) };
    if let Err(e) = res {
        let code = crate::win_util::last_win32_error_code();
        // ERROR_PIPE_CONNECTED (535) means the client connected before ConnectNamedPipe ran
        if code != 535 {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(format!("ConnectNamedPipe failed (Win32={code}): {e}"));
        }
    }
    Ok(())
}

fn format_startup_error(base_err: String, stderr_lines: &Mutex<Vec<String>>) -> String {
    let last_stderr = stderr_lines.lock().ok().and_then(|g| g.last().cloned());
    match last_stderr {
        Some(line) if base_err.starts_with("ASR worker exited during startup") => {
            format!("ASR worker failed during startup: {line}")
        }
        Some(line) => format!("{base_err} ({line})"),
        None => base_err,
    }
}
