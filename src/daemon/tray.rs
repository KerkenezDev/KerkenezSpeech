use std::cell::RefCell;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    KillTimer, MSG, PBT_APMSUSPEND, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetTimer, TranslateMessage, WM_APP, WM_DESTROY, WM_ENDSESSION,
    WM_HOTKEY, WM_LBUTTONUP, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
};
use windows::core::PCWSTR;

use crate::config;
use crate::daemon::icons::IconSet;
use crate::daemon::ipc::IpcServer;
use crate::daemon::lifecycle::{
    DaemonSnapshot, EngineState, LifecycleHandle, UiMailbox, UiNotification,
};
use crate::daemon::popup::{TrayPopup, WM_APP_POPUP_DISMISSED};
use crate::hotkey;
use crate::input::focus::FocusManager;
use crate::languages;
use crate::logging;
use crate::win_util::{self, to_wide};
use crate::{log_info, log_warn};

const HOTKEY_ID: i32 = 1;
const TIMER_IDLE_TRIM: usize = 1;
const TIMER_IDLE_TRIM_SETTLE: usize = 2;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_APP_UI_UPDATE: u32 = WM_APP + 10;
const WM_APP_IDLE_TRIM: u32 = WM_APP + 23;

struct TrayState {
    hwnd: HWND,
    wm_taskbar_created: u32,
    icons: IconSet,
    focus_manager: FocusManager,
    lifecycle: LifecycleHandle,
    mailbox: std::sync::Arc<UiMailbox>,
    last_snapshot: DaemonSnapshot,
    last_popup_dismiss_tick: u64,
    exiting: bool,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn restore_target_focus_from_tray() {
    TRAY_STATE.with(|c| {
        if let Some(s) = c.borrow().as_ref() {
            s.focus_manager.restore_target_focus();
        }
    });
}

fn schedule_idle_trim(hwnd: HWND, fast_delay_ms: u32) {
    unsafe {
        let _ = SetTimer(hwnd, TIMER_IDLE_TRIM, fast_delay_ms, None);
        if fast_delay_ms < 2500 {
            let _ = SetTimer(hwnd, TIMER_IDLE_TRIM_SETTLE, 2500, None);
        }
    }
}

pub fn run_daemon() -> i32 {
    crate::lazy_win::enable_per_monitor_dpi_awareness();
    logging::init("daemon");
    crate::setup::ensure_uninstall_registration();
    crate::setup::migrate_legacy_start_menu_shortcut();

    let cfg = config::load_or_create();

    let mailbox = UiMailbox::new();
    let (lifecycle, coord_jh) = LifecycleHandle::spawn(cfg.clone(), std::sync::Arc::clone(&mailbox));

    let icons = IconSet::create();
    let focus_manager = FocusManager::install();

    let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let class_name = to_wide("KerkenezSpeech_Daemon_Wnd");
    let win_title = to_wide("KerkenezSpeech");

    let wnd_class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: HINSTANCE(hinstance.0),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };

    unsafe {
        RegisterClassExW(&wnd_class);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(win_title.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            HINSTANCE(hinstance.0),
            None,
        )
    }
    .unwrap_or_default();

    if hwnd.is_invalid() || hwnd.0.is_null() {
        log_warn!("Failed to create daemon message window");
        lifecycle.shutdown_and_wait();
        let _ = coord_jh.join();
        return 1;
    }

    let wm_taskbar_created =
        unsafe { RegisterWindowMessageW(PCWSTR(to_wide("TaskbarCreated").as_ptr())) };

    let hwnd_raw = hwnd.0 as isize;
    mailbox.set_notifier(move || unsafe {
        let _ = PostMessageW(
            HWND(hwnd_raw as *mut _),
            WM_APP_UI_UPDATE,
            WPARAM(0),
            LPARAM(0),
        );
    });
    let ipc_server = IpcServer::start(lifecycle.clone(), move || unsafe {
        let _ = PostMessageW(
            HWND(hwnd_raw as *mut _),
            WM_APP_IDLE_TRIM,
            WPARAM(0),
            LPARAM(0),
        );
    });

