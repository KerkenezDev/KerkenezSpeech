use std::fs::{self, File};
use std::io::{self, BufRead, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, IPersistFile};
use windows::Win32::System::Console::GetConsoleWindow;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MessageBoxW, PostMessageW,
};
use windows::core::{Interface, PCWSTR};

use crate::cli::{print_err, print_out};
use crate::config::{self, AVAILABLE_MODELS, ModelPreset};
use crate::daemon::lifecycle::{LifecycleHandle, UiNotification};
use crate::languages;
use crate::lazy_win::{self, UrlComponentsW};
use crate::win_util::{appdata_dir, exe_dir, from_wide_slice, local_appdata_dir, to_wide, userprofile_dir};
use crate::{log_error, log_info};

pub const WM_APP_DOWNLOAD_PROGRESS: u32 = 0x8000 + 22;
const REG_UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\KerkenezSpeech";

#[derive(Debug, Clone)]
pub struct ModelDownloadStatus {
    pub model_id: String,
    pub file_name: String,
    pub fraction: f32,
    pub downloaded_mb: u64,
    pub total_mb: Option<u64>,
    pub active: bool,
    pub error: Option<String>,
}

static DOWNLOAD_STATUS: Mutex<Option<ModelDownloadStatus>> = Mutex::new(None);

pub fn current_download_status() -> Option<ModelDownloadStatus> {
    DOWNLOAD_STATUS.lock().ok().and_then(|g| g.clone())
}

pub fn clear_finished_download_status() {
    if let Ok(mut g) = DOWNLOAD_STATUS.lock()
        && g.as_ref().is_some_and(|s| !s.active)
    {
        *g = None;
    }
}

pub fn start_background_model_download(
    preset_idx: usize,
    lifecycle: LifecycleHandle,
    notify_hwnd_raw: isize,
) -> Result<(), String> {
    let preset = AVAILABLE_MODELS
        .get(preset_idx)
        .ok_or_else(|| "Unknown model preset".to_string())?;

    {
        let mut guard = DOWNLOAD_STATUS
            .lock()
            .map_err(|_| "Download state lock poisoned".to_string())?;
        if guard.as_ref().is_some_and(|s| s.active) {
            return Err("Another model download is already in progress.".to_string());
        }
        *guard = Some(ModelDownloadStatus {
            model_id: preset.id.to_string(),
            file_name: preset.files.first().copied().unwrap_or("").to_string(),
            fraction: 0.0,
            downloaded_mb: 0,
            total_mb: None,
            active: true,
            error: None,
        });
    }

    let post_progress = move || {
        if notify_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(notify_hwnd_raw as *mut _),
                    WM_APP_DOWNLOAD_PROGRESS,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    };
    post_progress();

    std::thread::Builder::new()
        .name("model-downloader".to_string())
        .spawn(move || {
            let dest_dir = config::default_install_dir().join("models").join(preset.id);
            log_info!(
                "Starting background model download '{}' -> '{}'",
                preset.id,
                dest_dir.display()
            );

            let res: Result<(), String> = (|| {
                fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
                let total_files = preset.files.len().max(1) as f32;
                let mut last_post = Instant::now();

                for (idx, &file_name) in preset.files.iter().enumerate() {
                    let target = dest_dir.join(file_name);
                    if target.is_file()
                        && fs::metadata(&target).map(|m| m.len() > 0).unwrap_or(false)
                    {
                        if let Ok(mut g) = DOWNLOAD_STATUS.lock()
                            && let Some(st) = g.as_mut()
                        {
                            st.file_name = file_name.to_string();
                            st.fraction = ((idx + 1) as f32 / total_files).clamp(0.0, 1.0);
                        }
                        post_progress();
                        continue;
                    }

                    let url = format!("{}/{}", preset.hf_base_url, file_name);
                    download_file_winhttp(&url, &target, |read, total| {
                        let file_frac = total
                            .filter(|&t| t > 0)
                            .map(|t| (read as f32) / (t as f32))
                            .unwrap_or(0.0);
                        let overall = ((idx as f32) + file_frac) / total_files;
                        if let Ok(mut g) = DOWNLOAD_STATUS.lock()
                            && let Some(st) = g.as_mut()
                        {
                            st.file_name = file_name.to_string();
                            st.fraction = overall.clamp(0.0, 1.0);
                            st.downloaded_mb = read / (1024 * 1024);
                            st.total_mb = total.map(|t| (t / (1024 * 1024)).max(1));
                        }
                        if last_post.elapsed() >= Duration::from_millis(120) {
                            last_post = Instant::now();
                            post_progress();
                        }
                    })?;
                }
                Ok(())
            })();

            match res {
                Ok(()) => {
                    let dest_str = dest_dir.to_string_lossy().into_owned();
                    let pid = preset.id.to_string();
                    let pname = preset.name.to_string();
                    lifecycle.update_config(move |cfg| {
                        cfg.model_id = pid.clone();
                        cfg.model_name = pname;
                        cfg.model_path = dest_str;
                        cfg.language_code =
                            languages::normalize_language_for_model(&pid, &cfg.language_code);
                    });
                    if let Ok(mut g) = DOWNLOAD_STATUS.lock()
                        && let Some(st) = g.as_mut()
                    {
                        st.active = false;
                        st.fraction = 1.0;
                        st.error = None;
                    }
                    lifecycle.mailbox().push(UiNotification::Balloon {
                        title: "Model Installed".to_string(),
                        body: format!("{} is installed and active.", preset.short_name),
                        is_error: false,
                    });
                    log_info!("Model '{}' installed successfully", preset.id);
                }
                Err(e) => {
                    log_error!("Model '{}' download failed: {e}", preset.id);
                    // Clean up partial .part files on failure
                    for &file_name in preset.files {
                        let part = dest_dir.join(file_name).with_extension("part");
                        let _ = fs::remove_file(part);
                    }
                    if let Ok(mut g) = DOWNLOAD_STATUS.lock()
                        && let Some(st) = g.as_mut()
                    {
                        st.active = false;
                        st.error = Some(e.clone());
                    }
                    lifecycle.mailbox().push(UiNotification::Balloon {
                        title: "Model Download Failed".to_string(),
                        body: e,
                        is_error: true,
                    });
                }
            }
            post_progress();
        })
        .map_err(|e| format!("Failed spawning download thread: {e}"))?;

    Ok(())
}

