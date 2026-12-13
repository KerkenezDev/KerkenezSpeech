use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::path::Path;

use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    OPEN_EXISTING,
};

use crate::config;
use crate::win_util::to_wide;
use crate::worker::sherpa_ffi::{OnlineRecognizer, OnlineStream, SherpaLibrary};
use crate::worker::{ParentToWorker, WorkerToParent};
use crate::{log_error, log_info};

fn connect_pipe(pipe_path: &str, write: bool) -> Result<File, String> {
    let wpath = to_wide(pipe_path);
    let access = if write {
        FILE_GENERIC_WRITE.0
    } else {
        FILE_GENERIC_READ.0
    };

    let handle = unsafe {
        CreateFileW(
            windows::core::PCWSTR(wpath.as_ptr()),
            access,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| format!("Worker failed to open pipe '{pipe_path}': {e}"))?;

    if handle == INVALID_HANDLE_VALUE {
        return Err(format!("Invalid pipe handle for '{pipe_path}'"));
    }

    Ok(unsafe { File::from_raw_handle(handle.0 as *mut _) })
}

pub fn run_worker(pipe_base: &str) -> i32 {
    crate::logging::init("worker");

    let c2w_name = format!("{pipe_base}_c2w");
    let w2c_name = format!("{pipe_base}_w2c");

    let mut rx = match connect_pipe(&c2w_name, false) {
        Ok(f) => f,
        Err(e) => {
            log_error!("{e}");
            return 1;
        }
    };

    let mut tx = match connect_pipe(&w2c_name, true) {
        Ok(f) => f,
        Err(e) => {
            log_error!("{e}");
            return 1;
        }
    };

    let lib = match SherpaLibrary::load() {
        Ok(l) => l,
        Err(e) => {
            log_error!("Worker failed to load sherpa-onnx: {e}");
            let _ = WorkerToParent::Error(e).write_to(&mut tx);
            return 2;
        }
    };

    let mut recognizer: Option<OnlineRecognizer<'_>> = None;
    let mut active_stream: Option<OnlineStream<'_>> = None;
    let mut last_reported = String::new();

    loop {
        let cmd = match ParentToWorker::read_from(&mut rx) {
            Ok(c) => c,
            Err(e) => {
                log_info!("Worker pipe closed ({e}); exiting cleanly");
                break;
            }
        };

        match cmd {
            ParentToWorker::Init(cfg) => {
                let model_dir = Path::new(&cfg.model_dir);
                let Some(files) = config::resolve_transducer_files(model_dir) else {
                    let msg = format!(
                        "Model files (.onnx / tokens.txt) not found in '{}'",
                        cfg.model_dir
                    );
                    log_error!("{msg}");
                    let _ = WorkerToParent::Error(msg).write_to(&mut tx);
                    break;
                };

                match OnlineRecognizer::new(
                    &lib,
                    &files,
                    &cfg.model_type,
                    cfg.num_threads,
                    &cfg.provider,
                ) {
                    Ok(rec) => {
                        recognizer = Some(rec);
                        log_info!(
                            "ASR recognizer initialized (model_type={}, threads={})",
                            if cfg.model_type.is_empty() {
                                "auto"
                            } else {
                                &cfg.model_type
                            },
                            cfg.num_threads
                        );
                        if WorkerToParent::Ready.write_to(&mut tx).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        log_error!("Failed to initialize OnlineRecognizer: {e}");
                        let _ = WorkerToParent::Error(e).write_to(&mut tx);
                        break;
                    }
                }
            }
            ParentToWorker::StartSession { language } => {
                let Some(rec) = recognizer.as_ref() else {
                    let _ = WorkerToParent::Error("Recognizer not initialized".to_string())
                        .write_to(&mut tx);
                    continue;
                };

                active_stream = None;
                last_reported.clear();

                match rec.create_stream() {
                    Ok(stream) => {
                        stream.set_language_if_supported(&language);
                        active_stream = Some(stream);
                        if WorkerToParent::SessionStarted.write_to(&mut tx).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = WorkerToParent::Error(e).write_to(&mut tx);
                    }
                }
            }
            ParentToWorker::Audio {
                sample_rate,
                samples,
            } => {
                let Some(stream) = active_stream.as_ref() else {
                    continue;
                };
                if samples.is_empty() {
                    continue;
                }

                stream.accept_waveform(sample_rate, &samples);
                stream.decode_available();

                let is_ep = stream.is_endpoint();
                let text = stream.get_text();

                if is_ep {
                    if !text.is_empty() {
                        if WorkerToParent::Final(text).write_to(&mut tx).is_err() {
                            break;
                        }
                    }
                    stream.reset();
                    last_reported.clear();
                } else if !text.is_empty() && text != last_reported {
                    last_reported = text.clone();
                    if WorkerToParent::Interim(text).write_to(&mut tx).is_err() {
                        break;
                    }
                }
            }
            ParentToWorker::EndSession => {
                if let Some(stream) = active_stream.take() {
                    stream.input_finished();
                    stream.decode_available();
                    let text = stream.get_text();
                    if !text.is_empty() {
                        let _ = WorkerToParent::Final(text).write_to(&mut tx);
                    }
                    drop(stream);
                }
                last_reported.clear();
                if WorkerToParent::SessionEnded.write_to(&mut tx).is_err() {
                    break;
                }
            }
            ParentToWorker::Shutdown => {
                log_info!("Worker received Shutdown");
                break;
            }
        }
    }

    drop(active_stream);
    drop(recognizer);
    0
}
