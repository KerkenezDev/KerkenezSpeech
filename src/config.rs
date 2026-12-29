use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fs;
use std::path::{Path, PathBuf};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegSetValueExW,
};

use crate::languages;
use crate::win_util::{appdata_dir, exe_dir, local_appdata_dir, to_wide, userprofile_dir};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypingMode {
    #[default]
    RealtimeDelta = 0,
    SentenceBySentence = 1,
}

impl TypingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TypingMode::RealtimeDelta => "realtime",
            TypingMode::SentenceBySentence => "sentence",
        }
    }
}

impl Serialize for TypingMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Keep integer representation compatible with legacy config.json
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for TypingMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ModeVisitor;
        impl<'de> serde::de::Visitor<'de> for ModeVisitor {
            type Value = TypingMode;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("0, 1, 'RealtimeDelta', or 'SentenceBySentence'")
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                match v {
                    0 => Ok(TypingMode::RealtimeDelta),
                    1 => Ok(TypingMode::SentenceBySentence),
                    _ => Ok(TypingMode::RealtimeDelta),
                }
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                self.visit_u64(v.max(0) as u64)
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v.trim().to_ascii_lowercase().as_str() {
                    "sentencebysentence" | "sentence" | "1" => Ok(TypingMode::SentenceBySentence),
                    _ => Ok(TypingMode::RealtimeDelta),
                }
            }
        }
        deserializer.deserialize_any(ModeVisitor)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub version: String,
    pub model_id: String,
    pub model_path: String,
    pub model_name: String,
    pub language_code: String,
    pub input_device_index: i32,
    pub input_device_id: String,
    pub typing_mode: TypingMode,
    pub open_mic_mode: bool,
    pub global_hotkey: String,
    pub num_threads: i32,
    /// Duration in seconds to keep worker + model in RAM after stopping.
    /// 0 = Unload immediately; >0 = cache seconds; -1 = Infinite.
    pub ram_cache_seconds: i32,
    pub auto_start_on_boot: bool,
    pub add_trailing_space: bool,
    pub provider: String,
    pub use_clipboard_for_long_text: bool,
    pub clipboard_threshold_chars: usize,
    pub silence_gate_db: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self {
            version: CURRENT_VERSION.to_string(),
            model_id: "nemotron-int8".to_string(),
            model_path: String::new(),
            model_name: "Nemotron-3.5-ASR 0.6B Streaming INT8".to_string(),
            language_code: "auto".to_string(),
            input_device_index: -1,
            input_device_id: String::new(),
            typing_mode: TypingMode::RealtimeDelta,
            open_mic_mode: false,
            global_hotkey: "Ctrl+Alt+V".to_string(),
            num_threads: cores.min(4) as i32,
            ram_cache_seconds: 60,
            auto_start_on_boot: false,
            add_trailing_space: true,
            provider: "cpu".to_string(),
            use_clipboard_for_long_text: false,
            clipboard_threshold_chars: 80,
            silence_gate_db: -45.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransducerFiles {
    pub encoder: String,
    pub decoder: String,
    pub joiner: String,
    pub tokens: String,
}

pub struct ModelPreset {
    pub id: &'static str,
    pub short_name: &'static str,
    pub tag: &'static str,
    pub size_label: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub hf_base_url: &'static str,
    pub files: &'static [&'static str],
}

pub const AVAILABLE_MODELS: &[ModelPreset] = &[
    ModelPreset {
        id: "nemotron-int8",
        short_name: "Nemotron-3.5 INT8",
        tag: "Best · 40 Lang",
        size_label: "670 MB",
        name: "NVIDIA Nemotron-3.5-ASR 0.6B Streaming INT8 (Recommended)",
        description: "Ultra-accurate streaming transducer model supporting 40 languages (~670MB).",
        hf_base_url: "https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-560ms-int8-2026-06-11/resolve/main",
        files: &["encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"],
    },
    ModelPreset {
        id: "zipformer-en",
        short_name: "Zipformer English",
        tag: "Only English",
        size_label: "75 MB",
        name: "Sherpa-ONNX Zipformer English Streaming (~75MB Lightweight)",
        description: "Fast, ultra-lightweight English-only streaming transducer (~75MB INT8).",
        hf_base_url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26/resolve/main",
        files: &[
            "encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx",
            "decoder-epoch-99-avg-1-chunk-16-left-128.onnx",
            "joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx",
            "tokens.txt",
        ],
    },
    ModelPreset {
        id: "zipformer-bilingual",
        short_name: "Zipformer ZH/EN",
        tag: "ZH / EN",
        size_label: "195 MB",
        name: "Sherpa-ONNX Zipformer Bilingual (ZH / EN) Streaming (~195MB)",
        description: "Fast streaming transducer for English and Chinese (~195MB INT8).",
        hf_base_url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20/resolve/main",
        files: &[
            "encoder-epoch-99-avg-1.int8.onnx",
            "decoder-epoch-99-avg-1.onnx",
            "joiner-epoch-99-avg-1.int8.onnx",
            "tokens.txt",
        ],
    },
];

