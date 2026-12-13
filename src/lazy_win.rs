#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::{GUID, Interface, PCSTR, PCWSTR};

use crate::win_util::to_wide;

fn load_proc(module_name: &str, already_loaded: bool, sym: &core::ffi::CStr) -> Option<*const c_void> {
    unsafe {
        let wmod = to_wide(module_name);
        let hmod: HMODULE = if already_loaded {
            GetModuleHandleW(PCWSTR(wmod.as_ptr())).ok()?
        } else {
            LoadLibraryW(PCWSTR(wmod.as_ptr())).ok()?
        };
        GetProcAddress(hmod, PCSTR(sym.as_ptr() as *const u8)).map(|p| p as *const c_void)
    }
}

// ============================================================================
// Kernel32 Memory & Working Set helpers (zero psapi.dll static import)
// ============================================================================

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

type FnEmptyWorkingSet = unsafe extern "system" fn(*mut c_void) -> i32;
type FnGetProcessMemoryInfo =
    unsafe extern "system" fn(*mut c_void, *mut ProcessMemoryCountersEx, u32) -> i32;
type FnSetProcessWorkingSetSize = unsafe extern "system" fn(*mut c_void, usize, usize) -> i32;
type FnGetProcessHeap = unsafe extern "system" fn() -> *mut c_void;
type FnHeapCompact = unsafe extern "system" fn(*mut c_void, u32) -> usize;

pub fn trim_working_set() {
    static FN_GET_HEAP: OnceLock<Option<FnGetProcessHeap>> = OnceLock::new();
    static FN_HEAP_COMPACT: OnceLock<Option<FnHeapCompact>> = OnceLock::new();
    static FN_EMPTY: OnceLock<Option<FnEmptyWorkingSet>> = OnceLock::new();
    static FN_SET_WS: OnceLock<Option<FnSetProcessWorkingSetSize>> = OnceLock::new();

    let get_heap = *FN_GET_HEAP.get_or_init(|| {
        load_proc("kernel32.dll", true, c"GetProcessHeap")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    });
    let heap_compact = *FN_HEAP_COMPACT.get_or_init(|| {
        load_proc("kernel32.dll", true, c"HeapCompact")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    });
    if let (Some(gh), Some(hc)) = (get_heap, heap_compact) {
        unsafe {
            let heap = gh();
            if !heap.is_null() {
                let _ = hc(heap, 0);
            }
        }
    }

    let hproc = unsafe { GetCurrentProcess().0 };

    let set_ws = *FN_SET_WS.get_or_init(|| {
        load_proc("kernel32.dll", true, c"SetProcessWorkingSetSize")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    });
    if let Some(f) = set_ws {
        unsafe {
            let _ = f(hproc, usize::MAX, usize::MAX);
        }
    }

    let empty_ws = *FN_EMPTY.get_or_init(|| {
        load_proc("kernel32.dll", true, c"K32EmptyWorkingSet")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    });
    if let Some(f) = empty_ws {
        unsafe {
            let _ = f(hproc);
        }
    }
}

pub fn query_private_mb() -> f64 {
    static FN_MEM: OnceLock<Option<FnGetProcessMemoryInfo>> = OnceLock::new();
    let f = *FN_MEM.get_or_init(|| {
        load_proc("kernel32.dll", true, c"K32GetProcessMemoryInfo")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    });

    if let Some(get_info) = f {
        let mut pmc = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            ..Default::default()
        };
        let hproc = unsafe { GetCurrentProcess().0 };
        let ok = unsafe { get_info(hproc, &mut pmc, pmc.cb) };
        if ok != 0 {
            return pmc.private_usage as f64 / (1024.0 * 1024.0);
        }
    }
    0.0
}

// ============================================================================
// Lazy Per-Monitor DPI Awareness V2 (user32.dll)
// ============================================================================

type FnSetProcessDpiAwarenessContext = unsafe extern "system" fn(*mut c_void) -> i32;
type FnSetProcessDPIAware = unsafe extern "system" fn() -> i32;

