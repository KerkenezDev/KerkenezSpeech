use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GW_HWNDNEXT, GWL_EXSTYLE, GetClassNameW,
    GetForegroundWindow, GetTopWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, SetForegroundWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WM_NULL,
};

use crate::lazy_win;
use crate::win_util::from_wide_slice;

static LAST_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static OWN_PID: AtomicU32 = AtomicU32::new(0);

pub struct FocusManager;

impl FocusManager {
    pub fn install() -> Self {
        let pid = unsafe { GetCurrentProcessId() };
        OWN_PID.store(pid, Ordering::Relaxed);
        Self
    }

    pub fn capture_target_window(&self) {
        let raw = find_last_target_window().map(|h| h.0 as isize).unwrap_or(0);
        LAST_TARGET_HWND.store(raw, Ordering::Release);
    }

    pub fn restore_target_focus(&self) {
        let raw = LAST_TARGET_HWND.swap(0, Ordering::AcqRel);
        let target = if raw != 0 {
            let candidate = HWND(raw as *mut _);
            if is_valid_target_window(candidate) {
                Some(candidate)
            } else {
                find_last_target_window()
            }
        } else {
            find_last_target_window()
        };
        let Some(target) = target else {
            return;
        };

        unsafe {
            if GetForegroundWindow() == target {
                return;
            }

            // Probe responsiveness without blocking if target is hung
            let mut result: usize = 0;
            let responsive = SendMessageTimeoutW(
                target,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                50,
                Some(&mut result),
            );
            if responsive.0 == 0 {
                return;
            }

            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetForegroundWindow(target);

            let deadline = Instant::now() + Duration::from_millis(40);
            while Instant::now() < deadline {
                if GetForegroundWindow() == target {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn find_last_target_window() -> Option<HWND> {
    let mut cur = unsafe { GetTopWindow(None).ok()? };
    for _ in 0..512 {
        if cur.0.is_null() {
            break;
        }
        let candidate = cur;
        cur = unsafe { GetWindow(cur, GW_HWNDNEXT).unwrap_or_default() };

        unsafe {
            if !IsWindowVisible(candidate).as_bool() || IsIconic(candidate).as_bool() {
                continue;
            }
            let ex_style = GetWindowLongW(candidate, GWL_EXSTYLE) as u32;
            if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
                continue;
            }
            let mut rc = RECT::default();
            if GetWindowRect(candidate, &mut rc).is_err()
                || rc.right <= rc.left
                || rc.bottom <= rc.top
            {
                continue;
            }
        }
        if lazy_win::is_window_cloaked(candidate) {
            continue;
        }
        if is_valid_target_window(candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn is_valid_target_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == OWN_PID.load(Ordering::Relaxed) {
            return false;
        }

        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            return false;
        }
        let class_name = from_wide_slice(&buf[..len as usize]);
        !matches!(
            class_name.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TaskListThumbnailWnd"
                | "Windows.UI.Core.CoreWindow"
                | "Progman"
                | "WorkerW"
        )
    }
}