pub fn find_model_preset(model_id: &str) -> Option<&'static ModelPreset> {
    AVAILABLE_MODELS
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(model_id))
}

pub fn config_folder_path() -> PathBuf {
    appdata_dir().join("Kerkenez").join("speech")
}

pub fn config_file_path() -> PathBuf {
    config_folder_path().join("config.json")
}

pub fn default_install_dir() -> PathBuf {
    local_appdata_dir().join("Programs").join("Kerkenez").join("speech")
}

pub fn load_or_create() -> AppConfig {
    let folder = config_folder_path();
    let _ = fs::create_dir_all(&folder);
    let path = config_file_path();

    let existed = path.exists();
    let mut cfg = if existed {
        match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<AppConfig>(&raw).unwrap_or_default(),
            Err(_) => AppConfig::default(),
        }
    } else {
        AppConfig::default()
    };

    cfg.version = CURRENT_VERSION.to_string();
    if cfg.num_threads <= 0 {
        cfg.num_threads = 4;
    }

    let mut dirty = !existed;

    // Validate or auto-discover model path
    if cfg.model_path.trim().is_empty() || !is_valid_model_dir(Path::new(&cfg.model_path)) {
        if let Some((found_path, found_id, found_name)) = find_best_local_model() {
            cfg.model_path = found_path;
            cfg.model_id = found_id;
            cfg.model_name = found_name;
            dirty = true;
        }
    }

    if cfg.model_id.trim().is_empty() {
        cfg.model_id = detect_model_id(&cfg.model_path);
        dirty = true;
    }

    let normalized_lang = languages::normalize_language_for_model(&cfg.model_id, &cfg.language_code);
    if normalized_lang != cfg.language_code {
        cfg.language_code = normalized_lang;
        dirty = true;
    }

    if cfg.global_hotkey.trim().is_empty() {
        cfg.global_hotkey = "Ctrl+Alt+V".to_string();
        dirty = true;
    }

    if dirty {
        let _ = save(&cfg);
    }

    cfg
}

pub fn save(cfg: &AppConfig) -> std::io::Result<()> {
    let folder = config_folder_path();
    fs::create_dir_all(&folder)?;
    let path = config_file_path();
    let tmp = path.with_extension("json.tmp");

    let mut copy = cfg.clone();
    copy.version = CURRENT_VERSION.to_string();
    let json = serde_json::to_string_pretty(&copy)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    fs::write(&tmp, json)?;
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn detect_model_id(model_path: &str) -> String {
    if model_path.trim().is_empty() {
        return "nemotron-int8".to_string();
    }

    let lower = model_path.to_ascii_lowercase();
    if lower.contains("zipformer-en") || lower.contains("chunk-16") {
        return "zipformer-en".to_string();
    }
    if lower.contains("bilingual") || lower.contains("zh-en") {
        return "zipformer-bilingual".to_string();
    }
    if lower.contains("nemotron") {
        return "nemotron-int8".to_string();
    }

    let p = Path::new(model_path);
    if let Ok(entries) = fs::read_dir(p) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.contains("chunk-16") {
                return "zipformer-en".to_string();
            }
            if name.contains("bilingual") || name.contains("avg-1.int8.onnx") {
                return "zipformer-bilingual".to_string();
            }
        }
    }

    "nemotron-int8".to_string()
}

pub fn get_model_type(_model_id: &str) -> &'static str {
    ""
}

pub fn resolve_transducer_files(dir: &Path) -> Option<TransducerFiles> {
    if !dir.is_dir() {
        return None;
    }

    let entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();

    let find_onnx = |prefix: &str| -> Option<String> {
        let mut fallback: Option<String> = None;
        for p in &entries {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".onnx") || !lower.starts_with(prefix) {
                continue;
            }
            if lower.ends_with(".int8.onnx") {
                return Some(p.to_string_lossy().into_owned());
            }
            if fallback.is_none() {
                fallback = Some(p.to_string_lossy().into_owned());
            }
        }
        fallback
    };

    let encoder = find_onnx("encoder")?;
    let decoder = find_onnx("decoder")?;
    let joiner = find_onnx("joiner")?;

    let default_tokens = dir.join("tokens.txt");
    let tokens = if default_tokens.is_file() {
        default_tokens.to_string_lossy().into_owned()
    } else {
        entries
            .iter()
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| {
                        let l = n.to_ascii_lowercase();
                        l.contains("tokens") && l.ends_with(".txt")
                    })
                    .unwrap_or(false)
            })?
            .to_string_lossy()
            .into_owned()
    };

    Some(TransducerFiles {
        encoder,
        decoder,
        joiner,
        tokens,
    })
}

pub fn is_valid_model_dir(dir: &Path) -> bool {
    resolve_transducer_files(dir).is_some()
}