struct WinHttpHandle {
    handle: *mut core::ffi::c_void,
    close: unsafe extern "system" fn(*mut core::ffi::c_void) -> i32,
}
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = (self.close)(self.handle);
            }
        }
    }
}

pub fn kill_running_instances() {
    let my_pid = std::process::id();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        if snap == INVALID_HANDLE_VALUE {
            return;
        }

        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                if pe.th32ProcessID != my_pid {
                    let name = from_wide_slice(&pe.szExeFile);
                    if name.eq_ignore_ascii_case("KerkenezSpeech.exe")
                        || name.eq_ignore_ascii_case("Speech Recognation.exe")
                    {
                        if let Ok(hproc) = OpenProcess(PROCESS_TERMINATE, false, pe.th32ProcessID) {
                            let _ = TerminateProcess(hproc, 0);
                            let _ = CloseHandle(hproc);
                        }
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
}

pub fn download_file_winhttp<F>(url: &str, dest_path: &Path, mut on_progress: F) -> Result<(), String>
where
    F: FnMut(u64, Option<u64>),
{
    let wh = lazy_win::winhttp()?;
    let wurl = to_wide(url);
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut uc = UrlComponentsW {
        dwStructSize: std::mem::size_of::<UrlComponentsW>() as u32,
        lpszHostName: host_buf.as_mut_ptr(),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: path_buf.as_mut_ptr(),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    if unsafe { (wh.crack_url)(wurl.as_ptr(), 0, 0, &mut uc) } == 0 {
        return Err(format!("Invalid URL '{url}'"));
    }

    let host = from_wide_slice(&host_buf);
    let url_path = from_wide_slice(&path_buf);
    let is_https = uc.nScheme == 2; // INTERNET_SCHEME_HTTPS

    let agent = to_wide(&format!("KerkenezSpeech/{}", config::CURRENT_VERSION));
    let h_session = unsafe {
        (wh.open)(
            agent.as_ptr(),
            lazy_win::WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if h_session.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let _s = WinHttpHandle {
        handle: h_session,
        close: wh.close_handle,
    };

    let policy = lazy_win::WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
    unsafe {
        let _ = (wh.set_option)(
            h_session,
            lazy_win::WINHTTP_OPTION_REDIRECT_POLICY,
            &policy as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }

    let whost = to_wide(&host);
    let h_connect = unsafe { (wh.connect)(h_session, whost.as_ptr(), uc.nPort, 0) };
    if h_connect.is_null() {
        return Err(format!("WinHttpConnect('{host}') failed"));
    }
    let _c = WinHttpHandle {
        handle: h_connect,
        close: wh.close_handle,
    };

    let wverb = to_wide("GET");
    let wpath = to_wide(&url_path);
    let flags = if is_https {
        lazy_win::WINHTTP_FLAG_SECURE
    } else {
        0
    };
    let h_request = unsafe {
        (wh.open_request)(
            h_connect,
            wverb.as_ptr(),
            wpath.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        )
    };
    if h_request.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    let _r = WinHttpHandle {
        handle: h_request,
        close: wh.close_handle,
    };

    unsafe {
        if (wh.send_request)(h_request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) == 0 {
            return Err("HTTP send failed".to_string());
        }
        if (wh.receive_response)(h_request, std::ptr::null_mut()) == 0 {
            return Err("HTTP response failed".to_string());
        }
    }

    let mut status_code: u32 = 0;
    let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        if (wh.query_headers)(
            h_request,
            lazy_win::WINHTTP_QUERY_STATUS_CODE | lazy_win::WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut status_code as *mut u32 as *mut _,
            &mut status_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err("Failed reading HTTP status".to_string());
        }
    }
    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP error {status_code} downloading '{url}'"));
    }

    let mut content_len_str = vec![0u16; 64];
    let mut cl_bytes = (content_len_str.len() * 2) as u32;
    let total_bytes: Option<u64> = unsafe {
        if (wh.query_headers)(
            h_request,
            lazy_win::WINHTTP_QUERY_CONTENT_LENGTH,
            std::ptr::null(),
            content_len_str.as_mut_ptr() as *mut _,
            &mut cl_bytes,
            std::ptr::null_mut(),
        ) != 0
        {
            from_wide_slice(&content_len_str).trim().parse::<u64>().ok()
        } else {
            None
        }
    };

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let part_path = dest_path.with_extension("part");
    let mut file = File::create(&part_path)
        .map_err(|e| format!("Cannot create '{}': {e}", part_path.display()))?;

    let mut total_read = 0u64;
    let mut buf = vec![0u8; 65536];

    loop {
        let mut avail: u32 = 0;
        if unsafe { (wh.query_data_available)(h_request, &mut avail) } == 0 {
            return Err("WinHttpQueryDataAvailable failed".to_string());
        }
        if avail == 0 {
            break;
        }

        let to_read = (avail as usize).min(buf.len());
        let mut read_now: u32 = 0;
        if unsafe { (wh.read_data)(h_request, buf.as_mut_ptr() as *mut _, to_read as u32, &mut read_now) }
            == 0
        {
            return Err("WinHttpReadData failed".to_string());
        }
        if read_now == 0 {
            break;
        }

        file.write_all(&buf[..read_now as usize])
            .map_err(|e| format!("File write error: {e}"))?;
        total_read += read_now as u64;
        on_progress(total_read, total_bytes);
    }

    file.flush().map_err(|e| e.to_string())?;
    drop(file);

    if dest_path.exists() {
        let _ = fs::remove_file(dest_path);
    }
    fs::rename(&part_path, dest_path)
        .map_err(|e| format!("Failed finalizing '{}': {e}", dest_path.display()))?;
    Ok(())
}

pub fn download_model(preset: &ModelPreset, dest_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;

    for (idx, &file_name) in preset.files.iter().enumerate() {
        let target = dest_dir.join(file_name);
        if target.is_file()
            && fs::metadata(&target).map(|m| m.len() > 0).unwrap_or(false)
        {
            print_out(&format!(
                "[{}/{}] {} already exists, skipping.\n",
                idx + 1,
                preset.files.len(),
                file_name
            ));
            continue;
        }

        let url = format!("{}/{}", preset.hf_base_url, file_name);
        print_out(&format!(
            "[{}/{}] Downloading {}...\n",
            idx + 1,
            preset.files.len(),
            file_name
        ));

        let mut last_mb = u64::MAX;
        download_file_winhttp(&url, &target, |read, total| {
            let mb = read / (1024 * 1024);
            if mb != last_mb {
                last_mb = mb;
                if let Some(tot) = total {
                    let tot_mb = tot / (1024 * 1024);
                    print_out(&format!("\r  {file_name}: {mb} MB / {tot_mb} MB   "));
                } else {
                    print_out(&format!("\r  {file_name}: {mb} MB   "));
                }
            }
        })?;
        print_out("\n");
    }

    Ok(())
}

pub fn run_download_model_cmd(model_id: &str) -> i32 {
    let Some(preset) = AVAILABLE_MODELS
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(model_id))
    else {
        print_err(&format!(
            "Unknown model '{model_id}'. Valid IDs: nemotron-int8, zipformer-en, zipformer-bilingual\n"
        ));
        return 2;
    };

    let dest = config::default_install_dir().join("models").join(preset.id);
    match download_model(preset, &dest) {
        Ok(()) => {
            let mut cfg = config::load_or_create();
            cfg.model_id = preset.id.to_string();
            cfg.model_name = preset.name.to_string();
            cfg.model_path = dest.to_string_lossy().into_owned();
            cfg.language_code =
                languages::normalize_language_for_model(&cfg.model_id, &cfg.language_code);
            let _ = config::save(&cfg);
            print_out(&format!(
                "Downloaded '{}' to {}\n",
                preset.id,
                dest.display()
            ));
            0
        }
        Err(e) => {
            print_err(&format!("Download failed: {e}\n"));
            1
        }
    }
}

pub fn run_install(quiet: bool) -> i32 {
    print_out(&format!(
        "KerkenezSpeech Setup (v{})\n================================\n",
        config::CURRENT_VERSION
    ));

    let existing_loc = get_installed_location();
    let default_dir = existing_loc
        .map(PathBuf::from)
        .unwrap_or_else(config::default_install_dir);

    let target_dir = if quiet {
        default_dir
    } else {
        print_out(&format!("Target directory [{}]: ", default_dir.display()));
        let line = read_line_trimmed();
        if line.is_empty() {
            default_dir
        } else {
            PathBuf::from(line)
        }
    };

    if let Err(e) = fs::create_dir_all(&target_dir) {
        print_err(&format!("Failed creating '{}': {e}\n", target_dir.display()));
        return 1;
    }

    let local_nemotron = config::find_local_model_by_id("nemotron-int8");
    let (chosen_id, chosen_name, chosen_path) = if quiet {
        if let Some(p) = local_nemotron {
            (
                "nemotron-int8".to_string(),
                AVAILABLE_MODELS[0].name.to_string(),
                p,
            )
        } else {
            let dest = target_dir.join("models").join(AVAILABLE_MODELS[0].id);
            if let Err(e) = download_model(&AVAILABLE_MODELS[0], &dest) {
                print_err(&format!("Model download failed: {e}\n"));
                return 1;
            }
            (
                AVAILABLE_MODELS[0].id.to_string(),
                AVAILABLE_MODELS[0].name.to_string(),
                dest.to_string_lossy().into_owned(),
            )
        }
    } else {
        print_out("\nSelect Speech Recognition Model:\n");
        if let Some(ref p) = local_nemotron {
            print_out(&format!("  [1] {} [Found locally: {p}]\n", AVAILABLE_MODELS[0].name));
        } else {
            print_out(&format!("  [1] {}\n      {}\n", AVAILABLE_MODELS[0].name, AVAILABLE_MODELS[0].description));
        }
        print_out(&format!("  [2] {}\n      {}\n", AVAILABLE_MODELS[1].name, AVAILABLE_MODELS[1].description));
        print_out(&format!("  [3] {}\n      {}\n", AVAILABLE_MODELS[2].name, AVAILABLE_MODELS[2].description));
        print_out("  [4] Custom local model directory\n");
        print_out("Choice [1-4] (default 1): ");
        let choice = read_line_trimmed();
        match choice.as_str() {
            "2" | "3" => {
                let idx = if choice == "2" { 1 } else { 2 };
                let preset = &AVAILABLE_MODELS[idx];
                let dest = target_dir.join("models").join(preset.id);
                if let Err(e) = download_model(preset, &dest) {
                    print_err(&format!("Model download failed: {e}\n"));
                    return 1;
                }
                (
                    preset.id.to_string(),
                    preset.name.to_string(),
                    dest.to_string_lossy().into_owned(),
                )
            }
            "4" => {
                print_out("Enter absolute path to model directory: ");
                let custom = read_line_trimmed();
                let id = config::detect_model_id(&custom);
                (id, "Custom Local Transducer Model".to_string(), custom)
            }
            _ => {
                if let Some(p) = local_nemotron {
                    (
                        "nemotron-int8".to_string(),
                        AVAILABLE_MODELS[0].name.to_string(),
                        p,
                    )
                } else {
                    let dest = target_dir.join("models").join("nemotron-int8");
                    if let Err(e) = download_model(&AVAILABLE_MODELS[0], &dest) {
                        print_err(&format!("Model download failed: {e}\n"));
                        return 1;
                    }
                    (
                        AVAILABLE_MODELS[0].id.to_string(),
                        AVAILABLE_MODELS[0].name.to_string(),
                        dest.to_string_lossy().into_owned(),
                    )
                }
            }
        }
    };

    let (create_start_menu, create_desktop, auto_start) = if quiet {
        (true, false, true)
    } else {
        print_out("Create Start Menu shortcut? [Y/n]: ");
        let sm = !read_line_trimmed().eq_ignore_ascii_case("n");
        print_out("Create Desktop shortcut? [Y/n]: ");
        let dt = !read_line_trimmed().eq_ignore_ascii_case("n");
        print_out("Start automatically with Windows? [y/N]: ");
        let au = read_line_trimmed().eq_ignore_ascii_case("y");
        (sm, dt, au)
    };

    kill_running_instances();

    let src_exe = std::env::current_exe().unwrap_or_else(|_| exe_dir().join("KerkenezSpeech.exe"));
    let dst_exe = target_dir.join("KerkenezSpeech.exe");
    let dst_ico = target_dir.join("app.ico");

    if src_exe != dst_exe {
        if let Err(e) = fs::copy(&src_exe, &dst_exe) {
            print_err(&format!("Failed copying executable: {e}\n"));
            return 1;
        }
    }

    for ico_cand in [exe_dir().join("app.ico"), PathBuf::from("app.ico")] {
        if ico_cand.is_file() && ico_cand != dst_ico {
            let _ = fs::copy(&ico_cand, &dst_ico);
            break;
        }
    }

    // Copy sibling ONNX / Sherpa DLLs from exe dir or ./publish
    for dll in ["onnxruntime.dll", "sherpa-onnx-c-api.dll"] {
        let dst_dll = target_dir.join(dll);
        let cands = [
            exe_dir().join(dll),
            exe_dir().join("publish").join(dll),
            PathBuf::from("publish").join(dll),
        ];
        for cand in cands {
            if cand.is_file() && cand != dst_dll {
                let _ = fs::copy(&cand, &dst_dll);
                break;
            }
        }
    }

    // Update config.json
    let mut cfg = config::load_or_create();
    cfg.model_id = chosen_id;
    cfg.model_name = chosen_name;
    cfg.model_path = chosen_path;
    cfg.language_code = languages::normalize_language_for_model(&cfg.model_id, &cfg.language_code);
    cfg.auto_start_on_boot = auto_start;
    if let Err(e) = config::save(&cfg) {
        print_err(&format!("Failed saving config.json: {e}\n"));
    }

    // Register uninstall + HKCU Run pointing to the INSTALLED exe (never installer path!)
    register_uninstall(&target_dir, &dst_exe, &dst_ico);
    config::set_auto_start(auto_start, Some(&dst_exe));

    if create_start_menu {
        let sm_programs = start_menu_programs_dir();
        let sm_dir = start_menu_kerkenez_dir(&sm_programs);
        let _ = fs::create_dir_all(&sm_dir);
        let sm_lnk = start_menu_shortcut_path(&sm_programs);
        if create_shortcut(
            &sm_lnk,
            &dst_exe,
            "KerkenezSpeech Voice Keyboard",
            &dst_ico,
        ) {
            cleanup_legacy_start_menu(&sm_programs);
        }
    }

    if create_desktop {
        let desktop_dir = userprofile_dir().join("Desktop");
        let dt_lnk = desktop_shortcut_path(&desktop_dir);
        if create_shortcut(
            &dt_lnk,
            &dst_exe,
            "KerkenezSpeech Voice Keyboard",
            &dst_ico,
        ) {
            let _ = fs::remove_file(legacy_desktop_shortcut_path(&desktop_dir));
        }
    }

    print_out(&format!(
        "\n[OK] KerkenezSpeech v{} installed at {}\n",
        config::CURRENT_VERSION,
        target_dir.display()
    ));

    if !quiet {
        print_out("Launch KerkenezSpeech now? [Y/n]: ");
        if !read_line_trimmed().eq_ignore_ascii_case("n") {
            let _ = Command::new(&dst_exe).current_dir(&target_dir).spawn();
        }
    }

    0
}

pub fn ensure_uninstall_registration() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let Some(install_dir) = exe_path.parent() else {
        return;
    };
    let expected_cmd = format_uninstall_command(&exe_path, false);
    let expected_loc = install_dir.to_string_lossy();
    if read_uninstall_reg_sz("UninstallString").as_deref() == Some(expected_cmd.as_str())
        && read_uninstall_reg_sz("DisplayVersion").as_deref() == Some(config::CURRENT_VERSION)
        && read_uninstall_reg_sz("InstallLocation").as_deref() == Some(expected_loc.as_ref())
    {
        return;
    }
    let ico_path = install_dir.join("app.ico");
    register_uninstall(install_dir, &exe_path, &ico_path);
}

pub fn run_uninstall(quiet: bool) -> i32 {
    let headless_gui = !quiet && unsafe { GetConsoleWindow().0.is_null() };
    if headless_gui {
        let title = to_wide("Uninstall KerkenezSpeech");
        let body = to_wide(
            "Are you sure you want to uninstall KerkenezSpeech?\n\n\
             This will stop the background daemon and remove your configuration, logs, downloaded speech models, shortcuts, startup entry, and Apps & Features registration.",
        );
        let rc = unsafe {
            MessageBoxW(
                None,
                PCWSTR(body.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        if rc != IDYES {
            return 0;
        }
    }

    let _ = crate::daemon::ipc::send_ipc_request("quit");
    std::thread::sleep(Duration::from_millis(250));
    kill_running_instances();
    config::set_auto_start(false, None);
    remove_shortcuts();

    let installed_loc = get_installed_location();
    unregister_uninstall();

    let default_dir = config::default_install_dir();
    let app_dirs = vec![
        config::config_folder_path(),
        appdata_dir().join("Speech Recognation"),
        default_dir.clone(),
        local_appdata_dir().join("Kerkenez").join("speech"),
        local_appdata_dir().join("Programs").join("Speech Recognation"),
        local_appdata_dir().join("Speech Recognation"),
    ];

    // Schedule delayed cleanup for any locked running binary, and immediately remove unlocked dirs
    let mut delayed_cmds = Vec::new();
    for dir in &app_dirs {
        if dir.exists() && fs::remove_dir_all(dir).is_err() {
            delayed_cmds.push(format!("rmdir /s /q \"{}\" 2>NUL", dir.display()));
        }
    }

    // Safe portable cleanup for any custom InstallLocation / exe directory outside default_install_dir
    let default_norm = default_dir.to_string_lossy().to_ascii_lowercase();
    let mut portable_dirs: Vec<PathBuf> = Vec::new();
    if let Some(loc) = installed_loc {
        portable_dirs.push(PathBuf::from(loc));
    }
    if let Ok(cur_exe) = std::env::current_exe()
        && let Some(parent) = cur_exe.parent()
    {
        portable_dirs.push(parent.to_path_buf());
    }

    let mut seen_dirs: Vec<String> = Vec::new();
    for dir in portable_dirs {
        if !dir.is_dir() {
            continue;
        }
        let norm = dir.to_string_lossy().to_ascii_lowercase();
        if norm == default_norm
            || norm.starts_with(&format!("{default_norm}\\"))
            || seen_dirs.contains(&norm)
        {
            continue;
        }
        seen_dirs.push(norm);

        let mut dir_has_delayed = false;
        for name in [
            "KerkenezSpeech.exe",
            "sherpa-onnx-c-api.dll",
            "onnxruntime.dll",
            "app.ico",
            "LICENSE",
            "NOTICES.md",
            "README.md",
        ] {
            let f = dir.join(name);
            if f.is_file() && fs::remove_file(&f).is_err() {
                delayed_cmds.push(format!("del /f /q \"{}\" 2>NUL", f.display()));
                dir_has_delayed = true;
            }
        }
        if dir_has_delayed {
            delayed_cmds.push(format!("rmdir \"{}\" 2>NUL", dir.display()));
        } else {
            let _ = fs::remove_dir(&dir);
        }
    }

    if !delayed_cmds.is_empty() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let cmd = format!(
            "timeout /t 2 /nobreak > NUL & {}",
            delayed_cmds.join(" & ")
        );
        let _ = Command::new("cmd.exe")
            .args(["/c", &cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    if headless_gui {
        let title = to_wide("Uninstall KerkenezSpeech");
        let body = to_wide("KerkenezSpeech has been uninstalled.");
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(body.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    } else if !quiet {
        print_out("[OK] KerkenezSpeech has been uninstalled.\n");
    }
    0
}

fn read_line_trimmed() -> String {
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    line.trim().to_string()
}

fn read_uninstall_reg_sz(value_name: &str) -> Option<String> {
    let wkey = to_wide(REG_UNINSTALL_KEY);
    let wval = to_wide(value_name);
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let res = RegQueryValueExW(
            hkey,
            PCWSTR(wval.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() {
            Some(from_wide_slice(&buf))
        } else {
            None
        }
    }
}

fn get_installed_location() -> Option<String> {
    read_uninstall_reg_sz("InstallLocation")
}

fn format_uninstall_command(exe_path: &Path, quiet: bool) -> String {
    if quiet {
        format!("\"{}\" --uninstall --quiet", exe_path.display())
    } else {
        format!("\"{}\" --uninstall", exe_path.display())
    }
}

fn format_install_date() -> String {
    let st = unsafe { GetLocalTime() };
    format!("{:04}{:02}{:02}", st.wYear, st.wMonth, st.wDay)
}

fn estimate_install_size_kb(install_dir: &Path) -> u32 {
    let total_bytes: u64 = [
        "KerkenezSpeech.exe",
        "onnxruntime.dll",
        "sherpa-onnx-c-api.dll",
        "app.ico",
    ]
    .iter()
    .filter_map(|name| fs::metadata(install_dir.join(name)).ok().map(|m| m.len()))
    .sum();
    ((total_bytes / 1024) as u32).max(24_000)
}

fn register_uninstall(install_dir: &Path, exe_path: &Path, ico_path: &Path) {
    let wkey = to_wide(REG_UNINSTALL_KEY);
    unsafe {
        let mut hkey = Default::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wkey.as_ptr()),
            0,
            None,
            Default::default(),
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_err()
        {
            return;
        }

        let set_sz = |name: &str, val: &str| {
            let wn = to_wide(name);
            let wv = to_wide(val);
            let bytes = std::slice::from_raw_parts(wv.as_ptr() as *const u8, wv.len() * 2);
            let _ = RegSetValueExW(hkey, PCWSTR(wn.as_ptr()), 0, REG_SZ, Some(bytes));
        };

        let set_dw = |name: &str, val: u32| {
            let wn = to_wide(name);
            let bytes = val.to_ne_bytes();
            let _ = RegSetValueExW(hkey, PCWSTR(wn.as_ptr()), 0, REG_DWORD, Some(&bytes));
        };

        set_sz("DisplayName", "KerkenezSpeech");
        set_sz("DisplayVersion", config::CURRENT_VERSION);
        set_sz("Publisher", "KerkenezDev");
        set_sz("URLInfoAbout", "https://github.com/KerkenezDev/KerkenezSpeech");
        set_sz("InstallDate", &format_install_date());
        set_sz("InstallLocation", &install_dir.to_string_lossy());
        let icon = if ico_path.exists() {
            ico_path.to_string_lossy().into_owned()
        } else {
            format!("{},0", exe_path.display())
        };
        set_sz("DisplayIcon", &icon);
        set_sz("UninstallString", &format_uninstall_command(exe_path, false));
        set_sz("QuietUninstallString", &format_uninstall_command(exe_path, true));
        set_dw("NoModify", 1);
        set_dw("NoRepair", 1);
        set_dw("EstimatedSize", estimate_install_size_kb(install_dir));

        let _ = RegCloseKey(hkey);
    }
}

fn unregister_uninstall() {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(to_wide(REG_UNINSTALL_KEY).as_ptr()));
        let _ = RegDeleteTreeW(
            HKEY_CURRENT_USER,
            PCWSTR(to_wide(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SpeechRecognation").as_ptr()),
        );
    }
}

fn start_menu_programs_dir() -> PathBuf {
    appdata_dir()
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
}

fn start_menu_kerkenez_dir(sm_programs: &Path) -> PathBuf {
    sm_programs.join("Kerkenez")
}

fn start_menu_shortcut_path(sm_programs: &Path) -> PathBuf {
    start_menu_kerkenez_dir(sm_programs).join("Kerkenez Speech.lnk")
}

fn legacy_start_menu_dir(sm_programs: &Path) -> PathBuf {
    sm_programs.join("KerkenezSpeech")
}

fn legacy_start_menu_folder_shortcut(sm_programs: &Path) -> PathBuf {
    legacy_start_menu_dir(sm_programs).join("KerkenezSpeech.lnk")
}

fn legacy_start_menu_root_shortcut(sm_programs: &Path) -> PathBuf {
    sm_programs.join("KerkenezSpeech.lnk")
}

fn desktop_shortcut_path(desktop_dir: &Path) -> PathBuf {
    desktop_dir.join("Kerkenez Speech.lnk")
}

fn legacy_desktop_shortcut_path(desktop_dir: &Path) -> PathBuf {
    desktop_dir.join("KerkenezSpeech.lnk")
}

fn cleanup_legacy_start_menu(sm_programs: &Path) {
    let _ = fs::remove_file(legacy_start_menu_folder_shortcut(sm_programs));
    let _ = fs::remove_file(legacy_start_menu_root_shortcut(sm_programs));
    let _ = fs::remove_dir(legacy_start_menu_dir(sm_programs));
}

pub fn migrate_legacy_start_menu_shortcut() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let ico_path = exe_path
        .parent()
        .map(|p| p.join("app.ico"))
        .unwrap_or_default();
    let sm_programs = start_menu_programs_dir();
    migrate_legacy_start_menu_shortcut_in(&sm_programs, |new_lnk| {
        create_shortcut(new_lnk, &exe_path, "KerkenezSpeech Voice Keyboard", &ico_path)
    });
}

fn migrate_legacy_start_menu_shortcut_in<F>(sm_programs: &Path, create_new: F)
where
    F: FnOnce(&Path) -> bool,
{
    let has_legacy = legacy_start_menu_folder_shortcut(sm_programs).is_file()
        || legacy_start_menu_root_shortcut(sm_programs).is_file();
    if !has_legacy {
        let _ = fs::remove_dir(legacy_start_menu_dir(sm_programs));
        return;
    }

    let new_lnk = start_menu_shortcut_path(sm_programs);
    if !new_lnk.is_file() {
        let _ = fs::create_dir_all(start_menu_kerkenez_dir(sm_programs));
        if !create_new(&new_lnk) {
            return;
        }
    }

    cleanup_legacy_start_menu(sm_programs);
}

fn create_shortcut(lnk_path: &Path, target: &Path, desc: &str, icon_path: &Path) -> bool {
    let mut created = false;
    unsafe {
        if lazy_win::co_initialize_ex(COINIT_APARTMENTTHREADED.0 as u32).is_err() {
            return false;
        }

        if let Ok(link) =
            lazy_win::co_create_instance::<IShellLinkW>(&ShellLink, CLSCTX_INPROC_SERVER.0)
        {
            let _ = link.SetPath(PCWSTR(to_wide(&target.to_string_lossy()).as_ptr()));
            if let Some(parent) = target.parent() {
                let _ = link.SetWorkingDirectory(PCWSTR(to_wide(&parent.to_string_lossy()).as_ptr()));
            }
            let _ = link.SetDescription(PCWSTR(to_wide(desc).as_ptr()));
            if icon_path.exists() {
                let _ = link.SetIconLocation(PCWSTR(to_wide(&icon_path.to_string_lossy()).as_ptr()), 0);
            }
            if let Ok(pf) = link.cast::<IPersistFile>()
                && pf.Save(PCWSTR(to_wide(&lnk_path.to_string_lossy()).as_ptr()), true).is_ok()
            {
                created = lnk_path.is_file();
            }
        }

        lazy_win::co_uninitialize();
    }
    created
}

fn remove_shortcuts() {
    let dt = userprofile_dir().join("Desktop");
    let sm_programs = start_menu_programs_dir();
    remove_shortcuts_in(&sm_programs, &dt);
}

fn remove_shortcuts_in(sm_programs: &Path, desktop_dir: &Path) {
    let _ = fs::remove_file(desktop_shortcut_path(desktop_dir));
    let _ = fs::remove_file(legacy_desktop_shortcut_path(desktop_dir));
    let _ = fs::remove_file(desktop_dir.join("Speech Recognation.lnk"));

    let _ = fs::remove_file(start_menu_shortcut_path(sm_programs));
    let _ = fs::remove_dir(start_menu_kerkenez_dir(sm_programs));
    cleanup_legacy_start_menu(sm_programs);
    let _ = fs::remove_dir_all(sm_programs.join("Speech Recognation"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kerkenez_speech_setup_test_{}_{}_{}",
            std::process::id(),
            id,
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn formats_uninstall_commands_and_install_date() {
        let p = Path::new(r"C:\Apps\KerkenezSpeech\KerkenezSpeech.exe");
        assert_eq!(
            format_uninstall_command(p, false),
            r#""C:\Apps\KerkenezSpeech\KerkenezSpeech.exe" --uninstall"#
        );
        assert_eq!(
            format_uninstall_command(p, true),
            r#""C:\Apps\KerkenezSpeech\KerkenezSpeech.exe" --uninstall --quiet"#
        );
        let date = format_install_date();
        assert_eq!(date.len(), 8);
        assert!(date.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn migrates_legacy_start_menu_shortcut_and_removes_empty_folder() {
        let root = make_temp_dir("migrate_empty");
        let legacy_dir = legacy_start_menu_dir(&root);
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_lnk = legacy_start_menu_folder_shortcut(&root);
        fs::write(&legacy_lnk, b"legacy").unwrap();

        migrate_legacy_start_menu_shortcut_in(&root, |new_lnk| {
            fs::write(new_lnk, b"new").is_ok()
        });

        assert!(start_menu_shortcut_path(&root).is_file());
        assert!(!legacy_lnk.exists());
        assert!(!legacy_dir.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn migration_preserves_non_empty_legacy_folder() {
        let root = make_temp_dir("migrate_nonempty");
        let legacy_dir = legacy_start_menu_dir(&root);
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_lnk = legacy_start_menu_folder_shortcut(&root);
        let other = legacy_dir.join("unrelated.txt");
        fs::write(&legacy_lnk, b"legacy").unwrap();
        fs::write(&other, b"keep").unwrap();

        migrate_legacy_start_menu_shortcut_in(&root, |new_lnk| {
            fs::write(new_lnk, b"new").is_ok()
        });

        assert!(start_menu_shortcut_path(&root).is_file());
        assert!(!legacy_lnk.exists());
        assert!(legacy_dir.is_dir());
        assert!(other.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn migration_keeps_legacy_shortcut_if_create_fails() {
        let root = make_temp_dir("migrate_fail");
        let legacy_dir = legacy_start_menu_dir(&root);
        fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_lnk = legacy_start_menu_folder_shortcut(&root);
        fs::write(&legacy_lnk, b"legacy").unwrap();

        migrate_legacy_start_menu_shortcut_in(&root, |_new_lnk| false);

        assert!(!start_menu_shortcut_path(&root).exists());
        assert!(legacy_lnk.is_file());
        assert!(legacy_dir.is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_shortcuts_cleans_only_empty_kerkenez_folders() {
        let root = make_temp_dir("remove_empty");
        let sm = root.join("Programs");
        let dt = root.join("Desktop");
        fs::create_dir_all(start_menu_kerkenez_dir(&sm)).unwrap();
        fs::create_dir_all(legacy_start_menu_dir(&sm)).unwrap();
        fs::create_dir_all(&dt).unwrap();

        fs::write(start_menu_shortcut_path(&sm), b"new").unwrap();
        fs::write(legacy_start_menu_folder_shortcut(&sm), b"legacy").unwrap();
        fs::write(desktop_shortcut_path(&dt), b"dt-new").unwrap();
        fs::write(legacy_desktop_shortcut_path(&dt), b"dt-old").unwrap();

        remove_shortcuts_in(&sm, &dt);

        assert!(!start_menu_shortcut_path(&sm).exists());
        assert!(!start_menu_kerkenez_dir(&sm).exists());
        assert!(!legacy_start_menu_dir(&sm).exists());
        assert!(!desktop_shortcut_path(&dt).exists());
        assert!(!legacy_desktop_shortcut_path(&dt).exists());

        // Sibling shortcut in Programs\Kerkenez must keep the folder intact
        fs::create_dir_all(start_menu_kerkenez_dir(&sm)).unwrap();
        let sibling = start_menu_kerkenez_dir(&sm).join("Kerkenez Mail.lnk");
        fs::write(start_menu_shortcut_path(&sm), b"new").unwrap();
        fs::write(&sibling, b"mail").unwrap();

        remove_shortcuts_in(&sm, &dt);

        assert!(!start_menu_shortcut_path(&sm).exists());
        assert!(start_menu_kerkenez_dir(&sm).is_dir());
        assert!(sibling.is_file());
        let _ = fs::remove_dir_all(&root);
    }
}