    let reg = hotkey::register_with_fallback(hwnd, HOTKEY_ID, &cfg.global_hotkey);
    if reg.fell_back {
        log_warn!(
            "Configured hotkey '{}' unavailable ({}); fell back to '{}'",
            reg.requested,
            reg.error.as_deref().unwrap_or("conflict"),
            reg.active.as_deref().unwrap_or("none")
        );
    } else if let Some(ref active) = reg.active {
        log_info!("Registered global hotkey '{}'", active);
    } else {
        log_warn!(
            "Failed to register any global hotkey: {}",
            reg.error.as_deref().unwrap_or("unknown")
        );
    }

    let initial_snap = lifecycle.snapshot().unwrap_or(DaemonSnapshot {
        version: config::CURRENT_VERSION.to_string(),
        state: EngineState::Unloaded,
        model_id: cfg.model_id.clone(),
        model_name: cfg.model_name.clone(),
        language: cfg.language_code.clone(),
        typing_mode: cfg.typing_mode.as_str().to_string(),
        open_mic_mode: cfg.open_mic_mode,
        hotkey: cfg.global_hotkey.clone(),
        hotkey_active: reg.active.clone(),
        hotkey_error: reg.error.clone(),
        ram_cache_seconds: cfg.ram_cache_seconds,
        standby_remaining_seconds: None,
        worker_pid: None,
        daemon_pid: std::process::id(),
        private_mb: 0.0,
    });

    let initial_balloon = if reg.fell_back {
        Some((
            "Hotkey Conflict Detected".to_string(),
            format!(
                "'{}' is reserved by Windows. Using '{}' instead.",
                reg.requested,
                reg.active.as_deref().unwrap_or("none")
            ),
            true,
        ))
    } else if reg.active.is_none() {
        Some((
            "Hotkey Unavailable".to_string(),
            reg.error
                .clone()
                .unwrap_or_else(|| "Could not register global hotkey".to_string()),
            true,
        ))
    } else {
        None
    };

    lifecycle.set_hotkey_status(reg);