pub fn find_local_model_by_id(model_id: &str) -> Option<String> {
    let userprofile = userprofile_dir();
    let local_app = local_appdata_dir();
    let roaming_app = appdata_dir();
    let base = exe_dir();

    let mut candidates = vec![
        local_app.join("Programs").join("Kerkenez").join("speech").join("models").join(model_id),
        local_app.join("Programs").join("Kerkenez").join("speech").join(model_id),
        base.join("models").join(model_id),
        base.join("aiModels").join(model_id),
        base.join(model_id),
        roaming_app.join("Kerkenez").join("speech").join("models").join(model_id),
        userprofile.join("Programs").join("ProgramFiles").join("aiModels").join(model_id),
        userprofile.join("aiModels").join(model_id),
        userprofile.join("Downloads").join(model_id),
        PathBuf::from(format!("C:\\aiModels\\{model_id}")),
        PathBuf::from(format!("D:\\aiModels\\{model_id}")),
    ];

    if model_id == "nemotron-int8" {
        candidates.push(local_app.join("Programs").join("Kerkenez").join("speech"));
    }

    for cand in candidates {
        if is_valid_model_dir(&cand) {
            if cand == local_app.join("Programs").join("Kerkenez").join("speech")
                && detect_model_id(&cand.to_string_lossy()) != model_id
            {
                continue;
            }
            return Some(cand.to_string_lossy().into_owned());
        }
    }

    None
}

pub fn find_best_local_model() -> Option<(String, String, String)> {
    for preset in AVAILABLE_MODELS {
        if let Some(path) = find_local_model_by_id(preset.id) {
            return Some((path, preset.id.to_string(), preset.name.to_string()));
        }
    }
    None
}

/// Configures HKCU Run startup. If `target_exe` is provided (e.g. during `--install`),
/// registers that explicit path rather than `current_exe()`.
pub fn set_auto_start(enable: bool, target_exe: Option<&Path>) {
    // 1. Clean legacy startup folder shortcut if present
    let startup_lnk = appdata_dir()
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
        .join("KerkenezSpeech.lnk");
    if startup_lnk.exists() {
        let _ = fs::remove_file(&startup_lnk);
    }

    // 2. Write or remove HKCU\Software\Microsoft\Windows\CurrentVersion\Run
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = to_wide("KerkenezSpeech");
    let legacy_name = to_wide("SpeechRecognation");

    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return;
        }

        if enable {
            let resolved = target_exe
                .map(PathBuf::from)
                .or_else(|| std::env::current_exe().ok())
                .unwrap_or_else(|| exe_dir().join("KerkenezSpeech.exe"));
            let quoted = format!("\"{}\"", resolved.display());
            let wval = to_wide(&quoted);
            let byte_len = (wval.len() * 2) as u32;
            let _ = RegSetValueExW(
                hkey,
                windows::core::PCWSTR(value_name.as_ptr()),
                0,
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    wval.as_ptr() as *const u8,
                    byte_len as usize,
                )),
            );
        } else {
            let _ = RegDeleteValueW(hkey, windows::core::PCWSTR(value_name.as_ptr()));
            let _ = RegDeleteValueW(hkey, windows::core::PCWSTR(legacy_name.as_ptr()));
        }

        let _ = RegCloseKey(hkey);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_csharp_config_json() {
        let legacy = r#"{
          "Version": "0.1.0",
          "ModelId": "nemotron-int8",
          "ModelPath": "",
          "ModelName": "Nemotron-3.5-ASR 0.6B Streaming INT8",
          "LanguageCode": "auto",
          "InputDeviceIndex": -1,
          "TypingMode": 0,
          "OpenMicMode": false,
          "GlobalHotkey": "Win\u002BAlt\u002BV",
          "NumThreads": 4,
          "RamCacheSeconds": 0,
          "AutoStartOnBoot": false,
          "AddTrailingSpace": true
        }"#;

        let cfg: AppConfig = serde_json::from_str(legacy).expect("deserialize legacy config");
        assert_eq!(cfg.model_id, "nemotron-int8");
        assert_eq!(cfg.typing_mode, TypingMode::RealtimeDelta);
        assert_eq!(cfg.global_hotkey, "Win+Alt+V");
        assert_eq!(cfg.ram_cache_seconds, 0);
        assert!(cfg.add_trailing_space);
        assert_eq!(cfg.provider, "cpu");
    }

    #[test]
    fn parses_sentence_mode_int_and_string() {
        let s1: AppConfig = serde_json::from_str(r#"{"TypingMode": 1}"#).unwrap();
        assert_eq!(s1.typing_mode, TypingMode::SentenceBySentence);

        let s2: AppConfig =
            serde_json::from_str(r#"{"TypingMode": "SentenceBySentence"}"#).unwrap();
        assert_eq!(s2.typing_mode, TypingMode::SentenceBySentence);
    }

    #[test]
    fn model_type_uses_auto_detection() {
        assert_eq!(get_model_type("zipformer-en"), "");
        assert_eq!(get_model_type("zipformer-bilingual"), "");
        assert_eq!(get_model_type("nemotron-int8"), "");
    }
}
