#![allow(non_snake_case)]

use std::ffi::{CStr, CString, c_char, c_float, c_int, c_void};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::core::PCSTR;

use crate::config::{self, TransducerFiles};
use crate::win_util::{exe_dir, to_wide};

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxFeatureConfig {
    pub sample_rate: c_int,
    pub feature_dim: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineTransducerModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub joiner: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineParaformerModelConfig {
    pub encoder: *const c_char,
    pub decoder: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineZipformer2CtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineNemoCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineToneCtcModelConfig {
    pub model: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineModelConfig {
    pub transducer: SherpaOnnxOnlineTransducerModelConfig,
    pub paraformer: SherpaOnnxOnlineParaformerModelConfig,
    pub zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig,
    pub tokens: *const c_char,
    pub num_threads: c_int,
    pub provider: *const c_char,
    pub debug: c_int,
    pub model_type: *const c_char,
    pub modeling_unit: *const c_char,
    pub bpe_vocab: *const c_char,
    pub tokens_buf: *const c_char,
    pub tokens_buf_size: c_int,
    pub nemo_ctc: SherpaOnnxOnlineNemoCtcModelConfig,
    pub tone_ctc: SherpaOnnxOnlineToneCtcModelConfig,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineCtcFstDecoderConfig {
    pub graph: *const c_char,
    pub max_active: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxHomophoneReplacerConfig {
    pub dict_dir: *const c_char,
    pub lexicon: *const c_char,
    pub rule_fsts: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SherpaOnnxOnlineRecognizerConfig {
    pub feat_config: SherpaOnnxFeatureConfig,
    pub model_config: SherpaOnnxOnlineModelConfig,
    pub decoding_method: *const c_char,
    pub max_active_paths: c_int,
    pub enable_endpoint: c_int,
    pub rule1_min_trailing_silence: c_float,
    pub rule2_min_trailing_silence: c_float,
    pub rule3_min_utterance_length: c_float,
    pub hotwords_file: *const c_char,
    pub hotwords_score: c_float,
    pub ctc_fst_decoder_config: SherpaOnnxOnlineCtcFstDecoderConfig,
    pub rule_fsts: *const c_char,
    pub rule_fars: *const c_char,
    pub blank_penalty: c_float,
    pub hotwords_buf: *const c_char,
    pub hotwords_buf_size: c_int,
    pub hr: SherpaOnnxHomophoneReplacerConfig,
}

#[repr(C)]
pub struct SherpaOnnxOnlineRecognizerResult {
    pub text: *const c_char,
    pub tokens: *const c_char,
    pub tokens_arr: *const *const c_char,
    pub timestamps: *const c_float,
    pub count: c_int,
}

pub type OpaqueRecognizer = c_void;
pub type OpaqueStream = c_void;

type FnCreateRecognizer =
    unsafe extern "C" fn(*const SherpaOnnxOnlineRecognizerConfig) -> *mut OpaqueRecognizer;
type FnDestroyRecognizer = unsafe extern "C" fn(*mut OpaqueRecognizer);
type FnCreateStream = unsafe extern "C" fn(*mut OpaqueRecognizer) -> *mut OpaqueStream;
type FnDestroyStream = unsafe extern "C" fn(*mut OpaqueStream);
type FnAcceptWaveform = unsafe extern "C" fn(*mut OpaqueStream, c_int, *const c_float, c_int);
type FnInputFinished = unsafe extern "C" fn(*mut OpaqueStream);
type FnIsReady = unsafe extern "C" fn(*mut OpaqueRecognizer, *mut OpaqueStream) -> c_int;
type FnDecodeStream = unsafe extern "C" fn(*mut OpaqueRecognizer, *mut OpaqueStream);
type FnGetResult = unsafe extern "C" fn(
    *mut OpaqueRecognizer,
    *mut OpaqueStream,
) -> *const SherpaOnnxOnlineRecognizerResult;
type FnDestroyResult = unsafe extern "C" fn(*const SherpaOnnxOnlineRecognizerResult);
type FnResetStream = unsafe extern "C" fn(*mut OpaqueRecognizer, *mut OpaqueStream);
type FnIsEndpoint = unsafe extern "C" fn(*mut OpaqueRecognizer, *mut OpaqueStream) -> c_int;
type FnHasOption = unsafe extern "C" fn(*mut OpaqueStream, *const c_char) -> c_int;
type FnSetOption = unsafe extern "C" fn(*mut OpaqueStream, *const c_char, *const c_char);

pub struct SherpaLibrary {
    module: HMODULE,
    ort_module: Option<HMODULE>,
    create_recognizer: FnCreateRecognizer,
    destroy_recognizer: FnDestroyRecognizer,
    create_stream: FnCreateStream,
    destroy_stream: FnDestroyStream,
    accept_waveform: FnAcceptWaveform,
    input_finished: FnInputFinished,
    is_ready: FnIsReady,
    decode_stream: FnDecodeStream,
    get_result: FnGetResult,
    destroy_result: FnDestroyResult,
    reset_stream: FnResetStream,
    is_endpoint: FnIsEndpoint,
    has_option: FnHasOption,
    set_option: FnSetOption,
}

unsafe impl Send for SherpaLibrary {}
unsafe impl Sync for SherpaLibrary {}

impl Drop for SherpaLibrary {
    fn drop(&mut self) {
        if !self.module.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.module);
            }
        }
        if let Some(ort) = self.ort_module
            && !ort.is_invalid()
        {
            unsafe {
                let _ = FreeLibrary(ort);
            }
        }
    }
}

pub fn find_sherpa_dll_candidates() -> Vec<PathBuf> {
    let mut cands = Vec::new();
    let dir = exe_dir();
    cands.push(dir.join("sherpa-onnx-c-api.dll"));
    cands.push(dir.join("publish").join("sherpa-onnx-c-api.dll"));
    if let Ok(cwd) = std::env::current_dir() {
        cands.push(cwd.join("sherpa-onnx-c-api.dll"));
        cands.push(cwd.join("publish").join("sherpa-onnx-c-api.dll"));
    }
    cands.push(config::default_install_dir().join("sherpa-onnx-c-api.dll"));
    cands
}

unsafe fn load_sym<T>(module: HMODULE, name: &CStr) -> Result<T, String> {
    let proc = unsafe { GetProcAddress(module, PCSTR(name.as_ptr() as *const u8)) };
    match proc {
        Some(f) => Ok(unsafe { std::mem::transmute_copy(&f) }),
        None => Err(format!(
            "Missing symbol '{}' in sherpa-onnx-c-api.dll",
            name.to_string_lossy()
        )),
    }
}

impl SherpaLibrary {
    pub fn load() -> Result<Self, String> {
        let candidates = find_sherpa_dll_candidates();
        let dll_path = candidates
            .iter()
            .find(|p| p.is_file())
            .cloned()
            .ok_or_else(|| {
                let searched: Vec<String> = candidates
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                format!(
                    "sherpa-onnx-c-api.dll not found. Searched: {}",
                    searched.join(", ")
                )
            })?;

        Self::load_from_path(&dll_path)
    }

    pub fn load_from_path(dll_path: &Path) -> Result<Self, String> {
        let abs_path = if dll_path.is_absolute() {
            dll_path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|d| d.join(dll_path))
                .unwrap_or_else(|_| dll_path.to_path_buf())
        };

        // Pre-load sibling onnxruntime.dll (ORT 1.27+) so sherpa-onnx-c-api.dll
        // never binds to C:\Windows\System32\onnxruntime.dll (ORT 1.17.x on Win11).
        let ort_module = if let Some(ort_path) = abs_path
            .parent()
            .map(|p| p.join("onnxruntime.dll"))
            .filter(|p| p.is_file())
        {
            let wort = to_wide(&ort_path.to_string_lossy());
            let ort = unsafe {
                LoadLibraryExW(
                    windows::core::PCWSTR(wort.as_ptr()),
                    None,
                    LOAD_WITH_ALTERED_SEARCH_PATH,
                )
            }
            .map_err(|e| format!("Failed to load '{}': {e}", ort_path.display()))?;
            Some(ort)
        } else {
            None
        };

        let wpath = to_wide(&abs_path.to_string_lossy());
        let module = match unsafe {
            LoadLibraryExW(
                windows::core::PCWSTR(wpath.as_ptr()),
                None,
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        } {
            Ok(m) => m,
            Err(e) => {
                if let Some(ort) = ort_module
                    && !ort.is_invalid()
                {
                    unsafe {
                        let _ = FreeLibrary(ort);
                    }
                }
                return Err(format!(
                    "Failed to load '{}' (ensure onnxruntime.dll is beside it): {e}",
                    abs_path.display()
                ));
            }
        };

        let resolved = unsafe {
            (|| -> Result<Self, String> {
                Ok(Self {
                    module,
                    ort_module,
                    create_recognizer: load_sym(module, c"SherpaOnnxCreateOnlineRecognizer")?,
                    destroy_recognizer: load_sym(module, c"SherpaOnnxDestroyOnlineRecognizer")?,
                    create_stream: load_sym(module, c"SherpaOnnxCreateOnlineStream")?,
                    destroy_stream: load_sym(module, c"SherpaOnnxDestroyOnlineStream")?,
                    accept_waveform: load_sym(module, c"SherpaOnnxOnlineStreamAcceptWaveform")?,
                    input_finished: load_sym(module, c"SherpaOnnxOnlineStreamInputFinished")?,
                    is_ready: load_sym(module, c"SherpaOnnxIsOnlineStreamReady")?,
                    decode_stream: load_sym(module, c"SherpaOnnxDecodeOnlineStream")?,
                    get_result: load_sym(module, c"SherpaOnnxGetOnlineStreamResult")?,
                    destroy_result: load_sym(module, c"SherpaOnnxDestroyOnlineRecognizerResult")?,
                    reset_stream: load_sym(module, c"SherpaOnnxOnlineStreamReset")?,
                    is_endpoint: load_sym(module, c"SherpaOnnxOnlineStreamIsEndpoint")?,
                    has_option: load_sym(module, c"SherpaOnnxOnlineStreamHasOption")?,
                    set_option: load_sym(module, c"SherpaOnnxOnlineStreamSetOption")?,
                })
            })()
        };

        if resolved.is_err() {
            unsafe {
                if !module.is_invalid() {
                    let _ = FreeLibrary(module);
                }
                if let Some(ort) = ort_module
                    && !ort.is_invalid()
                {
                    let _ = FreeLibrary(ort);
                }
            }
        }

        resolved
    }
}

pub struct OnlineRecognizer<'lib> {
    lib: &'lib SherpaLibrary,
    handle: *mut OpaqueRecognizer,
}

impl<'lib> OnlineRecognizer<'lib> {
    pub fn new(
        lib: &'lib SherpaLibrary,
        files: &TransducerFiles,
        model_type: &str,
        num_threads: i32,
        provider: &str,
    ) -> Result<Self, String> {
        let c_enc = CString::new(files.encoder.as_str()).map_err(|e| e.to_string())?;
        let c_dec = CString::new(files.decoder.as_str()).map_err(|e| e.to_string())?;
        let c_join = CString::new(files.joiner.as_str()).map_err(|e| e.to_string())?;
        let c_tok = CString::new(files.tokens.as_str()).map_err(|e| e.to_string())?;
        let c_provider = CString::new(if provider.trim().is_empty() {
            "cpu"
        } else {
            provider
        })
        .map_err(|e| e.to_string())?;
        let c_model_type = CString::new(model_type).map_err(|e| e.to_string())?;
        let c_decoding = CString::new("greedy_search").unwrap();
        let c_empty = CString::new("").unwrap();

        let cfg = SherpaOnnxOnlineRecognizerConfig {
            feat_config: SherpaOnnxFeatureConfig {
                sample_rate: 16000,
                feature_dim: 80,
            },
            model_config: SherpaOnnxOnlineModelConfig {
                transducer: SherpaOnnxOnlineTransducerModelConfig {
                    encoder: c_enc.as_ptr(),
                    decoder: c_dec.as_ptr(),
                    joiner: c_join.as_ptr(),
                },
                paraformer: SherpaOnnxOnlineParaformerModelConfig {
                    encoder: c_empty.as_ptr(),
                    decoder: c_empty.as_ptr(),
                },
                zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig {
                    model: c_empty.as_ptr(),
                },
                tokens: c_tok.as_ptr(),
                num_threads: num_threads.max(1),
                provider: c_provider.as_ptr(),
                debug: 0,
                model_type: c_model_type.as_ptr(),
                modeling_unit: c_empty.as_ptr(),
                bpe_vocab: c_empty.as_ptr(),
                tokens_buf: c_empty.as_ptr(),
                tokens_buf_size: 0,
                nemo_ctc: SherpaOnnxOnlineNemoCtcModelConfig {
                    model: c_empty.as_ptr(),
                },
                tone_ctc: SherpaOnnxOnlineToneCtcModelConfig {
                    model: c_empty.as_ptr(),
                },
            },
            decoding_method: c_decoding.as_ptr(),
            max_active_paths: 4,
            enable_endpoint: 1,
            rule1_min_trailing_silence: 2.4,
            rule2_min_trailing_silence: 1.0,
            rule3_min_utterance_length: 30.0,
            hotwords_file: c_empty.as_ptr(),
            hotwords_score: 1.5,
            ctc_fst_decoder_config: SherpaOnnxOnlineCtcFstDecoderConfig {
                graph: c_empty.as_ptr(),
                max_active: 3000,
            },
            rule_fsts: c_empty.as_ptr(),
            rule_fars: c_empty.as_ptr(),
            blank_penalty: 0.0,
            hotwords_buf: c_empty.as_ptr(),
            hotwords_buf_size: 0,
            hr: SherpaOnnxHomophoneReplacerConfig {
                dict_dir: c_empty.as_ptr(),
                lexicon: c_empty.as_ptr(),
                rule_fsts: c_empty.as_ptr(),
            },
        };

        let handle = unsafe { (lib.create_recognizer)(&cfg) };
        if handle.is_null() {
            return Err("SherpaOnnxCreateOnlineRecognizer returned null".to_string());
        }

        Ok(Self { lib, handle })
    }

    pub fn create_stream(&self) -> Result<OnlineStream<'lib>, String> {
        let stream = unsafe { (self.lib.create_stream)(self.handle) };
        if stream.is_null() {
            return Err("SherpaOnnxCreateOnlineStream returned null".to_string());
        }
        Ok(OnlineStream {
            lib: self.lib,
            recognizer: self.handle,
            stream,
        })
    }
}

impl Drop for OnlineRecognizer<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.lib.destroy_recognizer)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

