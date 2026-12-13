# KerkenezSpeech (Windows 11)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform: Windows](https://img.shields.io/badge/Platform-Windows%2011%20%7C%2010-0078D6.svg)](https://microsoft.com)
[![Language: Rust](https://img.shields.io/badge/Language-Rust-orange.svg)](https://www.rust-lang.org)
[![Engine: Sherpa--ONNX](https://img.shields.io/badge/Engine-Sherpa--ONNX-ff69b4.svg)](https://github.com/k2-fsa/sherpa-onnx)

An ultra-lightweight, native Rust always-on Windows system tray voice keyboard daemon powered by NVIDIA's local streaming **Nemotron-3.5 ASR** transducer model (via Sherpa-ONNX).

---

## Architecture

KerkenezSpeech runs as a single native Win32 binary (`KerkenezSpeech.exe`) with zero runtime dependencies (only `sherpa-onnx-c-api.dll` + `onnxruntime.dll` loaded on demand):

1. **Always-On Tray Daemon (`KerkenezSpeech.exe`)**:
   - Native Win32 message loop (`GetMessage`), custom Windows 11 TintedGlass Acrylic frosted Dark/Light popup menu (matching system theme and transparency preference, destroyed with zero residue on close), upward-expanding drawers for Language/Microphone/Settings, downward-expanding Model selector with quick capability tags and inline download/install prompt, lazy-rendered 32×32 supersampled RGBA tray icons (zero GDI+), `TaskbarCreated` Explorer-restart recovery, and `WM_POWERBROADCAST` / `WM_ENDSESSION` lifecycle handling.
   - **Never loads `onnxruntime.dll`, `ole32.dll`, `dwmapi.dll`, or `winhttp.dll` at idle** — runs with `HeapCompact` + two-stage finite settle trimming to rest at a **sub-100 KB Working Set (~0.09 MB)** with 0.00% idle CPU and zero periodic polling timers.
   - Event-driven COM WASAPI capture thread + 4th-order Butterworth anti-aliased continuous-phase 16 kHz resampler + configurable silence gate for Open-Mic mode.
   - Zero-hook on-demand Z-order focus restoration (checks cloaked/tool/minimized windows only on tray interaction) and grapheme-safe Unicode `SendInput` (plus modifier-release guard, UIPI detection, and optional clipboard paste for long utterances).
2. **Isolated On-Demand ASR Worker (`--worker --pipe <name>`)**:
   - Spawned inside a Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) when dictation starts.
   - Dynamically loads `sherpa-onnx-c-api.dll` + `onnxruntime.dll` and communicates over high-speed binary named pipes.
   - Exits immediately when `RamCacheSeconds == 0` or when the standby timer expires, returning **100% of ONNX Runtime arenas and threads** to Windows.
3. **CLI & Setup (`KerkenezSpeech.exe <command>`)**:
   - Control the running daemon over `\\.\pipe\KerkenezSpeech_IPC` or run the built-in WinHTTP model downloader and installer.

---

## CLI Usage

```powershell
# Start the always-on tray daemon
KerkenezSpeech.exe

# Query daemon state, active hotkey, worker PID, and RAM
KerkenezSpeech.exe status
KerkenezSpeech.exe status --json

# Control dictation
KerkenezSpeech.exe toggle
KerkenezSpeech.exe start
KerkenezSpeech.exe stop
KerkenezSpeech.exe unload
KerkenezSpeech.exe reload
KerkenezSpeech.exe quit

# Setup & model management
KerkenezSpeech.exe --install
KerkenezSpeech.exe --install --quiet
KerkenezSpeech.exe --uninstall
KerkenezSpeech.exe download-model nemotron-int8
```

---

## Configuration & Storage

- **Configuration File**: `%APPDATA%\Kerkenez\speech\config.json` (backward-compatible PascalCase JSON).
- **Rotating Daemon Log**: `%LOCALAPPDATA%\Kerkenez\speech\daemon.log`
- **Default Install Directory**: `%LOCALAPPDATA%\Programs\Kerkenez\speech\`
- **Global Hotkey**: Configurable in `config.json` (`GlobalHotkey`) or the tray menu (`Ctrl+Alt+V`, `Ctrl+Shift+Space`, `Alt+Shift+V`, `Win+Alt+V`, `F9`). If a chord is claimed by Windows, KerkenezSpeech falls back automatically and notifies you instead of failing silently.

---

## Project Structure

```
KerkenezSpeech/
├── src/
│   ├── main.rs               # Entry point (worker / CLI / single-instance daemon)
│   ├── cli.rs                # Console attachment & CLI pipe client
│   ├── config.rs             # Backward-compatible JSON config, model discovery, HKCU Run
│   ├── hotkey.rs             # Hotkey chord parser & RegisterHotKey fallback
│   ├── languages.rs          # 40 Nemotron languages + Zipformer subsets
│   ├── lazy_win.rs           # On-demand WinHTTP, DWM TintedGlass/cloak check, COM, HeapCompact & working-set trim
│   ├── logging.rs            # Rotating file logger (daemon.log)
│   ├── setup.rs              # Lazy WinHTTP model downloader, --install / --uninstall, IShellLinkW
│   ├── win_util.rs           # UTF-16 helpers, paths, process memory query
│   ├── audio/
│   │   ├── resampler.rs      # Anti-aliased 4th-order LPF + continuous-phase 16kHz resampler + SilenceGate
│   │   └── wasapi.rs         # Event-driven COM WASAPI capture & device enumeration
│   ├── input/
│   │   ├── focus.rs          # On-demand Z-order foreground target locator & focus restorer
│   │   └── keyboard.rs       # Grapheme-aware SendInput delta typer, modifier guard, clipboard fallback
│   ├── worker/
│   │   ├── mod.rs            # Length-prefixed binary pipe protocol
│   │   ├── sherpa_ffi.rs     # Dynamic FFI bindings for sherpa-onnx-c-api.dll (v1.13.5)
│   │   ├── process.rs        # Isolated ASR worker event loop
│   │   └── client.rs         # Job-object-managed worker spawner, stderr capture & pipe client
│   └── daemon/
│       ├── icons.rs          # Supersampled 32x32 RGBA DIB tray icon renderer (no GDI+)
│       ├── ipc.rs            # Named pipe JSON control server
│       ├── lifecycle.rs      # Single-coordinator state machine (Unloaded/Loading/Listening/Cached)
│       ├── popup.rs          # Custom 2x-supersampled TintedGlass frosted tray popup renderer & UI
│       ├── popup_layout.rs   # Responsive DPI-aware popup layout & hit-testing geometry
│       ├── theme.rs          # Windows 11 Dark/Light TintedGlass palette & system theme reader
│       └── tray.rs           # Native Win32 message window, two-stage idle trim, TaskbarCreated & power events
├── Cargo.toml
├── build.rs                  # Embeds app.ico via windres
├── build.bat                 # Runs tests, builds release binary, stages .\publish\
├── LICENSE
└── NOTICES.md
```

---

## Building

### Prerequisites
- [Rust](https://rustup.rs/) (`x86_64-pc-windows-gnu` or `msvc`, tested with `rustc 1.99.1`)
- `sherpa-onnx-c-api.dll` + `onnxruntime.dll` (staged in `publish\`)

### Build & Test
```cmd
build.bat
```
Or manually:
```powershell
cargo test
cargo build --release
```

---

## License

This project is licensed under the [MIT License](LICENSE) - &copy; 2026 **KerkenezDev**.
For third-party libraries and model licenses, see [NOTICES.md](NOTICES.md).