pub fn enable_per_monitor_dpi_awareness() {
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
    const PER_MONITOR_AWARE_V2: isize = -4;

    if let Some(p) = load_proc("user32.dll", false, c"SetProcessDpiAwarenessContext") {
        let f: FnSetProcessDpiAwarenessContext = unsafe { std::mem::transmute_copy(&p) };
        if unsafe { f(PER_MONITOR_AWARE_V2 as *mut c_void) } != 0 {
            return;
        }
    }

    if let Some(p) = load_proc("user32.dll", false, c"SetProcessDPIAware") {
        let f: FnSetProcessDPIAware = unsafe { std::mem::transmute_copy(&p) };
        unsafe {
            let _ = f();
        }
    }
}

// ============================================================================
// Lazy COM (ole32.dll + propsys.dll)
// ============================================================================

type FnCoInitializeEx = unsafe extern "system" fn(*const c_void, u32) -> i32;
type FnCoUninitialize = unsafe extern "system" fn();
type FnCoCreateInstance =
    unsafe extern "system" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> i32;
type FnCoTaskMemFree = unsafe extern "system" fn(*const c_void);
type FnPropVariantClear = unsafe extern "system" fn(*mut c_void) -> i32;
type FnPropVariantToStringAlloc = unsafe extern "system" fn(*const c_void, *mut *mut u16) -> i32;

struct Ole32Api {
    co_initialize_ex: FnCoInitializeEx,
    co_uninitialize: FnCoUninitialize,
    co_create_instance: FnCoCreateInstance,
    co_task_mem_free: FnCoTaskMemFree,
    prop_variant_clear: FnPropVariantClear,
}