pub struct OnlineStream<'lib> {
    lib: &'lib SherpaLibrary,
    recognizer: *mut OpaqueRecognizer,
    stream: *mut OpaqueStream,
}

impl OnlineStream<'_> {
    pub fn set_language_if_supported(&self, language: &str) {
        let key = c"language";
        let has = unsafe { (self.lib.has_option)(self.stream, key.as_ptr()) };
        if has != 0 {
            let lang = if language.trim().is_empty() {
                "auto"
            } else {
                language.trim()
            };
            if let Ok(c_lang) = CString::new(lang) {
                unsafe { (self.lib.set_option)(self.stream, key.as_ptr(), c_lang.as_ptr()) };
            }
        }
    }

    pub fn accept_waveform(&self, sample_rate: i32, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        unsafe {
            (self.lib.accept_waveform)(
                self.stream,
                sample_rate,
                samples.as_ptr(),
                samples.len() as c_int,
            );
        }
    }

    pub fn input_finished(&self) {
        unsafe { (self.lib.input_finished)(self.stream) };
    }

    pub fn decode_available(&self) {
        unsafe {
            while (self.lib.is_ready)(self.recognizer, self.stream) != 0 {
                (self.lib.decode_stream)(self.recognizer, self.stream);
            }
        }
    }

    pub fn is_endpoint(&self) -> bool {
        unsafe { (self.lib.is_endpoint)(self.recognizer, self.stream) != 0 }
    }

    pub fn reset(&self) {
        unsafe { (self.lib.reset_stream)(self.recognizer, self.stream) };
    }

    pub fn get_text(&self) -> String {
        unsafe {
            let res_ptr = (self.lib.get_result)(self.recognizer, self.stream);
            if res_ptr.is_null() {
                return String::new();
            }
            let text = if (*res_ptr).text.is_null() {
                String::new()
            } else {
                CStr::from_ptr((*res_ptr).text)
                    .to_string_lossy()
                    .trim()
                    .to_string()
            };
            (self.lib.destroy_result)(res_ptr);
            text
        }
    }
}