    TRAY_STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayState {
            hwnd,
            wm_taskbar_created,
            icons,
            focus_manager,
            lifecycle: lifecycle.clone(),
            mailbox: std::sync::Arc::clone(&mailbox),
            last_snapshot: initial_snap,
            last_popup_dismiss_tick: 0,
            exiting: false,
        });
    });

    add_tray_icon_from_state();
    if let Some((t, b, is_err)) = initial_balloon {
        show_balloon(hwnd, &t, &b, is_err);
    }

    // One-shot trim after startup initialization settles (zero periodic timers!)
    schedule_idle_trim(hwnd, 750);

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    TrayPopup::dismiss();
    remove_tray_icon(hwnd);
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
    }
    TRAY_STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });

    ipc_server.stop();
    lifecycle.shutdown_and_wait();
    let _ = coord_jh.join();
    log_info!("KerkenezSpeech daemon exited cleanly");
    0
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = TRAY_STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.wm_taskbar_created)
            .unwrap_or(0)
    });

    if taskbar_msg != 0 && msg == taskbar_msg {
        log_info!("Explorer TaskbarCreated received; restoring tray icon");
        add_tray_icon_from_state();
        return LRESULT(0);
    }

    match msg {
        WM_TRAYICON => {
            let mouse_msg = (lparam.0 as u32) & 0xFFFF;
            if mouse_msg == WM_LBUTTONUP {
                if TrayPopup::is_open() {
                    TrayPopup::dismiss();
                }
                TRAY_STATE.with(|c| {
                    if let Some(s) = c.borrow().as_ref() {
                        s.focus_manager.capture_target_window();
                        s.focus_manager.restore_target_focus();
                        s.lifecycle.toggle();
                    }
                });
            } else if mouse_msg == WM_RBUTTONUP {
                toggle_custom_popup(hwnd);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            TRAY_STATE.with(|c| {
                if let Some(s) = c.borrow().as_ref() {
                    s.lifecycle.toggle();
                }
            });
            LRESULT(0)
        }
        WM_APP_UI_UPDATE => {
            process_ui_notifications(hwnd);
            LRESULT(0)
        }
        WM_APP_POPUP_DISMISSED => {
            TRAY_STATE.with(|c| {
                if let Some(s) = c.borrow_mut().as_mut() {
                    s.last_popup_dismiss_tick = unsafe { GetTickCount64() };
                }
            });
            schedule_idle_trim(hwnd, 250);
            LRESULT(0)
        }
        WM_APP_IDLE_TRIM => {
            schedule_idle_trim(hwnd, 250);
            LRESULT(0)
        }
        crate::setup::WM_APP_DOWNLOAD_PROGRESS => {
            if TrayPopup::is_open() {
                TrayPopup::refresh_download();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_IDLE_TRIM || wparam.0 == TIMER_IDLE_TRIM_SETTLE {
                unsafe {
                    let _ = KillTimer(hwnd, wparam.0);
                }
                let can_trim = !TrayPopup::is_open()
                    && TRAY_STATE.with(|c| {
                        c.borrow()
                            .as_ref()
                            .map(|s| {
                                !matches!(
                                    s.last_snapshot.state,
                                    EngineState::ActiveListening | EngineState::Loading
                                )
                            })
                            .unwrap_or(false)
                    });
                if can_trim {
                    win_util::trim_working_set();
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if TrayPopup::is_open() {
                TrayPopup::refresh_theme();
            } else {
                schedule_idle_trim(hwnd, 500);
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wparam.0 as u32 == PBT_APMSUSPEND {
                TRAY_STATE.with(|c| {
                    if let Some(s) = c.borrow().as_ref() {
                        s.lifecycle.power_suspend();
                    }
                });
            }
            LRESULT(1)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                request_exit(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            TrayPopup::dismiss();
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn toggle_custom_popup(hwnd: HWND) {
    if TrayPopup::is_open() {
        TrayPopup::dismiss();
        return;
    }

    let now = unsafe { GetTickCount64() };
    let recently_dismissed = TRAY_STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| now.saturating_sub(s.last_popup_dismiss_tick) <= 220)
            .unwrap_or(false)
    });
    if recently_dismissed {
        return;
    }

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }

    let info = TRAY_STATE.with(|c| {
        let b = c.borrow();
        let s = b.as_ref()?;
        s.focus_manager.capture_target_window();
        let snap = s
            .lifecycle
            .snapshot()
            .unwrap_or_else(|| s.last_snapshot.clone());
        Some((snap, s.lifecycle.clone()))
    });

    if let Some((snap, lifecycle)) = info {
        let cfg = config::load_or_create();
        TrayPopup::open(
            hwnd,
            pt.x,
            pt.y,
            snap,
            cfg,
            lifecycle,
            restore_target_focus_from_tray,
        );
    }
}

fn process_ui_notifications(hwnd: HWND) {
    let items = TRAY_STATE.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.mailbox.drain())
            .unwrap_or_default()
    });

    for item in items {
        match item {
            UiNotification::StateChanged { state, snapshot } => {
                TRAY_STATE.with(|c| {
                    if let Some(s) = c.borrow_mut().as_mut() {
                        s.last_snapshot = snapshot.clone();
                        let icon = s.icons.for_state(state);
                        let tip = build_tooltip(&snapshot);
                        update_tray_icon(s.hwnd, icon, &tip);
                        if state == EngineState::Unloaded {
                            s.icons.release_transient_icons();
                        }
                    }
                });
                if TrayPopup::is_open() {
                    TrayPopup::refresh_state(snapshot, config::load_or_create());
                } else if state == EngineState::Unloaded {
                    schedule_idle_trim(hwnd, 300);
                }
            }
            UiNotification::Balloon {
                title,
                body,
                is_error,
            } => {
                show_balloon(hwnd, &title, &body, is_error);
                if !TrayPopup::is_open() {
                    schedule_idle_trim(hwnd, 2500);
                }
            }
            UiNotification::ReloadHotkey(spec) => {
                let reg = hotkey::register_with_fallback(hwnd, HOTKEY_ID, &spec);
                if reg.fell_back {
                    show_balloon(
                        hwnd,
                        "Hotkey Conflict",
                        &format!(
                            "'{}' failed; using '{}' instead.",
                            reg.requested,
                            reg.active.as_deref().unwrap_or("none")
                        ),
                        true,
                    );
                } else if reg.active.is_none() {
                    show_balloon(
                        hwnd,
                        "Hotkey Unavailable",
                        reg.error.as_deref().unwrap_or("Failed to register hotkey"),
                        true,
                    );
                }
                TRAY_STATE.with(|c| {
                    if let Some(s) = c.borrow().as_ref() {
                        s.lifecycle.set_hotkey_status(reg);
                    }
                });
            }
            UiNotification::QuitDaemon => {
                request_exit(hwnd);
            }
        }
    }
}

fn request_exit(hwnd: HWND) {
    let already = TRAY_STATE.with(|c| {
        if let Some(s) = c.borrow_mut().as_mut() {
            if s.exiting {
                return true;
            }
            s.exiting = true;
        }
        false
    });
    if !already {
        TrayPopup::dismiss();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn add_tray_icon_from_state() {
    TRAY_STATE.with(|c| {
        if let Some(s) = c.borrow_mut().as_mut() {
            let icon = s.icons.for_state(s.last_snapshot.state);
            let tip = build_tooltip(&s.last_snapshot);
            let mut nid = make_nid(s.hwnd, NIF_MESSAGE | NIF_ICON | NIF_TIP);
            nid.uCallbackMessage = WM_TRAYICON;
            nid.hIcon = icon;
            copy_wide_fixed(&mut nid.szTip, &tip);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_ADD, &nid);
            }
        }
    });
}

fn update_tray_icon(hwnd: HWND, icon: windows::Win32::UI::WindowsAndMessaging::HICON, tip: &str) {
    let mut nid = make_nid(hwnd, NIF_ICON | NIF_TIP);
    nid.hIcon = icon;
    copy_wide_fixed(&mut nid.szTip, tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = make_nid(hwnd, windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(0));
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_balloon(hwnd: HWND, title: &str, body: &str, is_error: bool) {
    let mut nid = make_nid(hwnd, NIF_INFO);
    nid.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };
    copy_wide_fixed(&mut nid.szInfoTitle, title);
    copy_wide_fixed(&mut nid.szInfo, body);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn make_nid(
    hwnd: HWND,
    flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS,
) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: flags,
        ..Default::default()
    }
}

fn copy_wide_fixed(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max = dst.len().saturating_sub(1);
    for (i, u) in text.encode_utf16().take(max).enumerate() {
        dst[i] = u;
    }
}

fn build_tooltip(snap: &DaemonSnapshot) -> String {
    let lang = languages::find_by_code(&snap.language).short_display();
    let hk = snap.hotkey_active.as_deref().unwrap_or("No hotkey");
    match snap.state {
        EngineState::ActiveListening => {
            format!("KerkenezSpeech: Listening [{lang}]\nClick or {hk} to stop")
        }
        EngineState::ReadyCached => {
            if snap.ram_cache_seconds == -1 {
                format!("KerkenezSpeech: Ready in RAM (Infinite)\nClick or {hk} to start")
            } else {
                let rem = snap
                    .standby_remaining_seconds
                    .unwrap_or(snap.ram_cache_seconds);
                format!("KerkenezSpeech: Ready in RAM ({rem}s)\nClick or {hk} to start")
            }
        }
        EngineState::Loading => "KerkenezSpeech: Loading ASR Model...".to_string(),
        EngineState::Unloaded => {
            format!("KerkenezSpeech: Idle (RAM free)\nClick or {hk} to start")
        }
    }
}