fn ole32() -> Result<&'static Ole32Api, String> {
    static OLE32: OnceLock<Result<Ole32Api, String>> = OnceLock::new();
    OLE32
        .get_or_init(|| unsafe {
            let ci = load_proc("ole32.dll", false, c"CoInitializeEx")
                .ok_or("Missing CoInitializeEx")?;
            let cu = load_proc("ole32.dll", false, c"CoUninitialize")
                .ok_or("Missing CoUninitialize")?;
            let cc = load_proc("ole32.dll", false, c"CoCreateInstance")
                .ok_or("Missing CoCreateInstance")?;
            let tf = load_proc("ole32.dll", false, c"CoTaskMemFree")
                .ok_or("Missing CoTaskMemFree")?;
            let pc = load_proc("ole32.dll", false, c"PropVariantClear")
                .ok_or("Missing PropVariantClear")?;
            Ok(Ole32Api {
                co_initialize_ex: std::mem::transmute_copy(&ci),
                co_uninitialize: std::mem::transmute_copy(&cu),
                co_create_instance: std::mem::transmute_copy(&cc),
                co_task_mem_free: std::mem::transmute_copy(&tf),
                prop_variant_clear: std::mem::transmute_copy(&pc),
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn co_initialize_ex(coinit: u32) -> Result<(), String> {
    let api = ole32()?;
    let hr = unsafe { (api.co_initialize_ex)(std::ptr::null(), coinit) };
    if hr < 0 {
        return Err(format!("CoInitializeEx failed: 0x{:08X}", hr as u32));
    }
    Ok(())
}

pub fn co_uninitialize() {
    if let Ok(api) = ole32() {
        unsafe { (api.co_uninitialize)() };
    }
}

pub fn co_create_instance<T: Interface>(clsid: &GUID, clsctx: u32) -> Result<T, String> {
    let api = ole32()?;
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        (api.co_create_instance)(clsid, std::ptr::null_mut(), clsctx, &T::IID, &mut ptr)
    };
    if hr < 0 || ptr.is_null() {
        return Err(format!("CoCreateInstance failed: 0x{:08X}", hr as u32));
    }
    Ok(unsafe { T::from_raw(ptr) })
}

pub unsafe fn co_task_mem_free(ptr: *const c_void) {
    if !ptr.is_null()
        && let Ok(api) = ole32()
    {
        unsafe { (api.co_task_mem_free)(ptr) };
    }
}

pub unsafe fn prop_variant_clear(pv: *mut c_void) {
    if !pv.is_null()
        && let Ok(api) = ole32()
    {
        unsafe {
            let _ = (api.prop_variant_clear)(pv);
        }
    }
}

pub unsafe fn prop_variant_to_string_alloc(pv: *const c_void) -> Option<*mut u16> {
    static FN_PV: OnceLock<Option<FnPropVariantToStringAlloc>> = OnceLock::new();
    let f = *FN_PV.get_or_init(|| {
        load_proc("propsys.dll", false, c"PropVariantToStringAlloc")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    });
    let func = f?;
    let mut out: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { func(pv, &mut out) };
    if hr >= 0 && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

// ============================================================================
// Lazy DWM (dwmapi.dll) — loaded only when the custom frosted popup opens
// ============================================================================

#[repr(C)]
struct Margins {
    cx_left_width: i32,
    cx_right_width: i32,
    cy_top_height: i32,
    cy_bottom_height: i32,
}

type FnDwmSetWindowAttribute =
    unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
type FnDwmGetWindowAttribute =
    unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> i32;
type FnDwmExtendFrameIntoClientArea = unsafe extern "system" fn(HWND, *const Margins) -> i32;

pub fn is_window_cloaked(hwnd: HWND) -> bool {
    static FN_GET_ATTR: OnceLock<Option<FnDwmGetWindowAttribute>> = OnceLock::new();
    let Some(get_attr) = *FN_GET_ATTR.get_or_init(|| {
        load_proc("dwmapi.dll", false, c"DwmGetWindowAttribute")
            .map(|p| unsafe { std::mem::transmute_copy(&p) })
    }) else {
        return false;
    };
    const DWMWA_CLOAKED: u32 = 14;
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        get_attr(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    hr == 0 && cloaked != 0
}

struct DwmApi {
    set_attr: FnDwmSetWindowAttribute,
    extend_frame: FnDwmExtendFrameIntoClientArea,
}

fn dwmapi() -> Option<&'static DwmApi> {
    static DWM: OnceLock<Option<DwmApi>> = OnceLock::new();
    DWM.get_or_init(|| unsafe {
        let sa = load_proc("dwmapi.dll", false, c"DwmSetWindowAttribute")?;
        let ef = load_proc("dwmapi.dll", false, c"DwmExtendFrameIntoClientArea")?;
        Some(DwmApi {
            set_attr: std::mem::transmute_copy(&sa),
            extend_frame: std::mem::transmute_copy(&ef),
        })
    })
    .as_ref()
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type FnSetWindowCompositionAttribute =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;

/// Applies rounded corners, dark/light immersive mode, subtle border, and Windhawk-style
/// TintedGlass Acrylic (`SetWindowCompositionAttribute(ACCENT_ENABLE_ACRYLICBLURBEHIND)`).
/// Falls back to `DWMWA_SYSTEMBACKDROP_TYPE` if `SetWindowCompositionAttribute` is unavailable.
pub fn apply_frosted_frame(
    hwnd: HWND,
    is_light: bool,
    enable_transparency: bool,
    gradient_abgr: u32,
    border_colorref: u32,
) -> bool {
    let Some(api) = dwmapi() else {
        return false;
    };

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    const DWMWCP_ROUND: i32 = 2;
    const DWMSBT_TRANSIENTWINDOW: i32 = 3;
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

    let dark: i32 = if is_light { 0 } else { 1 };
    let round: i32 = DWMWCP_ROUND;

    unsafe {
        let _ = (api.set_attr)(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = (api.set_attr)(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &round as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = (api.set_attr)(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_colorref as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    if !enable_transparency {
        return false;
    }

    let margins = Margins {
        cx_left_width: -1,
        cx_right_width: -1,
        cy_top_height: -1,
        cy_bottom_height: -1,
    };
    let hr_ext = unsafe { (api.extend_frame)(hwnd, &margins) };

    if let Some(p_swca) = load_proc("user32.dll", false, c"SetWindowCompositionAttribute") {
        let swca: FnSetWindowCompositionAttribute = unsafe { std::mem::transmute_copy(&p_swca) };
        let mut policy = AccentPolicy {
            accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
            accent_flags: 0,
            gradient_color: gradient_abgr,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            pv_data: &mut policy as *mut AccentPolicy as *mut c_void,
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        if unsafe { swca(hwnd, &mut data) } != 0 {
            return true;
        }
    }

    let backdrop: i32 = DWMSBT_TRANSIENTWINDOW;
    unsafe {
        let hr_bd = (api.set_attr)(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
        hr_ext >= 0 && hr_bd >= 0
    }
}

// ============================================================================
// Lazy WinHTTP (winhttp.dll) — loaded only for download-model / --install
// ============================================================================

#[repr(C)]
#[derive(Default)]
pub struct UrlComponentsW {
    pub dwStructSize: u32,
    pub lpszScheme: *mut u16,
    pub dwSchemeLength: u32,
    pub nScheme: i32,
    pub lpszHostName: *mut u16,
    pub dwHostNameLength: u32,
    pub nPort: u16,
    pub lpszUserName: *mut u16,
    pub dwUserNameLength: u32,
    pub lpszPassword: *mut u16,
    pub dwPasswordLength: u32,
    pub lpszUrlPath: *mut u16,
    pub dwUrlPathLength: u32,
    pub lpszExtraInfo: *mut u16,
    pub dwExtraInfoLength: u32,
}

pub const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
pub const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
pub const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
pub const WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS: u32 = 2;
pub const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
pub const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
pub const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

pub struct WinHttpApi {
    pub crack_url: unsafe extern "system" fn(*const u16, u32, u32, *mut UrlComponentsW) -> i32,
    pub open: unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> *mut c_void,
    pub set_option: unsafe extern "system" fn(*mut c_void, u32, *const c_void, u32) -> i32,
    pub connect: unsafe extern "system" fn(*mut c_void, *const u16, u16, u32) -> *mut c_void,
    pub open_request: unsafe extern "system" fn(
        *mut c_void,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        *const *const u16,
        u32,
    ) -> *mut c_void,
    pub send_request:
        unsafe extern "system" fn(*mut c_void, *const u16, u32, *const c_void, u32, u32, usize) -> i32,
    pub receive_response: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub query_headers:
        unsafe extern "system" fn(*mut c_void, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32,
    pub query_data_available: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    pub read_data: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut u32) -> i32,
    pub close_handle: unsafe extern "system" fn(*mut c_void) -> i32,
}

pub fn winhttp() -> Result<&'static WinHttpApi, String> {
    static WH: OnceLock<Result<WinHttpApi, String>> = OnceLock::new();
    WH.get_or_init(|| unsafe {
        let f = |s: &core::ffi::CStr| {
            load_proc("winhttp.dll", false, s)
                .ok_or_else(|| format!("Missing {} in winhttp.dll", s.to_string_lossy()))
        };
        Ok(WinHttpApi {
            crack_url: std::mem::transmute_copy(&f(c"WinHttpCrackUrl")?),
            open: std::mem::transmute_copy(&f(c"WinHttpOpen")?),
            set_option: std::mem::transmute_copy(&f(c"WinHttpSetOption")?),
            connect: std::mem::transmute_copy(&f(c"WinHttpConnect")?),
            open_request: std::mem::transmute_copy(&f(c"WinHttpOpenRequest")?),
            send_request: std::mem::transmute_copy(&f(c"WinHttpSendRequest")?),
            receive_response: std::mem::transmute_copy(&f(c"WinHttpReceiveResponse")?),
            query_headers: std::mem::transmute_copy(&f(c"WinHttpQueryHeaders")?),
            query_data_available: std::mem::transmute_copy(&f(c"WinHttpQueryDataAvailable")?),
            read_data: std::mem::transmute_copy(&f(c"WinHttpReadData")?),
            close_handle: std::mem::transmute_copy(&f(c"WinHttpCloseHandle")?),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}