impl Drop for OnlineStream<'_> {
    fn drop(&mut self) {
        if !self.stream.is_null() {
            unsafe { (self.lib.destroy_stream)(self.stream) };
            self.stream = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_sherpa_onnx_c_api_and_resolves_all_symbols() {
        let candidates = find_sherpa_dll_candidates();
        let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
            panic!("sherpa-onnx-c-api.dll not found in publish/ for FFI verification");
        };
        let lib = SherpaLibrary::load_from_path(&path)
            .expect("SherpaLibrary::load_from_path should resolve all 14 symbols");
        drop(lib);
    }

    #[test]
    fn initializes_installed_local_model_with_auto_model_type_if_present() {
        let candidates = find_sherpa_dll_candidates();
        let Some(dll_path) = candidates.into_iter().find(|p| p.is_file()) else {
            return;
        };

        let found = config::find_local_model_by_id("zipformer-en")
            .map(|p| (p, "zipformer-en".to_string()))
            .or_else(|| config::find_best_local_model().map(|(p, id, _)| (p, id)));
        let Some((model_dir, model_id)) = found else {
            return;
        };

        let Some(files) = config::resolve_transducer_files(Path::new(&model_dir)) else {
            panic!("resolved local model '{model_dir}' missing transducer files");
        };

        let lib = SherpaLibrary::load_from_path(&dll_path).expect("load sherpa-onnx-c-api.dll");
        let rec = OnlineRecognizer::new(
            &lib,
            &files,
            config::get_model_type(&model_id),
            2,
            "cpu",
        )
        .expect("OnlineRecognizer::new should succeed with auto-detected model_type");
        let stream = rec.create_stream().expect("create_stream should succeed");
        drop(stream);
        drop(rec);
    }
}
