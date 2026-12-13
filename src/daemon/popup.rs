use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::null_mut;
use std::sync::OnceLock;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FW_MEDIUM, FW_NORMAL,
    FW_SEMIBOLD, GetDC, GetMonitorInfoW, HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, IDC_ARROW, IDC_HAND, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, WA_INACTIVE, WM_ACTIVATE, WM_APP,
    WM_CAPTURECHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::{PCSTR, PCWSTR};

use crate::audio::{AudioDeviceItem, wasapi};
use crate::config::{self, AVAILABLE_MODELS, AppConfig, TypingMode};
use crate::daemon::lifecycle::{DaemonSnapshot, EngineState, LifecycleHandle};
use crate::daemon::popup_layout::{
    self, ExpandedSection, HitKind, PopupLayout, TrayRect, compute_popup_bounds, scale_dip,
};
use crate::daemon::theme::{self, PopupTheme, Rgba8};
use crate::hotkey::HOTKEY_PRESETS;
use crate::languages::{self, SupportedLanguage};
use crate::lazy_win;
use crate::logging;
use crate::setup::{self, ModelDownloadStatus};
use crate::win_util::to_wide;

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_ANIM: usize = 2;
const ANIM_INTERVAL_MS: u32 = 16;
const ANIM_DURATION_MS: f32 = 170.0;
const ANIM_SWITCH_MS: f32 = 115.0;
const TEXT_SUPERSAMPLE: i32 = 2;

pub const WM_APP_POPUP_DISMISSED: u32 = WM_APP + 21;

struct Fonts {
    dpi: i32,
    title: HFONT,
    body: HFONT,
    small: HFONT,
    micro: HFONT,
    icon_md: HFONT,
    icon_sm: HFONT,
}

impl Fonts {
    fn create(dpi: i32) -> Self {
        // 2x supersampled font height for DirectWrite-grade smoothness after 2x2 box downsampling
        let s2 = |dip: f32| -> i32 {
            -((dip * (dpi.max(96) as f32) / 96.0 * (TEXT_SUPERSAMPLE as f32))
                .round()
                .max(14.0) as i32)
        };
        let ui_face = resolve_ui_font_name();
        let icon_face = resolve_icon_font_name();
        Self {
            dpi,
            title: make_font(ui_face, s2(13.0), FW_SEMIBOLD.0 as i32),
            body: make_font(ui_face, s2(12.0), FW_NORMAL.0 as i32),
            small: make_font(ui_face, s2(11.0), FW_NORMAL.0 as i32),
            micro: make_font(ui_face, s2(10.0), FW_MEDIUM.0 as i32),
            icon_md: make_font(icon_face, s2(13.0), FW_NORMAL.0 as i32),
            icon_sm: make_font(icon_face, s2(11.0), FW_NORMAL.0 as i32),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [
            self.title,
            self.body,
            self.small,
            self.micro,
            self.icon_md,
            self.icon_sm,
        ] {
            if !f.is_invalid() && !f.0.is_null() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let wface = to_wide(face);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(wface.as_ptr()),
        )
    }
}

fn resolve_ui_font_name() -> &'static str {
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    if windir.join("Fonts").join("SegUIVar.ttf").is_file() {
        "Segoe UI Variable Text"
    } else {
        "Segoe UI"
    }
}

fn resolve_icon_font_name() -> &'static str {
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    if windir.join("Fonts").join("SegoeIcons.ttf").is_file() {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    }
}

struct DibSurface {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(ref_dc: HDC, width: i32, height: i32) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let dc = CreateCompatibleDC(ref_dc);
            if dc.is_invalid() {
                return None;
            }
            let mut bits_ptr: *mut core::ffi::c_void = null_mut();
            let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bmp.is_invalid() || bits_ptr.is_null() {
                let _ = DeleteDC(dc);
                return None;
            }
            let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
            Some(Self {
                dc,
                bmp,
                old_bmp,
                bits: bits_ptr as *mut u32,
                width: w,
                height: h,
            })
        }
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize) }
    }

    fn pixels(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.width * self.height) as usize) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old_bmp.is_invalid() && !self.old_bmp.0.is_null() {
                let _ = SelectObject(self.dc, self.old_bmp);
            }
            if !self.bmp.is_invalid() && !self.bmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
            if !self.dc.is_invalid() && !self.dc.0.is_null() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

/// Premultiplied BGRA software renderer + 2x supersampled GDI text compositor (zero gdiplus.dll).
struct FrostedCanvas {
    main: DibSurface,
    text_scratch: DibSurface,
    clip_rect: Option<TrayRect>,
}

impl FrostedCanvas {
    fn new(ref_dc: HDC, width: i32, height: i32) -> Option<Self> {
        let main = DibSurface::new(ref_dc, width, height)?;
        let scratch_w = (width * TEXT_SUPERSAMPLE).max(640);
        let scratch_h = 128;
        let text_scratch = DibSurface::new(ref_dc, scratch_w, scratch_h)?;
        Some(Self {
            main,
            text_scratch,
            clip_rect: None,
        })
    }

    fn resize_if_needed(&mut self, ref_dc: HDC, width: i32, height: i32) -> bool {
        if self.main.width != width || self.main.height != height {
            if let Some(new_main) = DibSurface::new(ref_dc, width, height) {
                self.main = new_main;
            } else {
                return false;
            }
        }
        let req_sw = (width * TEXT_SUPERSAMPLE).max(640);
        if self.text_scratch.width < req_sw {
            if let Some(new_scr) = DibSurface::new(ref_dc, req_sw, 128) {
                self.text_scratch = new_scr;
            }
        }
        true
    }

    #[inline]
    fn clip_bounds(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> (i32, i32, i32, i32) {
        let mut cx0 = x0.max(0);
        let mut cy0 = y0.max(0);
        let mut cx1 = x1.min(self.main.width);
        let mut cy1 = y1.min(self.main.height);
        if let Some(clip) = self.clip_rect {
            cx0 = cx0.max(clip.x);
            cy0 = cy0.max(clip.y);
            cx1 = cx1.min(clip.right());
            cy1 = cy1.min(clip.bottom());
        }
        (cx0, cy0, cx1, cy1)
    }

    fn clear_frosted(&mut self, bg: Rgba8, acrylic_active: bool) {
        let px = if acrylic_active {
            // Pure transparent so native Windhawk-style #80000000 Acrylic shows directly
            0x0000_0000
        } else {
            pack_premul(bg.r, bg.g, bg.b, 255)
        };
        self.main.pixels_mut().fill(px);
    }

    fn fill_rect(&mut self, rect: TrayRect, color: Rgba8) {
        if color.a == 0 {
            return;
        }
        let (x0, y0, x1, y1) = self.clip_bounds(rect.x, rect.y, rect.right(), rect.bottom());
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.main.width;
        let buf = self.main.pixels_mut();
        for y in y0..y1 {
            let row = (y * w) as usize;
            for x in x0..x1 {
                buf[row + x as usize] = blend_premul(buf[row + x as usize], color, 1.0);
            }
        }
    }

    fn fill_vertical_gradient(&mut self, rect: TrayRect, top: Rgba8, bottom: Rgba8) {
        let (x0, y0, x1, y1) = self.clip_bounds(rect.x, rect.y, rect.right(), rect.bottom());
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let h = rect.height.max(1) as f32;
        let w = self.main.width;
        let buf = self.main.pixels_mut();
        for y in y0..y1 {
            let t = ((y - rect.y) as f32 / h).clamp(0.0, 1.0);
            let c = top.lerp(bottom, t);
            if c.a == 0 {
                continue;
            }
            let row = (y * w) as usize;
            for x in x0..x1 {
                buf[row + x as usize] = blend_premul(buf[row + x as usize], c, 1.0);
            }
        }
    }

    fn fill_rounded_rect(&mut self, rect: TrayRect, radius: f32, color: Rgba8) {
        if rect.width <= 0 || rect.height <= 0 || color.a == 0 {
            return;
        }
        let (x0, y0, x1, y1) =
            self.clip_bounds(rect.x - 1, rect.y - 1, rect.right() + 1, rect.bottom() + 1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let hw = rect.width as f32 * 0.5;
        let hh = rect.height as f32 * 0.5;
        let cx = rect.x as f32 + hw;
        let cy = rect.y as f32 + hh;
        let r = radius.clamp(0.5, hw.min(hh));
        let bx = hw - r;
        let by = hh - r;

        let stride = self.main.width;
        let buf = self.main.pixels_mut();

        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            let row = (py * stride) as usize;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - bx;
                let ox = dx.max(0.0);
                let oy = dy.max(0.0);
                let sdf = (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov > 0.002 {
                    buf[row + px as usize] = blend_premul(buf[row + px as usize], color, cov);
                }
            }
        }
    }

    fn stroke_rounded_rect(&mut self, rect: TrayRect, radius: f32, stroke_w: f32, color: Rgba8) {
        if rect.width <= 0 || rect.height <= 0 || color.a == 0 {
            return;
        }
        let (x0, y0, x1, y1) =
            self.clip_bounds(rect.x - 1, rect.y - 1, rect.right() + 1, rect.bottom() + 1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let hw = rect.width as f32 * 0.5;
        let hh = rect.height as f32 * 0.5;
        let cx = rect.x as f32 + hw;
        let cy = rect.y as f32 + hh;
        let r = radius.clamp(0.5, hw.min(hh));
        let bx = hw - r;
        let by = hh - r;
        let half_s = stroke_w.max(0.5) * 0.5;

        let stride = self.main.width;
        let buf = self.main.pixels_mut();

        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            let row = (py * stride) as usize;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - bx;
                let ox = dx.max(0.0);
                let oy = dy.max(0.0);
                let sdf = (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (half_s + 0.5 - sdf.abs()).clamp(0.0, 1.0);
                if cov > 0.002 {
                    buf[row + px as usize] = blend_premul(buf[row + px as usize], color, cov);
                }
            }
        }
    }

    /// Center-weighted translucent glass pill: lightly translucent at edges, gently
    /// more opaque toward the horizontal middle, framed by a delicate 1px glass rim.
    #[allow(clippy::too_many_arguments)]
    fn fill_glass_pill(
        &mut self,
        rect: TrayRect,
        radius: f32,
        tint: Rgba8,
        edge_alpha: u8,
        center_alpha: u8,
        border_color: Rgba8,
        top_sheen: Rgba8,
    ) {
        if rect.width <= 0 || rect.height <= 0 {
            return;
        }
        let (x0, y0, x1, y1) =
            self.clip_bounds(rect.x - 1, rect.y - 1, rect.right() + 1, rect.bottom() + 1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let hw = rect.width as f32 * 0.5;
        let hh = rect.height as f32 * 0.5;
        let cx = rect.x as f32 + hw;
        let cy = rect.y as f32 + hh;
        let r = radius.clamp(0.5, hw.min(hh));
        let bx = hw - r;
        let by = hh - r;
        let w_f = rect.width.max(1) as f32;
        let h_f = rect.height.max(1) as f32;

        let stride = self.main.width;
        let buf = self.main.pixels_mut();

        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            let v = ((py as f32 + 0.5 - rect.y as f32) / h_f).clamp(0.0, 1.0);
            let vert_lift = (1.0 - v).powi(2) * 10.0;
            let row = (py * stride) as usize;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - bx;
                let ox = dx.max(0.0);
                let oy = dy.max(0.0);
                let sdf = (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov > 0.002 {
                    let u = ((px as f32 + 0.5 - rect.x as f32) / w_f).clamp(0.0, 1.0);
                    let bell = (1.0 - (2.0 * u - 1.0).powi(2)).clamp(0.0, 1.0);
                    let alpha = (edge_alpha as f32
                        + (center_alpha as f32 - edge_alpha as f32) * bell
                        + vert_lift)
                        .clamp(0.0, 255.0)
                        .round() as u8;
                    buf[row + px as usize] =
                        blend_premul(buf[row + px as usize], tint.with_alpha(alpha), cov);
                }
            }
        }

        self.stroke_rounded_rect(rect, radius, 1.0, border_color);
        if top_sheen.a > 0 && rect.width > 12 {
            let pad = (radius * 0.6).round() as i32;
            self.draw_hline(rect.x + pad, rect.right() - pad, rect.y + 1, top_sheen);
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba8) {
        if radius <= 0.0 || color.a == 0 {
            return;
        }
        let (x0, y0, x1, y1) = self.clip_bounds(
            (cx - radius - 1.0).floor() as i32,
            (cy - radius - 1.0).floor() as i32,
            (cx + radius + 1.0).ceil() as i32,
            (cy + radius + 1.0).ceil() as i32,
        );
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = self.main.width;
        let buf = self.main.pixels_mut();

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            let row = (py * stride) as usize;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.002 {
                    buf[row + px as usize] = blend_premul(buf[row + px as usize], color, cov);
                }
            }
        }
    }

    fn draw_hline(&mut self, x1: i32, x2: i32, y: i32, color: Rgba8) {
        if color.a == 0 {
            return;
        }
        let (sx, sy, ex, ey) = self.clip_bounds(x1, y, x2, y + 1);
        if sx >= ex || sy >= ey {
            return;
        }
        let row = (sy * self.main.width) as usize;
        let buf = self.main.pixels_mut();
        for x in sx..ex {
            buf[row + x as usize] = blend_premul(buf[row + x as usize], color, 1.0);
        }
    }

    fn draw_toggle_switch(&mut self, rect: TrayRect, checked: bool, theme: &PopupTheme) {
        let r = rect.height as f32 * 0.5;
        if checked {
            self.fill_glass_pill(
                rect,
                r,
                theme.glass_btn_tint,
                theme.glass_btn_hover_edge_alpha,
                theme.glass_btn_hover_center_alpha.saturating_add(40),
                theme.glass_btn_border,
                Rgba8::rgba(0, 0, 0, 0),
            );
        } else {
            self.fill_rounded_rect(rect, r, theme.switch_off_bg);
            self.stroke_rounded_rect(rect, r, 1.0, theme.switch_off_border);
        }
        let knob_r = (rect.height as f32 * 0.5) - 2.6;
        let knob_cx = if checked {
            rect.right() as f32 - r
        } else {
            rect.x as f32 + r
        };
        let knob_cy = rect.y as f32 + r;
        let knob_col = if checked {
            theme.text_primary
        } else {
            theme.switch_knob
        };
        self.fill_circle(knob_cx, knob_cy, knob_r, knob_col);
    }

    /// 2x supersampled GDI text rasterization + 2x2 box downsampling into premultiplied BGRA.
    fn draw_text(
        &mut self,
        text: &str,
        font: HFONT,
        color: Rgba8,
        rect: TrayRect,
        align_flags: u32,
    ) {
        if text.is_empty() || rect.width <= 0 || rect.height <= 0 || color.a == 0 {
            return;
        }
        let max_w = self.text_scratch.width / TEXT_SUPERSAMPLE;
        let max_h = self.text_scratch.height / TEXT_SUPERSAMPLE;
        let w = rect.width.min(max_w);
        let h = rect.height.min(max_h);
        if w <= 0 || h <= 0 {
            return;
        }

        let sw = w * TEXT_SUPERSAMPLE;
        let sh = h * TEXT_SUPERSAMPLE;
        let scr_stride = self.text_scratch.width;
        {
            let scr_buf = self.text_scratch.pixels_mut();
            for sy in 0..sh {
                let row = (sy * scr_stride) as usize;
                scr_buf[row..row + sw as usize].fill(0);
            }
        }

        let mut wtext: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: sw,
            bottom: sh,
        };

        unsafe {
            let prev = SelectObject(self.text_scratch.dc, HGDIOBJ(font.0));
            SetBkMode(self.text_scratch.dc, TRANSPARENT);
            SetTextColor(self.text_scratch.dc, COLORREF(0x00FF_FFFF));
            let flags = windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                align_flags | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_NOPREFIX.0,
            );
            DrawTextW(self.text_scratch.dc, &mut wtext, &mut rc, flags);
            let _ = SelectObject(self.text_scratch.dc, prev);
        }

        let (dx0, dy0, dx1, dy1) = self.clip_bounds(rect.x, rect.y, rect.x + w, rect.y + h);
        if dx0 >= dx1 || dy0 >= dy1 {
            return;
        }

        let dst_stride = self.main.width;
        let scr_pixels = self.text_scratch.pixels();
        let dst_pixels = self.main.pixels_mut();

        for dy in dy0..dy1 {
            let sy = dy - rect.y;
            let s_row0 = ((sy * 2) * scr_stride) as usize;
            let s_row1 = ((sy * 2 + 1) * scr_stride) as usize;
            let d_row = (dy * dst_stride) as usize;
            for dx in dx0..dx1 {
                let sx = dx - rect.x;
                let x2 = (sx * 2) as usize;
                let g00 = (scr_pixels[s_row0 + x2] >> 8) & 0xFF;
                let g01 = (scr_pixels[s_row0 + x2 + 1] >> 8) & 0xFF;
                let g10 = (scr_pixels[s_row1 + x2] >> 8) & 0xFF;
                let g11 = (scr_pixels[s_row1 + x2 + 1] >> 8) & 0xFF;
                let sum = g00 + g01 + g10 + g11;
                if sum > 0 {
                    let cov = (sum as f32) / (4.0 * 255.0);
                    dst_pixels[d_row + dx as usize] =
                        blend_premul(dst_pixels[d_row + dx as usize], color, cov);
                }
            }
        }
    }
}

#[inline]
fn pack_premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 255 {
        return (255u32 << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
    }
    let af = a as f32 / 255.0;
    let pr = ((r as f32) * af).round() as u32;
    let pg = ((g as f32) * af).round() as u32;
    let pb = ((b as f32) * af).round() as u32;
    ((a as u32) << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline]
fn blend_premul(dst: u32, src: Rgba8, coverage: f32) -> u32 {
    let sa = (src.a as f32 / 255.0) * coverage;
    if sa <= 0.001 {
        return dst;
    }
    let inv = 1.0 - sa;
    let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
    let dr = ((dst >> 16) & 0xFF) as f32;
    let dg = ((dst >> 8) & 0xFF) as f32;
    let db = (dst & 0xFF) as f32;

    let out_a = ((sa + da * inv).clamp(0.0, 1.0) * 255.0).round() as u32;
    let out_r = ((src.r as f32 * sa) + dr * inv).clamp(0.0, 255.0).round() as u32;
    let out_g = ((src.g as f32 * sa) + dg * inv).clamp(0.0, 255.0).round() as u32;
    let out_b = ((src.b as f32 * sa) + db * inv).clamp(0.0, 255.0).round() as u32;

    (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b
}

#[derive(Clone, Copy)]
pub struct FocusManagerHandle {
    pub restore_fn: fn(),
}

struct PopupRuntime {
    owner_hwnd: HWND,
    hwnd: HWND,
    dpi: i32,
    theme: PopupTheme,
    acrylic_active: bool,

    lifecycle: LifecycleHandle,
    focus_manager: FocusManagerHandle,
    snapshot: DaemonSnapshot,
    cfg: AppConfig,

    // Target drawer & animation state
    expanded: ExpandedSection,
    active_drawer: ExpandedSection,
    drawer_progress: f32,
    drawer_target: f32,
    anim_from: f32,
    anim_start_tick: u64,
    anim_duration_ms: f32,
    anim_timer_active: bool,

    // Downward Model selector dropdown state
    model_dropdown_open: bool,
    model_dropdown_progress: f32,
    model_dropdown_target: f32,
    model_anim_from: f32,
    model_anim_start_tick: u64,
    confirm_model_idx: Option<usize>,
    model_installed_cache: [bool; 3],
    download_status: Option<ModelDownloadStatus>,

    show_all_langs: bool,
    lang_scroll: usize,
    mic_scroll: usize,
    cached_devices: Option<Vec<AudioDeviceItem>>,

    layout: PopupLayout,
    hover_kind: Option<HitKind>,
    pressed_kind: Option<HitKind>,
    mouse_tracked: bool,

    fonts: Fonts,
    canvas: Option<FrostedCanvas>,
    closing: bool,
}

thread_local! {
    static POPUP_RT: RefCell<Option<PopupRuntime>> = const { RefCell::new(None) };
}

pub struct TrayPopup;

impl TrayPopup {
    pub fn is_open() -> bool {
        POPUP_RT.with(|c| c.borrow().is_some())
    }

    pub fn open(
        owner_hwnd: HWND,
        anchor_x: i32,
        anchor_y: i32,
        snapshot: DaemonSnapshot,
        cfg: AppConfig,
        lifecycle: LifecycleHandle,
        restore_focus_fn: fn(),
    ) {
        if Self::is_open() {
            Self::dismiss();
            return;
        }

        register_popup_class();

        let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let class_name = to_wide("KerkenezSpeech_TrayPopup");
        let title = to_wide("KerkenezSpeechMenu");

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                312,
                320,
                owner_hwnd,
                None,
                HINSTANCE(hinstance.0),
                None,
            )
        }
        .unwrap_or_default();

        if hwnd.is_invalid() || hwnd.0.is_null() {
            return;
        }

        let dpi = query_dpi_for_window(hwnd);
        let theme = theme::resolve_system_theme();
        let acrylic_active = lazy_win::apply_frosted_frame(
            hwnd,
            theme.is_light,
            theme.enable_transparency,
            theme.acrylic_gradient_abgr,
            theme.dwm_border_colorref,
        );

        let langs = visible_languages(&cfg.model_id, false);
        let layout = popup_layout::build_layout(
            dpi,
            snapshot.state,
            ExpandedSection::None,
            langs.len(),
            0,
            has_all_langs_toggle(&cfg.model_id),
            1,
            0,
            false,
            false,
        );

        let work_area = get_monitor_work_area(anchor_x, anchor_y);
        let bounds = compute_popup_bounds(
            anchor_x,
            anchor_y,
            layout.width_px,
            layout.height_px,
            work_area,
            scale_dip(8, dpi),
            None,
        );

        let fonts = Fonts::create(dpi);
        let screen_dc = unsafe { GetDC(None) };
        let canvas = FrostedCanvas::new(screen_dc, bounds.width, bounds.height);
        unsafe {
            let _ = ReleaseDC(None, screen_dc);
        }

        POPUP_RT.with(|c| {
            *c.borrow_mut() = Some(PopupRuntime {
                owner_hwnd,
                hwnd,
                dpi,
                theme,
                acrylic_active,
                lifecycle,
                focus_manager: FocusManagerHandle {
                    restore_fn: restore_focus_fn,
                },
                snapshot,
                cfg,
                expanded: ExpandedSection::None,
                active_drawer: ExpandedSection::None,
                drawer_progress: 0.0,
                drawer_target: 0.0,
                anim_from: 0.0,
                anim_start_tick: 0,
                anim_duration_ms: ANIM_DURATION_MS,
                anim_timer_active: false,
                model_dropdown_open: false,
                model_dropdown_progress: 0.0,
                model_dropdown_target: 0.0,
                model_anim_from: 0.0,
                model_anim_start_tick: 0,
                confirm_model_idx: None,
                model_installed_cache: [false; 3],
                download_status: setup::current_download_status(),
                show_all_langs: false,
                lang_scroll: 0,
                mic_scroll: 0,
                cached_devices: None,
                layout,
                hover_kind: None,
                pressed_kind: None,
                mouse_tracked: false,
                fonts,
                canvas,
                closing: false,
            });
        });

        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND(-1isize as *mut _),
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                SWP_SHOWWINDOW | SWP_NOOWNERZORDER,
            );
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }

    pub fn refresh_state(snapshot: DaemonSnapshot, cfg: AppConfig) {
        let hwnd_opt = POPUP_RT.with(|c| {
            let mut b = c.borrow_mut();
            let rt = b.as_mut()?;
            rt.snapshot = snapshot;
            rt.cfg = cfg;
            Some(rt.hwnd)
        });
        if let Some(hwnd) = hwnd_opt {
            rebuild_layout_and_repaint(hwnd);
        }
    }

    pub fn refresh_download() {
        let hwnd_opt = POPUP_RT.with(|c| {
            let mut b = c.borrow_mut();
            let rt = b.as_mut()?;
            rt.download_status = setup::current_download_status();
            rt.model_installed_cache = detect_installed_models();
            if let Some(st) = rt.download_status.as_ref()
                && !st.active
                && st.error.is_none()
            {
                rt.cfg = config::load_or_create();
                if rt.confirm_model_idx.is_some() {
                    rt.confirm_model_idx = None;
                }
            }
            Some(rt.hwnd)
        });
        if let Some(hwnd) = hwnd_opt {
            rebuild_layout_and_repaint(hwnd);
        }
    }

    pub fn refresh_theme() {
        let hwnd_opt = POPUP_RT.with(|c| {
            let mut b = c.borrow_mut();
            let rt = b.as_mut()?;
            rt.theme = theme::resolve_system_theme();
            rt.acrylic_active = lazy_win::apply_frosted_frame(
                rt.hwnd,
                rt.theme.is_light,
                rt.theme.enable_transparency,
                rt.theme.acrylic_gradient_abgr,
                rt.theme.dwm_border_colorref,
            );
            Some(rt.hwnd)
        });
        if let Some(hwnd) = hwnd_opt {
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
    }

    pub fn dismiss() {
        let (hwnd_opt, owner_opt, had_timer) = POPUP_RT.with(|c| {
            let mut b = c.borrow_mut();
            let Some(rt) = b.as_mut() else {
                return (None, None, false);
            };
            if rt.closing {
                return (None, None, false);
            }
            rt.closing = true;
            let timer = rt.anim_timer_active;
            rt.anim_timer_active = false;
            (Some(rt.hwnd), Some(rt.owner_hwnd), timer)
        });

        if let Some(hwnd) = hwnd_opt {
            unsafe {
                if had_timer {
                    let _ = KillTimer(hwnd, TIMER_ANIM);
                }
                let _ = ReleaseCapture();
                let _ = DestroyWindow(hwnd);
            }
            POPUP_RT.with(|c| {
                *c.borrow_mut() = None;
            });
            if let Some(owner) = owner_opt
                && !owner.is_invalid()
                && !owner.0.is_null()
            {
                unsafe {
                    let _ = PostMessageW(owner, WM_APP_POPUP_DISMISSED, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

fn register_popup_class() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        let hinstance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let class_name = to_wide("KerkenezSpeech_TrayPopup");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wcx = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: HINSTANCE(hinstance.0),
            hCursor: arrow,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wcx);
        }
    });
}

fn query_dpi_for_window(hwnd: HWND) -> i32 {
    type FnGetDpiForWindow = unsafe extern "system" fn(HWND) -> u32;
    static FN_DPI: OnceLock<Option<FnGetDpiForWindow>> = OnceLock::new();
    let f = *FN_DPI.get_or_init(|| unsafe {
        let u32_mod = GetModuleHandleW(PCWSTR(to_wide("user32.dll").as_ptr())).ok()?;
        GetProcAddress(u32_mod, PCSTR(c"GetDpiForWindow".as_ptr() as *const u8))
            .map(|p| std::mem::transmute_copy(&p))
    });
    if let Some(func) = f {
        let d = unsafe { func(hwnd) } as i32;
        if d > 0 {
            return d;
        }
    }
    96
}

fn get_monitor_work_area(x: i32, y: i32) -> TrayRect {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !hmon.is_invalid() && GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let w = mi.rcWork;
            return TrayRect::new(w.left, w.top, w.right - w.left, w.bottom - w.top);
        }
    }
    TrayRect::new(0, 0, 1920, 1040)
}

fn visible_languages(model_id: &str, show_all: bool) -> Vec<&'static SupportedLanguage> {
    let all = languages::get_supported_languages(model_id);
    if show_all || all.len() <= 5 {
        all.iter().collect()
    } else {
        all.iter().filter(|l| l.is_popular).collect()
    }
}

fn has_all_langs_toggle(model_id: &str) -> bool {
    languages::get_supported_languages(model_id).len() > 5
}

fn detect_installed_models() -> [bool; 3] {
    [
        config::find_local_model_by_id(AVAILABLE_MODELS[0].id).is_some(),
        config::find_local_model_by_id(AVAILABLE_MODELS[1].id).is_some(),
        config::find_local_model_by_id(AVAILABLE_MODELS[2].id).is_some(),
    ]
}

fn set_model_dropdown_target(rt: &mut PopupRuntime, open: bool) {
    if rt.model_dropdown_open == open {
        return;
    }
    rt.model_dropdown_open = open;
    let now = unsafe { GetTickCount64() };
    rt.model_dropdown_target = if open { 1.0 } else { 0.0 };
    rt.model_anim_from = rt.model_dropdown_progress;
    rt.model_anim_start_tick = now;
    if open {
        rt.model_installed_cache = detect_installed_models();
        rt.download_status = setup::current_download_status();
        if let Some(st) = rt.download_status.as_ref()
            && st.active
        {
            rt.confirm_model_idx = AVAILABLE_MODELS.iter().position(|m| m.id == st.model_id);
        } else {
            rt.confirm_model_idx = None;
        }
    } else {
        rt.confirm_model_idx = None;
    }
    start_anim_timer(rt);
}

fn set_drawer_target(rt: &mut PopupRuntime, next: ExpandedSection) {
    let prev = rt.expanded;
    rt.expanded = next;

    if next != ExpandedSection::Settings && rt.model_dropdown_open {
        rt.model_dropdown_open = false;
        rt.model_dropdown_target = 0.0;
        rt.model_dropdown_progress = 0.0;
        rt.confirm_model_idx = None;
    }

    let now = unsafe { GetTickCount64() };
    if next == ExpandedSection::None {
        if prev != ExpandedSection::None {
            rt.drawer_target = 0.0;
            rt.anim_from = rt.drawer_progress;
            rt.anim_start_tick = now;
            rt.anim_duration_ms = ANIM_DURATION_MS;
            start_anim_timer(rt);
        }
    } else if prev == ExpandedSection::None {
        rt.active_drawer = next;
        rt.drawer_target = 1.0;
        rt.anim_from = rt.drawer_progress;
        rt.anim_start_tick = now;
        rt.anim_duration_ms = ANIM_DURATION_MS;
        start_anim_timer(rt);
    } else if prev != next {
        // Switching directly between open drawers: quick crisp slide-up pop
        rt.active_drawer = next;
        rt.drawer_progress = 0.58;
        rt.drawer_target = 1.0;
        rt.anim_from = 0.58;
        rt.anim_start_tick = now;
        rt.anim_duration_ms = ANIM_SWITCH_MS;
        start_anim_timer(rt);
    }
}

fn start_anim_timer(rt: &mut PopupRuntime) {
    if !rt.anim_timer_active {
        rt.anim_timer_active = true;
        unsafe {
            let _ = SetTimer(rt.hwnd, TIMER_ANIM, ANIM_INTERVAL_MS, None);
        }
    }
}

fn step_drawer_animation(hwnd: HWND) {
    let now = unsafe { GetTickCount64() };
    let (done, need_repaint) = POPUP_RT.with(|c| {
        let mut b = c.borrow_mut();
        let Some(rt) = b.as_mut() else {
            return (true, false);
        };

        let d_elapsed = (now.saturating_sub(rt.anim_start_tick)) as f32;
        let d_t = (d_elapsed / rt.anim_duration_ms.max(1.0)).clamp(0.0, 1.0);
        rt.drawer_progress = rt.anim_from + (rt.drawer_target - rt.anim_from) * d_t;
        if d_t >= 1.0 {
            rt.drawer_progress = rt.drawer_target;
            if rt.drawer_target == 0.0 {
                rt.active_drawer = ExpandedSection::None;
            }
        }

        let m_elapsed = (now.saturating_sub(rt.model_anim_start_tick)) as f32;
        let m_t = (m_elapsed / 150.0).clamp(0.0, 1.0);
        rt.model_dropdown_progress =
            rt.model_anim_from + (rt.model_dropdown_target - rt.model_anim_from) * m_t;
        if m_t >= 1.0 {
            rt.model_dropdown_progress = rt.model_dropdown_target;
        }

        let all_done = (rt.drawer_progress - rt.drawer_target).abs() < 0.001
            && (rt.model_dropdown_progress - rt.model_dropdown_target).abs() < 0.001;
        if all_done {
            rt.anim_timer_active = false;
        }
        (all_done, true)
    });

    if done {
        unsafe {
            let _ = KillTimer(hwnd, TIMER_ANIM);
        }
    }
    if need_repaint {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

fn rebuild_layout_and_repaint(hwnd: HWND) {
    let valid = POPUP_RT.with(|c| {
        let mut b = c.borrow_mut();
        let Some(rt) = b.as_mut() else {
            return false;
        };
        let langs = visible_languages(&rt.cfg.model_id, rt.show_all_langs);
        let mic_count = rt.cached_devices.as_ref().map(|d| d.len()).unwrap_or(1);

        let max_lang_scroll = langs.len().saturating_sub(5);
        rt.lang_scroll = rt.lang_scroll.min(max_lang_scroll);
        let max_mic_scroll = mic_count.saturating_sub(5);
        rt.mic_scroll = rt.mic_scroll.min(max_mic_scroll);

        let model_confirm_open = rt.confirm_model_idx.is_some()
            || rt.download_status.as_ref().is_some_and(|s| s.active);

        rt.layout = popup_layout::build_layout(
            rt.dpi,
            rt.snapshot.state,
            rt.expanded,
            langs.len(),
            rt.lang_scroll,
            has_all_langs_toggle(&rt.cfg.model_id),
            mic_count,
            rt.mic_scroll,
            rt.model_dropdown_open,
            model_confirm_open,
        );
        true
    });

    if valid {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            handle_paint(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_ANIM {
                step_drawer_animation(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let state = (wparam.0 as u32) & 0xFFFF;
            if state == WA_INACTIVE {
                TrayPopup::dismiss();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hovered = POPUP_RT.with(|c| {
                c.borrow()
                    .as_ref()
                    .and_then(|rt| rt.hover_kind)
                    .is_some_and(|k| {
                        !matches!(k, HitKind::DrawerBackdrop | HitKind::ModelDropdownBackdrop)
                    })
            });
            let id = if hovered { IDC_HAND } else { IDC_ARROW };
            unsafe {
                if let Ok(cur) = LoadCursorW(None, id) {
                    SetCursor(cur);
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            handle_mouse_move(hwnd, lparam);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let need_repaint = POPUP_RT.with(|c| {
                let mut b = c.borrow_mut();
                let Some(rt) = b.as_mut() else {
                    return false;
                };
                rt.mouse_tracked = false;
                if rt.hover_kind.is_some() {
                    rt.hover_kind = None;
                    return true;
                }
                false
            });
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = unpack_lparam_pts(lparam);
            let need_repaint = POPUP_RT.with(|c| {
                let mut b = c.borrow_mut();
                let Some(rt) = b.as_mut() else {
                    return false;
                };
                rt.pressed_kind = rt.layout.hit_test(px, py);
                rt.pressed_kind.is_some()
            });
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (px, py) = unpack_lparam_pts(lparam);
            handle_mouse_up(hwnd, px, py);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            POPUP_RT.with(|c| {
                if let Some(rt) = c.borrow_mut().as_mut() {
                    rt.pressed_kind = None;
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let (sx, sy) = unpack_lparam_pts(lparam);
            handle_mouse_wheel(hwnd, delta, sx, sy);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let handled = POPUP_RT.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(rt) = b.as_mut() else {
                        return false;
                    };
                    if rt.confirm_model_idx.is_some() {
                        rt.confirm_model_idx = None;
                        true
                    } else if rt.model_dropdown_open {
                        set_model_dropdown_target(rt, false);
                        true
                    } else if rt.expanded != ExpandedSection::None {
                        set_drawer_target(rt, ExpandedSection::None);
                        true
                    } else {
                        false
                    }
                });
                if handled {
                    rebuild_layout_and_repaint(hwnd);
                } else {
                    TrayPopup::dismiss();
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn unpack_lparam_pts(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn handle_mouse_move(hwnd: HWND, lparam: LPARAM) {
    let (px, py) = unpack_lparam_pts(lparam);
    let (need_track, changed) = POPUP_RT.with(|c| {
        let mut b = c.borrow_mut();
        let Some(rt) = b.as_mut() else {
            return (false, false);
        };
        let track = !rt.mouse_tracked;
        rt.mouse_tracked = true;
        let next_hover = rt.layout.hit_test(px, py);
        let ch = next_hover != rt.hover_kind;
        rt.hover_kind = next_hover;
        (track, ch)
    });

    if need_track {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        unsafe {
            let _ = TrackMouseEvent(&mut tme);
        }
    }

    if changed {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

fn handle_mouse_wheel(hwnd: HWND, delta: i32, sx: i32, sy: i32) {
    let mut pt = POINT { x: sx, y: sy };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    let step: isize = if delta > 0 { -1 } else { 1 };

    let changed = POPUP_RT.with(|c| {
        let mut b = c.borrow_mut();
        let Some(rt) = b.as_mut() else {
            return false;
        };
        let Some(lr) = rt.layout.drawer_list_rect else {
            return false;
        };
        if !lr.contains(pt.x, pt.y) {
            return false;
        }
        match rt.expanded {
            ExpandedSection::Languages => {
                let count = visible_languages(&rt.cfg.model_id, rt.show_all_langs).len();
                let max_scroll = count.saturating_sub(5);
                let next = ((rt.lang_scroll as isize) + step).clamp(0, max_scroll as isize) as usize;
                if next != rt.lang_scroll {
                    rt.lang_scroll = next;
                    return true;
                }
            }
            ExpandedSection::Microphones => {
                let count = rt.cached_devices.as_ref().map(|d| d.len()).unwrap_or(1);
                let max_scroll = count.saturating_sub(5);
                let next = ((rt.mic_scroll as isize) + step).clamp(0, max_scroll as isize) as usize;
                if next != rt.mic_scroll {
                    rt.mic_scroll = next;
                    return true;
                }
            }
            _ => {}
        }
        false
    });

    if changed {
        rebuild_layout_and_repaint(hwnd);
    }
}

fn handle_mouse_up(hwnd: HWND, px: i32, py: i32) {
    enum PostAction {
        None,
        Relayout,
        DismissOnly,
        ToggleDictation(LifecycleHandle, fn()),
        ExitDaemon(LifecycleHandle),
    }

    let action = POPUP_RT.with(|c| {
        let mut b = c.borrow_mut();
        let Some(rt) = b.as_mut() else {
            return PostAction::None;
        };
        let down = rt.pressed_kind.take();
        let hit = rt.layout.hit_test(px, py);
        if down.is_none() || down != hit {
            return PostAction::Relayout;
        }
        let kind = hit.unwrap();

        match kind {
            HitKind::DrawerBackdrop | HitKind::ModelDropdownBackdrop => PostAction::None,
            HitKind::DrawerClose => {
                set_model_dropdown_target(rt, false);
                set_drawer_target(rt, ExpandedSection::None);
                PostAction::Relayout
            }
            HitKind::PrimaryToggle => {
                PostAction::ToggleDictation(rt.lifecycle.clone(), rt.focus_manager.restore_fn)
            }
            HitKind::FooterExit => PostAction::ExitDaemon(rt.lifecycle.clone()),
            HitKind::FooterConfig => {
                let _ = Command::new("explorer.exe")
                    .arg(config::config_folder_path())
                    .spawn();
                PostAction::DismissOnly
            }
            HitKind::OpenLog => {
                let lp = logging::log_file_path();
                if lp.exists() {
                    let _ = Command::new("notepad.exe").arg(lp).spawn();
                }
                PostAction::DismissOnly
            }
            HitKind::ModeRealtime => {
                rt.cfg.typing_mode = TypingMode::RealtimeDelta;
                rt.snapshot.typing_mode = TypingMode::RealtimeDelta.as_str().to_string();
                rt.lifecycle
                    .update_config(|cfg| cfg.typing_mode = TypingMode::RealtimeDelta);
                PostAction::Relayout
            }
            HitKind::ModeSentence => {
                rt.cfg.typing_mode = TypingMode::SentenceBySentence;
                rt.snapshot.typing_mode = TypingMode::SentenceBySentence.as_str().to_string();
                rt.lifecycle
                    .update_config(|cfg| cfg.typing_mode = TypingMode::SentenceBySentence);
                PostAction::Relayout
            }
            HitKind::OpenMicToggle => {
                let next = !rt.cfg.open_mic_mode;
                rt.cfg.open_mic_mode = next;
                rt.snapshot.open_mic_mode = next;
                rt.lifecycle.update_config(move |cfg| cfg.open_mic_mode = next);
                PostAction::Relayout
            }
            HitKind::UnloadModel => {
                rt.lifecycle.unload();
                rt.snapshot.state = EngineState::Unloaded;
                rt.snapshot.worker_pid = None;
                PostAction::Relayout
            }
            HitKind::SecLanguages => {
                let next = if rt.expanded == ExpandedSection::Languages {
                    ExpandedSection::None
                } else {
                    ExpandedSection::Languages
                };
                rt.lang_scroll = 0;
                set_drawer_target(rt, next);
                PostAction::Relayout
            }
            HitKind::LangShowAll => {
                rt.show_all_langs = !rt.show_all_langs;
                rt.lang_scroll = 0;
                PostAction::Relayout
            }
            HitKind::LangRow(idx) => {
                let langs = visible_languages(&rt.cfg.model_id, rt.show_all_langs);
                if let Some(lang) = langs.get(idx) {
                    let norm = languages::normalize_language_for_model(&rt.cfg.model_id, lang.code);
                    rt.cfg.language_code = norm.clone();
                    rt.snapshot.language = norm.clone();
                    rt.lifecycle.update_config(move |cfg| cfg.language_code = norm);
                }
                PostAction::Relayout
            }
            HitKind::SecMicrophones => {
                if rt.expanded == ExpandedSection::Microphones {
                    set_drawer_target(rt, ExpandedSection::None);
                } else {
                    if rt.cached_devices.is_none() {
                        // Lazy COM/WASAPI device enumeration only on user click!
                        rt.cached_devices = Some(wasapi::enumerate_input_devices());
                    }
                    rt.mic_scroll = 0;
                    set_drawer_target(rt, ExpandedSection::Microphones);
                }
                PostAction::Relayout
            }
            HitKind::MicRow(idx) => {
                if let Some(devs) = rt.cached_devices.as_ref()
                    && let Some(dev) = devs.get(idx)
                {
                    let id = dev.id.clone();
                    let dev_idx = dev.index;
                    rt.cfg.input_device_id = id.clone();
                    rt.cfg.input_device_index = dev_idx;
                    rt.lifecycle.update_config(move |cfg| {
                        cfg.input_device_id = id;
                        cfg.input_device_index = dev_idx;
                    });
                }
                PostAction::Relayout
            }
            HitKind::SecSettings => {
                let next = if rt.expanded == ExpandedSection::Settings {
                    ExpandedSection::None
                } else {
                    ExpandedSection::Settings
                };
                set_drawer_target(rt, next);
                PostAction::Relayout
            }
            HitKind::HotkeyCycle => {
                let cur = rt
                    .snapshot
                    .hotkey_active
                    .as_deref()
                    .unwrap_or(&rt.cfg.global_hotkey);
                let pos = HOTKEY_PRESETS
                    .iter()
                    .position(|p| p.eq_ignore_ascii_case(cur))
                    .map(|i| (i + 1) % HOTKEY_PRESETS.len())
                    .unwrap_or(0);
                let next_hk = HOTKEY_PRESETS[pos].to_string();
                rt.cfg.global_hotkey = next_hk.clone();
                rt.snapshot.hotkey = next_hk.clone();
                rt.snapshot.hotkey_active = Some(next_hk.clone());
                rt.lifecycle
                    .update_config(move |cfg| cfg.global_hotkey = next_hk);
                PostAction::Relayout
            }
            HitKind::CacheOption(secs) => {
                rt.cfg.ram_cache_seconds = secs;
                rt.snapshot.ram_cache_seconds = secs;
                rt.lifecycle
                    .update_config(move |cfg| cfg.ram_cache_seconds = secs);
                PostAction::Relayout
            }
            HitKind::AutoStartToggle => {
                let next = !rt.cfg.auto_start_on_boot;
                rt.cfg.auto_start_on_boot = next;
                rt.lifecycle.update_config(move |cfg| {
                    cfg.auto_start_on_boot = next;
                    config::set_auto_start(next, None);
                });
                PostAction::Relayout
            }
            HitKind::TrailingSpaceToggle => {
                let next = !rt.cfg.add_trailing_space;
                rt.cfg.add_trailing_space = next;
                rt.lifecycle
                    .update_config(move |cfg| cfg.add_trailing_space = next);
                PostAction::Relayout
            }
            HitKind::ClipboardToggle => {
                let next = !rt.cfg.use_clipboard_for_long_text;
                rt.cfg.use_clipboard_for_long_text = next;
                rt.lifecycle
                    .update_config(move |cfg| cfg.use_clipboard_for_long_text = next);
                PostAction::Relayout
            }
            HitKind::ModelDropdownToggle => {
                let next = !rt.model_dropdown_open;
                set_model_dropdown_target(rt, next);
                PostAction::Relayout
            }
            HitKind::ModelRow(idx) => {
                if let Some(preset) = AVAILABLE_MODELS.get(idx) {
                    if let Some(local_path) = config::find_local_model_by_id(preset.id) {
                        let pid = preset.id.to_string();
                        let pname = preset.name.to_string();
                        let norm_lang =
                            languages::normalize_language_for_model(&pid, &rt.cfg.language_code);
                        rt.cfg.model_id = pid.clone();
                        rt.cfg.model_name = pname.clone();
                        rt.cfg.model_path = local_path.clone();
                        rt.cfg.language_code = norm_lang.clone();
                        rt.snapshot.model_id = pid.clone();
                        rt.snapshot.model_name = pname.clone();
                        rt.snapshot.language = norm_lang.clone();
                        rt.lifecycle.update_config(move |cfg| {
                            cfg.model_id = pid;
                            cfg.model_name = pname;
                            cfg.model_path = local_path;
                            cfg.language_code = norm_lang;
                        });
                        set_model_dropdown_target(rt, false);
                    } else {
                        setup::clear_finished_download_status();
                        rt.download_status = None;
                        rt.confirm_model_idx = Some(idx);
                    }
                }
                PostAction::Relayout
            }
            HitKind::ModelInstallConfirm => {
                if rt.download_status.as_ref().is_some_and(|s| s.active) {
                    set_model_dropdown_target(rt, false);
                } else if let Some(idx) = rt.confirm_model_idx {
                    if let Err(e) = setup::start_background_model_download(
                        idx,
                        rt.lifecycle.clone(),
                        rt.owner_hwnd.0 as isize,
                    ) {
                        rt.download_status = Some(ModelDownloadStatus {
                            model_id: AVAILABLE_MODELS[idx].id.to_string(),
                            file_name: String::new(),
                            fraction: 0.0,
                            downloaded_mb: 0,
                            total_mb: None,
                            active: false,
                            error: Some(e),
                        });
                    } else {
                        rt.download_status = setup::current_download_status();
                    }
                }
                PostAction::Relayout
            }
            HitKind::ModelInstallCancel => {
                rt.confirm_model_idx = None;
                setup::clear_finished_download_status();
                rt.download_status = None;
                PostAction::Relayout
            }
        }
    });

    match action {
        PostAction::None => {}
        PostAction::Relayout => rebuild_layout_and_repaint(hwnd),
        PostAction::DismissOnly => TrayPopup::dismiss(),
        PostAction::ToggleDictation(lc, restore_fn) => {
            TrayPopup::dismiss();
            restore_fn();
            lc.toggle();
        }
        PostAction::ExitDaemon(lc) => {
            TrayPopup::dismiss();
            lc.mailbox()
                .push(crate::daemon::lifecycle::UiNotification::QuitDaemon);
        }
    }
}

fn handle_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };

    POPUP_RT.with(|c| {
        let mut b = c.borrow_mut();
        let Some(rt) = b.as_mut() else {
            return;
        };

        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        let Some(canvas) = rt.canvas.as_mut() else {
            return;
        };
        if !canvas.resize_if_needed(hdc, w, h) {
            return;
        }

        let langs = visible_languages(&rt.cfg.model_id, rt.show_all_langs);
        let devs = rt.cached_devices.as_deref().unwrap_or(&[]);

        let model_confirm_open = rt.confirm_model_idx.is_some()
            || rt.download_status.as_ref().is_some_and(|s| s.active);

        // Build drawer layout for whichever drawer is currently animating/visible
        let drawer_layout = if rt.active_drawer == rt.expanded {
            rt.layout.clone()
        } else {
            popup_layout::build_layout(
                rt.dpi,
                rt.snapshot.state,
                rt.active_drawer,
                langs.len(),
                rt.lang_scroll,
                has_all_langs_toggle(&rt.cfg.model_id),
                devs.len().max(1),
                rt.mic_scroll,
                rt.model_dropdown_open,
                model_confirm_open,
            )
        };

        render_popup(
            canvas,
            &rt.fonts,
            &rt.theme,
            rt.acrylic_active,
            &rt.layout,
            &drawer_layout,
            &rt.snapshot,
            &rt.cfg,
            rt.expanded,
            rt.active_drawer,
            rt.drawer_progress,
            rt.model_dropdown_open,
            rt.model_dropdown_progress,
            rt.confirm_model_idx,
            &rt.model_installed_cache,
            rt.download_status.as_ref(),
            &langs,
            rt.lang_scroll,
            rt.show_all_langs,
            devs,
            rt.mic_scroll,
            rt.hover_kind,
            rt.pressed_kind,
        );

        unsafe {
            let _ = BitBlt(hdc, 0, 0, w, h, canvas.main.dc, 0, 0, SRCCOPY);
        }
    });

    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_popup(
    c: &mut FrostedCanvas,
    f: &Fonts,
    t: &PopupTheme,
    acrylic_active: bool,
    base_l: &PopupLayout,
    drawer_l: &PopupLayout,
    snap: &DaemonSnapshot,
    cfg: &AppConfig,
    target_expanded: ExpandedSection,
    active_drawer: ExpandedSection,
    drawer_progress: f32,
    model_dropdown_open: bool,
    model_dropdown_progress: f32,
    confirm_model_idx: Option<usize>,
    model_installed: &[bool; 3],
    download_status: Option<&ModelDownloadStatus>,
    langs: &[&SupportedLanguage],
    lang_scroll: usize,
    show_all_langs: bool,
    devices: &[AudioDeviceItem],
    mic_scroll: usize,
    hover: Option<HitKind>,
    pressed: Option<HitKind>,
) {
    let s = |d: i32| scale_dip(d, f.dpi);
    c.clip_rect = None;
    c.clear_frosted(t.bg_base, acrylic_active);

    // Very subtle top tinted wash
    let state_tint = match snap.state {
        EngineState::ActiveListening => t.status_listening,
        EngineState::ReadyCached => t.status_cached,
        EngineState::Loading => t.status_loading,
        EngineState::Unloaded => t.accent,
    };
    let dot_color = match snap.state {
        EngineState::Unloaded => t.status_idle,
        _ => state_tint,
    };
    if snap.state != EngineState::Unloaded {
        c.fill_vertical_gradient(
            TrayRect::new(0, 0, base_l.width_px, s(96)),
            state_tint.with_alpha(if t.is_light { 16 } else { 22 }),
            t.bg_base.with_alpha(0),
        );
    }

    // ========================================================================
    // UPPER STAGE: Header, Start/Stop Glass Button, Typing Mode, Open Mic
    // ========================================================================

    // 1. Status Header
    let dot_r = s(4) as f32;
    let dot_cx = base_l.header_rect.x as f32 + s(12) as f32;
    let dot_cy = base_l.header_rect.y as f32 + s(14) as f32;
    c.fill_circle(dot_cx, dot_cy, dot_r, dot_color);

    let lang_short = languages::find_by_code(&snap.language).short_display();
    let title = match snap.state {
        EngineState::ActiveListening => format!("Listening · {lang_short}"),
        EngineState::ReadyCached => {
            if snap.ram_cache_seconds == -1 {
                "Ready in RAM · Infinite".to_string()
            } else {
                let rem = snap.standby_remaining_seconds.unwrap_or(0);
                format!("Ready in RAM · {rem}s")
            }
        }
        EngineState::Loading => "Loading ASR Worker...".to_string(),
        EngineState::Unloaded => "Idle · RAM Free".to_string(),
    };
    let subtitle = if let Some(pid) = snap.worker_pid {
        format!("{} · Worker #{pid}", cfg.model_name)
    } else {
        format!("{} · {:.1} MB", cfg.model_name, snap.private_mb)
    };

    let right_reserve = if base_l.unload_rect.is_some() {
        s(74)
    } else {
        s(8)
    };
    let text_x = base_l.header_rect.x + s(24);
    let text_w = (base_l.header_rect.right() - text_x - right_reserve).max(40);
    c.draw_text(
        &title,
        f.title,
        t.text_primary,
        TrayRect::new(text_x, base_l.header_rect.y + s(3), text_w, s(19)),
        DT_LEFT.0 | DT_END_ELLIPSIS.0,
    );
    c.draw_text(
        &subtitle,
        f.micro,
        t.text_secondary,
        TrayRect::new(text_x, base_l.header_rect.y + s(22), text_w, s(15)),
        DT_LEFT.0 | DT_END_ELLIPSIS.0,
    );

    if let Some(ur) = base_l.unload_rect {
        let hov = hover == Some(HitKind::UnloadModel);
        c.fill_glass_pill(
            ur,
            s(6) as f32,
            t.status_cached,
            if hov { 42 } else { 24 },
            if hov { 82 } else { 52 },
            t.status_cached.with_alpha(96),
            t.top_sheen,
        );
        c.draw_text("Unload", f.micro, t.text_primary, ur, DT_CENTER.0);
    }

    // 2. Primary Start / Stop Center-Weighted Translucent Glass Button
    let pri_tint = if snap.state == EngineState::ActiveListening {
        t.glass_danger_tint
    } else {
        t.glass_btn_tint
    };
    let pri_border = if snap.state == EngineState::ActiveListening {
        t.glass_danger_tint.with_alpha(110)
    } else {
        t.glass_btn_border
    };
    let pri_hot = hover == Some(HitKind::PrimaryToggle) || pressed == Some(HitKind::PrimaryToggle);
    c.fill_glass_pill(
        base_l.primary_rect,
        s(8) as f32,
        pri_tint,
        if pri_hot {
            t.glass_btn_hover_edge_alpha
        } else {
            t.glass_btn_edge_alpha
        },
        if pri_hot {
            t.glass_btn_hover_center_alpha
        } else {
            t.glass_btn_center_alpha
        },
        pri_border,
        t.top_sheen,
    );

    let pri_icon = if snap.state == EngineState::ActiveListening {
        "\u{E71A}"
    } else {
        "\u{E720}"
    };
    let pri_label = if snap.state == EngineState::ActiveListening {
        "Stop Dictation"
    } else {
        "Start Dictation"
    };
    let hk_text = snap.hotkey_active.as_deref().unwrap_or("No Hotkey");

    c.draw_text(
        pri_icon,
        f.icon_sm,
        t.text_primary,
        TrayRect::new(
            base_l.primary_rect.x + s(12),
            base_l.primary_rect.y,
            s(18),
            base_l.primary_rect.height,
        ),
        DT_CENTER.0,
    );
    c.draw_text(
        pri_label,
        f.title,
        t.text_primary,
        TrayRect::new(
            base_l.primary_rect.x + s(34),
            base_l.primary_rect.y,
            s(128),
            base_l.primary_rect.height,
        ),
        DT_LEFT.0,
    );

    let badge_w = s(84);
    let badge_h = s(22);
    let badge_r = TrayRect::new(
        base_l.primary_rect.right() - badge_w - s(8),
        base_l.primary_rect.y + (base_l.primary_rect.height - badge_h) / 2,
        badge_w,
        badge_h,
    );
    c.fill_rounded_rect(badge_r, s(6) as f32, t.card_bg);
    c.stroke_rounded_rect(badge_r, s(6) as f32, 1.0, t.divider);
    c.draw_text(
        hk_text,
        f.micro,
        t.text_secondary,
        badge_r,
        DT_CENTER.0 | DT_END_ELLIPSIS.0,
    );

    // 3. Typing Mode Segmented Control (Crisp Fluent Icons + Glass Selected Pill)
    c.fill_rounded_rect(base_l.segment_track_rect, s(7) as f32, t.segment_track);
    let is_rt = cfg.typing_mode == TypingMode::RealtimeDelta;
    for (active, rect, kind, icon, label) in [
        (
            is_rt,
            base_l.mode_realtime_rect,
            HitKind::ModeRealtime,
            "\u{E945}",
            "Live Typing",
        ),
        (
            !is_rt,
            base_l.mode_sentence_rect,
            HitKind::ModeSentence,
            "\u{E8A1}",
            "Sentence",
        ),
    ] {
        if active {
            c.fill_glass_pill(
                rect,
                s(5) as f32,
                t.glass_btn_tint,
                16,
                38,
                t.segment_selected_border,
                t.top_sheen,
            );
        } else if hover == Some(kind) {
            c.fill_rounded_rect(rect, s(5) as f32, t.row_hover);
        }
        let col = if active {
            t.text_primary
        } else {
            t.text_secondary
        };
        let icon_w = s(16);
        let text_off = s(24);
        let pad_left = s(18);
        c.draw_text(
            icon,
            f.icon_sm,
            if active { t.accent } else { col },
            TrayRect::new(rect.x + pad_left, rect.y, icon_w, rect.height),
            DT_CENTER.0,
        );
        c.draw_text(
            label,
            f.small,
            col,
            TrayRect::new(
                rect.x + pad_left + text_off - s(4),
                rect.y,
                rect.width - pad_left - text_off,
                rect.height,
            ),
            DT_LEFT.0,
        );
    }

    // 4. Open Mic Row + Toggle Switch
    if hover == Some(HitKind::OpenMicToggle) {
        c.fill_rounded_rect(base_l.open_mic_rect, s(6) as f32, t.row_hover);
    }
    c.draw_text(
        "\u{E720}",
        f.icon_sm,
        if cfg.open_mic_mode {
            t.accent
        } else {
            t.text_secondary
        },
        TrayRect::new(
            base_l.open_mic_rect.x + s(6),
            base_l.open_mic_rect.y,
            s(18),
            base_l.open_mic_rect.height,
        ),
        DT_CENTER.0,
    );
    c.draw_text(
        "Open Mic (Silence-Gated)",
        f.body,
        t.text_primary,
        TrayRect::new(
            base_l.open_mic_rect.x + s(28),
            base_l.open_mic_rect.y,
            base_l.open_mic_switch_rect.x - (base_l.open_mic_rect.x + s(34)),
            base_l.open_mic_rect.height,
        ),
        DT_LEFT.0 | DT_END_ELLIPSIS.0,
    );
    c.draw_toggle_switch(base_l.open_mic_switch_rect, cfg.open_mic_mode, t);

    // ========================================================================
    // ANIMATED UPWARD OVERLAY DRAWER (Slides up cleanly over upper stage)
    // ========================================================================
    if drawer_progress > 0.005 && active_drawer != ExpandedSection::None {
        let eased = 1.0 - (1.0 - drawer_progress.clamp(0.0, 1.0)).powi(3);

        // Dim upper stage behind drawer
        let scrim_a = ((t.drawer_scrim.a as f32) * eased).round() as u8;
        c.fill_rect(
            TrayRect::new(0, 0, base_l.width_px, base_l.divider1_y),
            t.drawer_scrim.with_alpha(scrim_a),
        );

        let dr = drawer_l.drawer_rect;
        let slide_y = ((1.0 - eased) * (dr.height + s(12)) as f32).round() as i32;
        let shift = |r: TrayRect| TrayRect::new(r.x, r.y + slide_y, r.width, r.height);

        // Clip to upper stage above divider1 so drawer emerges cleanly from divider
        c.clip_rect = Some(TrayRect::new(0, 0, base_l.width_px, base_l.divider1_y - s(1)));

        let s_dr = shift(dr);
        // Subtle lift shadow above drawer top edge
        if s_dr.y > s(4) {
            c.fill_vertical_gradient(
                TrayRect::new(s_dr.x + s(2), s_dr.y - s(6), s_dr.width - s(4), s(6)),
                Rgba8::rgba(0, 0, 0, 0),
                Rgba8::rgba(0, 0, 0, (48.0 * eased).round() as u8),
            );
        }

        let d_alpha = ((t.drawer_bg.a as f32) * (0.4 + 0.6 * eased)).round() as u8;
        c.fill_rounded_rect(s_dr, s(9) as f32, t.drawer_bg.with_alpha(d_alpha));
        c.stroke_rounded_rect(s_dr, s(9) as f32, 1.0, t.drawer_border);
        if t.top_sheen.a > 0 {
            c.draw_hline(s_dr.x + s(8), s_dr.right() - s(8), s_dr.y + 1, t.top_sheen);
        }

        // Drawer header
        let s_hdr = shift(drawer_l.drawer_header_rect);
        let (sec_icon, sec_title) = match active_drawer {
            ExpandedSection::Languages => ("\u{E774}", "Language"),
            ExpandedSection::Microphones => ("\u{E720}", "Microphone"),
            ExpandedSection::Settings => ("\u{E713}", "Settings"),
            ExpandedSection::None => ("", ""),
        };
        c.draw_text(
            sec_icon,
            f.icon_sm,
            t.accent,
            TrayRect::new(s_hdr.x + s(4), s_hdr.y, s(18), s_hdr.height),
            DT_CENTER.0,
        );
        c.draw_text(
            sec_title,
            f.title,
            t.text_primary,
            TrayRect::new(s_hdr.x + s(26), s_hdr.y, s(120), s_hdr.height),
            DT_LEFT.0,
        );

        // Optional "All 40" / "Frequent" toggle pill inside Languages header
        if active_drawer == ExpandedSection::Languages
            && let Some(sa) = drawer_l.lang_show_all_rect
        {
            let s_sa = shift(sa);
            let hov = hover == Some(HitKind::LangShowAll);
            c.fill_glass_pill(
                s_sa,
                s(5) as f32,
                t.glass_btn_tint,
                if show_all_langs || hov { 36 } else { 18 },
                if show_all_langs || hov { 64 } else { 36 },
                t.divider,
                Rgba8::rgba(0, 0, 0, 0),
            );
            c.draw_text(
                if show_all_langs { "Frequent" } else { "All 40" },
                f.micro,
                t.text_primary,
                s_sa,
                DT_CENTER.0,
            );
        }

        // Compact "Log" pill inside Settings header beside Close
        if active_drawer == ExpandedSection::Settings
            && let Some(log_r) = drawer_l.settings_log_rect
        {
            let s_log = shift(log_r);
            let hov = hover == Some(HitKind::OpenLog);
            c.fill_glass_pill(
                s_log,
                s(5) as f32,
                t.glass_btn_tint,
                if hov { 34 } else { 16 },
                if hov { 62 } else { 32 },
                t.divider,
                Rgba8::rgba(0, 0, 0, 0),
            );
            c.draw_text("Log", f.micro, t.text_secondary, s_log, DT_CENTER.0);
        }

        let s_close = shift(drawer_l.drawer_close_rect);
        if hover == Some(HitKind::DrawerClose) {
            c.fill_rounded_rect(s_close, s(5) as f32, t.row_hover);
        }
        c.draw_text("\u{E711}", f.icon_sm, t.text_secondary, s_close, DT_CENTER.0);
        c.draw_hline(s_dr.x + s(8), s_dr.right() - s(8), s_hdr.bottom() + s(1), t.divider);

        // Drawer body
        match active_drawer {
            ExpandedSection::Languages => {
                if let Some(lr) = drawer_l.drawer_list_rect {
                    let s_lr = shift(lr);
                    let vis = drawer_l.visible_list_rows.min(langs.len().max(1));
                    let row_w = s_lr.width - if langs.len() > vis { s(8) } else { 0 };
                    for i in 0..vis {
                        let idx = lang_scroll + i;
                        let Some(lang) = langs.get(idx) else {
                            break;
                        };
                        let row_r = TrayRect::new(
                            s_lr.x,
                            s_lr.y + (i as i32) * drawer_l.list_row_height,
                            row_w,
                            drawer_l.list_row_height,
                        );
                        let is_sel = lang.code.eq_ignore_ascii_case(&cfg.language_code);
                        let is_hov = hover == Some(HitKind::LangRow(idx));
                        if is_sel {
                            c.fill_glass_pill(
                                row_r,
                                s(5) as f32,
                                t.glass_btn_tint,
                                20,
                                46,
                                t.glass_btn_border.with_alpha(64),
                                Rgba8::rgba(0, 0, 0, 0),
                            );
                        } else if is_hov {
                            c.fill_rounded_rect(row_r, s(5) as f32, t.row_hover);
                        }
                        if is_sel {
                            c.draw_text(
                                "\u{E73E}",
                                f.icon_sm,
                                t.accent,
                                TrayRect::new(row_r.x + s(4), row_r.y, s(16), row_r.height),
                                DT_CENTER.0,
                            );
                        }
                        c.draw_text(
                            &lang.full_title(),
                            f.small,
                            if is_sel {
                                t.text_primary
                            } else {
                                t.text_secondary
                            },
                            TrayRect::new(
                                row_r.x + s(24),
                                row_r.y,
                                row_r.width - s(28),
                                row_r.height,
                            ),
                            DT_LEFT.0 | DT_END_ELLIPSIS.0,
                        );
                    }
                    draw_list_scrollbar(c, t, s_lr, langs.len(), vis, lang_scroll, s);
                }
            }
            ExpandedSection::Microphones => {
                if let Some(mr) = drawer_l.drawer_list_rect {
                    let s_mr = shift(mr);
                    let vis = drawer_l.visible_list_rows.min(devices.len().max(1));
                    let row_w = s_mr.width - if devices.len() > vis { s(8) } else { 0 };
                    for i in 0..vis {
                        let idx = mic_scroll + i;
                        let Some(dev) = devices.get(idx) else {
                            break;
                        };
                        let row_r = TrayRect::new(
                            s_mr.x,
                            s_mr.y + (i as i32) * drawer_l.list_row_height,
                            row_w,
                            drawer_l.list_row_height,
                        );
                        let is_sel = if !cfg.input_device_id.is_empty() && !dev.id.is_empty() {
                            dev.id == cfg.input_device_id
                        } else {
                            dev.index == cfg.input_device_index
                        };
                        let is_hov = hover == Some(HitKind::MicRow(idx));
                        if is_sel {
                            c.fill_glass_pill(
                                row_r,
                                s(5) as f32,
                                t.glass_btn_tint,
                                20,
                                46,
                                t.glass_btn_border.with_alpha(64),
                                Rgba8::rgba(0, 0, 0, 0),
                            );
                        } else if is_hov {
                            c.fill_rounded_rect(row_r, s(5) as f32, t.row_hover);
                        }
                        if is_sel {
                            c.draw_text(
                                "\u{E73E}",
                                f.icon_sm,
                                t.accent,
                                TrayRect::new(row_r.x + s(4), row_r.y, s(16), row_r.height),
                                DT_CENTER.0,
                            );
                        }
                        c.draw_text(
                            &dev.name,
                            f.small,
                            if is_sel {
                                t.text_primary
                            } else {
                                t.text_secondary
                            },
                            TrayRect::new(
                                row_r.x + s(24),
                                row_r.y,
                                row_r.width - s(28),
                                row_r.height,
                            ),
                            DT_LEFT.0 | DT_END_ELLIPSIS.0,
                        );
                    }
                    draw_list_scrollbar(c, t, s_mr, devices.len(), vis, mic_scroll, s);
                }
            }
            ExpandedSection::Settings => {
                if let Some(hk_r) = drawer_l.settings_hotkey_rect {
                    let s_hk = shift(hk_r);
                    if hover == Some(HitKind::HotkeyCycle) {
                        c.fill_rounded_rect(s_hk, s(5) as f32, t.row_hover);
                    }
                    c.draw_text(
                        "Global Hotkey (Click to cycle)",
                        f.small,
                        t.text_secondary,
                        TrayRect::new(s_hk.x + s(4), s_hk.y, s_hk.width - s(94), s_hk.height),
                        DT_LEFT.0 | DT_END_ELLIPSIS.0,
                    );
                    c.draw_text(
                        hk_text,
                        f.micro,
                        t.accent,
                        TrayRect::new(s_hk.right() - s(90), s_hk.y, s(86), s_hk.height),
                        DT_RIGHT.0,
                    );
                }

                if let Some(lbl_r) = drawer_l.settings_cache_label_rect {
                    c.draw_text(
                        "RAM Cache",
                        f.small,
                        t.text_secondary,
                        shift(lbl_r),
                        DT_LEFT.0,
                    );
                }

                for &(secs, label, pr) in &drawer_l.settings_cache_rects {
                    let s_pr = shift(pr);
                    let active = cfg.ram_cache_seconds == secs;
                    let hov = hover == Some(HitKind::CacheOption(secs));
                    if active {
                        c.fill_glass_pill(
                            s_pr,
                            s(5) as f32,
                            t.glass_btn_tint,
                            28,
                            62,
                            t.glass_btn_border.with_alpha(90),
                            Rgba8::rgba(0, 0, 0, 0),
                        );
                    } else if hov {
                        c.fill_rounded_rect(s_pr, s(5) as f32, t.row_hover);
                    } else {
                        c.fill_rounded_rect(s_pr, s(5) as f32, t.card_bg);
                    }
                    c.draw_text(
                        label,
                        f.micro,
                        if active {
                            t.text_primary
                        } else {
                            t.text_secondary
                        },
                        s_pr,
                        DT_CENTER.0,
                    );
                }

                for (opt_rects, kind, label, val) in [
                    (
                        drawer_l.settings_autostart_rect,
                        HitKind::AutoStartToggle,
                        "Start with Windows",
                        cfg.auto_start_on_boot,
                    ),
                    (
                        drawer_l.settings_trailing_rect,
                        HitKind::TrailingSpaceToggle,
                        "Add Trailing Space",
                        cfg.add_trailing_space,
                    ),
                    (
                        drawer_l.settings_clipboard_rect,
                        HitKind::ClipboardToggle,
                        "Clipboard Paste (Long)",
                        cfg.use_clipboard_for_long_text,
                    ),
                ] {
                    if let Some((row_r, sw_r)) = opt_rects {
                        let s_row = shift(row_r);
                        let s_sw = shift(sw_r);
                        if hover == Some(kind) {
                            c.fill_rounded_rect(s_row, s(5) as f32, t.row_hover);
                        }
                        c.draw_text(
                            label,
                            f.small,
                            t.text_primary,
                            TrayRect::new(
                                s_row.x + s(4),
                                s_row.y,
                                s_sw.x - (s_row.x + s(10)),
                                s_row.height,
                            ),
                            DT_LEFT.0 | DT_END_ELLIPSIS.0,
                        );
                        c.draw_toggle_switch(s_sw, val, t);
                    }
                }

                if let Some(mr) = drawer_l.settings_model_rect {
                    let s_mr = shift(mr);
                    let hov = hover == Some(HitKind::ModelDropdownToggle);
                    if model_dropdown_open {
                        c.fill_glass_pill(
                            s_mr,
                            s(5) as f32,
                            t.glass_btn_tint,
                            18,
                            42,
                            t.glass_btn_border.with_alpha(72),
                            Rgba8::rgba(0, 0, 0, 0),
                        );
                    } else if hov {
                        c.fill_rounded_rect(s_mr, s(5) as f32, t.row_hover);
                    } else {
                        c.fill_rounded_rect(s_mr, s(5) as f32, t.card_bg);
                    }

                    c.draw_text(
                        "Model",
                        f.small,
                        t.text_primary,
                        TrayRect::new(s_mr.x + s(6), s_mr.y, s(48), s_mr.height),
                        DT_LEFT.0,
                    );
                    let active_model_short = config::find_model_preset(&cfg.model_id)
                        .map(|p| p.short_name)
                        .unwrap_or(&cfg.model_name);
                    c.draw_text(
                        active_model_short,
                        f.micro,
                        if model_dropdown_open {
                            t.accent
                        } else {
                            t.text_secondary
                        },
                        TrayRect::new(s_mr.x + s(58), s_mr.y, s_mr.width - s(80), s_mr.height),
                        DT_RIGHT.0 | DT_END_ELLIPSIS.0,
                    );
                    c.draw_text(
                        if model_dropdown_open { "\u{E70E}" } else { "\u{E70D}" },
                        f.icon_sm,
                        if model_dropdown_open {
                            t.accent
                        } else {
                            t.text_secondary
                        },
                        TrayRect::new(s_mr.right() - s(20), s_mr.y, s(16), s_mr.height),
                        DT_CENTER.0,
                    );
                }
            }
            ExpandedSection::None => {}
        }

        c.clip_rect = None;
    }

    // ========================================================================
    // STATIONARY LOWER STAGE: Trigger Rows & Compact Footer (Never Move!)
    // ========================================================================
    c.draw_hline(s(12), base_l.width_px - s(12), base_l.divider1_y, t.divider);

    let active_lang_name = languages::find_by_code(&cfg.language_code).short_display();
    draw_trigger_row(
        c,
        f,
        t,
        base_l.sec_languages_rect,
        "\u{E774}",
        "Language",
        active_lang_name,
        target_expanded == ExpandedSection::Languages,
        hover == Some(HitKind::SecLanguages),
        s,
    );

    let mic_value = if cfg.input_device_id.is_empty() && cfg.input_device_index < 0 {
        "System Default".to_string()
    } else if let Some(found) = devices.iter().find(|d| {
        (!cfg.input_device_id.is_empty() && d.id == cfg.input_device_id)
            || d.index == cfg.input_device_index
    }) {
        found.name.clone()
    } else {
        "Custom Mic".to_string()
    };
    draw_trigger_row(
        c,
        f,
        t,
        base_l.sec_microphones_rect,
        "\u{E720}",
        "Microphone",
        &mic_value,
        target_expanded == ExpandedSection::Microphones,
        hover == Some(HitKind::SecMicrophones),
        s,
    );

    draw_trigger_row(
        c,
        f,
        t,
        base_l.sec_settings_rect,
        "\u{E713}",
        "More Settings",
        "",
        target_expanded == ExpandedSection::Settings,
        hover == Some(HitKind::SecSettings),
        s,
    );

    c.draw_hline(s(12), base_l.width_px - s(12), base_l.divider2_y, t.divider);

    // Compact Footer
    let cfg_hov = hover == Some(HitKind::FooterConfig);
    if cfg_hov {
        c.fill_rounded_rect(base_l.footer_config_rect, s(6) as f32, t.row_hover);
    }
    c.draw_text(
        "\u{E8B7}",
        f.icon_sm,
        if cfg_hov { t.accent } else { t.text_secondary },
        TrayRect::new(
            base_l.footer_config_rect.x + s(6),
            base_l.footer_config_rect.y,
            s(16),
            base_l.footer_config_rect.height,
        ),
        DT_CENTER.0,
    );
    c.draw_text(
        "Config Folder",
        f.small,
        t.text_primary,
        TrayRect::new(
            base_l.footer_config_rect.x + s(26),
            base_l.footer_config_rect.y,
            base_l.footer_config_rect.width - s(30),
            base_l.footer_config_rect.height,
        ),
        DT_LEFT.0 | DT_END_ELLIPSIS.0,
    );

    let exit_hov = hover == Some(HitKind::FooterExit);
    if exit_hov {
        c.fill_rounded_rect(base_l.footer_exit_rect, s(6) as f32, t.danger_hover_bg);
    }
    let exit_col = if exit_hov {
        t.danger_text
    } else {
        t.text_secondary
    };
    c.draw_text(
        "\u{E7E8}",
        f.icon_sm,
        exit_col,
        TrayRect::new(
            base_l.footer_exit_rect.x + s(8),
            base_l.footer_exit_rect.y,
            s(16),
            base_l.footer_exit_rect.height,
        ),
        DT_CENTER.0,
    );
    c.draw_text(
        "Exit",
        f.small,
        exit_col,
        TrayRect::new(
            base_l.footer_exit_rect.x + s(26),
            base_l.footer_exit_rect.y,
            base_l.footer_exit_rect.width - s(30),
            base_l.footer_exit_rect.height,
        ),
        DT_LEFT.0,
    );

    // ========================================================================
    // DOWNWARD-EXPANDING MODEL DROPDOWN (Slides down from More Settings bottom)
    // ========================================================================
    if model_dropdown_progress > 0.005 {
        let eased = 1.0 - (1.0 - model_dropdown_progress.clamp(0.0, 1.0)).powi(3);
        let mdr = base_l.model_dropdown_rect;
        let slide_y = -((1.0 - eased) * (mdr.height + s(8)) as f32).round() as i32;
        let shift_d = |r: TrayRect| TrayRect::new(r.x, r.y + slide_y, r.width, r.height);

        c.clip_rect = Some(TrayRect::new(
            0,
            mdr.y,
            base_l.width_px,
            base_l.height_px - mdr.y,
        ));

        let s_mdr = shift_d(mdr);
        let d_alpha = ((t.drawer_bg.a as f32) * (0.45 + 0.55 * eased)).round() as u8;
        c.fill_rounded_rect(s_mdr, s(9) as f32, t.drawer_bg.with_alpha(d_alpha));
        c.stroke_rounded_rect(s_mdr, s(9) as f32, 1.0, t.drawer_border);
        if t.top_sheen.a > 0 {
            c.draw_hline(s_mdr.x + s(8), s_mdr.right() - s(8), s_mdr.y + 1, t.top_sheen);
        }

        let active_dl = download_status.filter(|st| st.active);
        let prompt_idx = confirm_model_idx.or_else(|| {
            download_status.and_then(|st| AVAILABLE_MODELS.iter().position(|m| m.id == st.model_id))
        });

        if let Some(idx) = prompt_idx
            && let Some(preset) = AVAILABLE_MODELS.get(idx)
        {
            let tag_w = s(78);
            let tag_h = s(18);
            let tag_r = TrayRect::new(s_mdr.right() - tag_w - s(10), s_mdr.y + s(11), tag_w, tag_h);
            draw_tag_pill(c, f, t, tag_r, preset.tag, idx == 0, s);

            let title_str = if active_dl.is_some() {
                format!("Installing {}...", preset.short_name)
            } else if download_status.and_then(|d| d.error.as_ref()).is_some() {
                format!("Install {} failed", preset.short_name)
            } else {
                format!("Install {}?", preset.short_name)
            };
            c.draw_text(
                &title_str,
                f.title,
                t.text_primary,
                TrayRect::new(s_mdr.x + s(10), s_mdr.y + s(9), tag_r.x - (s_mdr.x + s(14)), s(20)),
                DT_LEFT.0 | DT_END_ELLIPSIS.0,
            );

            if let Some(dl) = active_dl {
                let prog_txt = if let Some(tot) = dl.total_mb {
                    format!("{} · {} / {} MB", dl.file_name, dl.downloaded_mb, tot)
                } else {
                    format!("{} · {} MB", dl.file_name, dl.downloaded_mb)
                };
                c.draw_text(
                    &prog_txt,
                    f.micro,
                    t.text_secondary,
                    TrayRect::new(s_mdr.x + s(10), s_mdr.y + s(34), s_mdr.width - s(20), s(16)),
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );

                let bar_bg = TrayRect::new(s_mdr.x + s(10), s_mdr.y + s(58), s_mdr.width - s(20), s(8));
                c.fill_rounded_rect(bar_bg, s(4) as f32, t.segment_track);
                let fill_w = ((bar_bg.width as f32) * dl.fraction.clamp(0.04, 1.0)).round() as i32;
                let bar_fg = TrayRect::new(bar_bg.x, bar_bg.y, fill_w.max(s(8)), bar_bg.height);
                c.fill_glass_pill(
                    bar_fg,
                    s(4) as f32,
                    t.glass_btn_tint,
                    70,
                    140,
                    t.glass_btn_border,
                    Rgba8::rgba(0, 0, 0, 0),
                );
            } else if let Some(err) = download_status.and_then(|d| d.error.as_ref()) {
                c.draw_text(
                    err,
                    f.micro,
                    t.danger_text,
                    TrayRect::new(s_mdr.x + s(10), s_mdr.y + s(36), s_mdr.width - s(20), s(34)),
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
            } else {
                c.draw_text(
                    &format!("Not installed locally (~{} download).", preset.size_label),
                    f.small,
                    t.text_secondary,
                    TrayRect::new(s_mdr.x + s(10), s_mdr.y + s(36), s_mdr.width - s(20), s(18)),
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
                c.draw_text(
                    "Download from HuggingFace and activate?",
                    f.micro,
                    t.text_muted,
                    TrayRect::new(s_mdr.x + s(10), s_mdr.y + s(56), s_mdr.width - s(20), s(16)),
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
            }

            let s_conf = shift_d(base_l.model_confirm_btn_rect);
            let s_canc = shift_d(base_l.model_cancel_btn_rect);
            let conf_hov = hover == Some(HitKind::ModelInstallConfirm);
            let canc_hov = hover == Some(HitKind::ModelInstallCancel);

            let conf_label = if active_dl.is_some() {
                "Hide"
            } else if download_status.and_then(|d| d.error.as_ref()).is_some() {
                "Retry"
            } else {
                "Install"
            };
            c.fill_glass_pill(
                s_conf,
                s(6) as f32,
                t.glass_btn_tint,
                if conf_hov { t.glass_btn_hover_edge_alpha } else { t.glass_btn_edge_alpha },
                if conf_hov { t.glass_btn_hover_center_alpha } else { t.glass_btn_center_alpha },
                t.glass_btn_border,
                t.top_sheen,
            );
            c.draw_text(conf_label, f.small, t.text_primary, s_conf, DT_CENTER.0);

            c.fill_rounded_rect(s_canc, s(6) as f32, if canc_hov { t.row_hover } else { t.card_bg });
            c.stroke_rounded_rect(s_canc, s(6) as f32, 1.0, t.divider);
            c.draw_text(
                if active_dl.is_some() { "Back" } else { "Cancel" },
                f.small,
                t.text_secondary,
                s_canc,
                DT_CENTER.0,
            );
        } else {
            for (i, preset) in AVAILABLE_MODELS.iter().enumerate() {
                let Some(&base_r) = base_l.model_row_rects.get(i) else {
                    continue;
                };
                let row_r = shift_d(base_r);
                let is_sel = cfg.model_id.eq_ignore_ascii_case(preset.id);
                let is_hov = hover == Some(HitKind::ModelRow(i));
                let installed = model_installed.get(i).copied().unwrap_or(false);

                if is_sel {
                    c.fill_glass_pill(
                        row_r,
                        s(6) as f32,
                        t.glass_btn_tint,
                        20,
                        46,
                        t.glass_btn_border.with_alpha(68),
                        Rgba8::rgba(0, 0, 0, 0),
                    );
                } else if is_hov {
                    c.fill_rounded_rect(row_r, s(6) as f32, t.row_hover);
                }

                if is_sel {
                    c.draw_text(
                        "\u{E73E}",
                        f.icon_sm,
                        t.accent,
                        TrayRect::new(row_r.x + s(4), row_r.y + s(2), s(16), s(18)),
                        DT_CENTER.0,
                    );
                }

                let tag_w = s(76);
                let tag_h = s(16);
                let tag_r = TrayRect::new(row_r.right() - tag_w - s(6), row_r.y + s(3), tag_w, tag_h);
                draw_tag_pill(c, f, t, tag_r, preset.tag, i == 0, s);

                c.draw_text(
                    preset.short_name,
                    f.small,
                    if is_sel { t.text_primary } else { t.text_secondary },
                    TrayRect::new(
                        row_r.x + s(22),
                        row_r.y + s(2),
                        (tag_r.x - (row_r.x + s(26))).max(40),
                        s(18),
                    ),
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );

                let status_sub = if installed {
                    format!("{} · Installed", preset.size_label)
                } else {
                    format!("{} · Click to install", preset.size_label)
                };
                c.draw_text(
                    &status_sub,
                    f.micro,
                    if installed { t.text_muted } else { t.accent },
                    TrayRect::new(
                        row_r.x + s(22),
                        row_r.y + s(19),
                        row_r.width - s(28),
                        s(15),
                    ),
                    DT_LEFT.0 | DT_END_ELLIPSIS.0,
                );
            }
        }

        c.clip_rect = None;
    }
}

fn draw_tag_pill<F: Fn(i32) -> i32>(
    c: &mut FrostedCanvas,
    f: &Fonts,
    t: &PopupTheme,
    rect: TrayRect,
    label: &str,
    accent_highlight: bool,
    s: F,
) {
    if accent_highlight {
        c.fill_glass_pill(
            rect,
            s(5) as f32,
            t.glass_btn_tint,
            22,
            48,
            t.glass_btn_border.with_alpha(80),
            Rgba8::rgba(0, 0, 0, 0),
        );
    } else {
        c.fill_rounded_rect(rect, s(5) as f32, t.card_bg);
        c.stroke_rounded_rect(rect, s(5) as f32, 1.0, t.divider);
    }
    c.draw_text(
        label,
        f.micro,
        if accent_highlight { t.text_primary } else { t.text_secondary },
        rect,
        DT_CENTER.0,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_trigger_row<F: Fn(i32) -> i32>(
    c: &mut FrostedCanvas,
    f: &Fonts,
    t: &PopupTheme,
    rect: TrayRect,
    icon: &str,
    label: &str,
    value: &str,
    active: bool,
    hovered: bool,
    s: F,
) {
    if active {
        c.fill_glass_pill(
            rect,
            s(6) as f32,
            t.glass_btn_tint,
            14,
            34,
            t.glass_btn_border.with_alpha(54),
            Rgba8::rgba(0, 0, 0, 0),
        );
    } else if hovered {
        c.fill_rounded_rect(rect, s(6) as f32, t.row_hover);
    }
    c.draw_text(
        icon,
        f.icon_sm,
        if active { t.accent } else { t.text_secondary },
        TrayRect::new(rect.x + s(6), rect.y, s(18), rect.height),
        DT_CENTER.0,
    );
    c.draw_text(
        label,
        f.body,
        t.text_primary,
        TrayRect::new(rect.x + s(28), rect.y, s(106), rect.height),
        DT_LEFT.0,
    );
    if !value.is_empty() {
        c.draw_text(
            value,
            f.micro,
            t.text_muted,
            TrayRect::new(rect.x + s(134), rect.y, rect.width - s(160), rect.height),
            DT_RIGHT.0 | DT_END_ELLIPSIS.0,
        );
    }
    // Upward chevron when closed (hints upward drawer), downward chevron when open
    c.draw_text(
        if active { "\u{E70D}" } else { "\u{E70E}" },
        f.icon_sm,
        if active { t.accent } else { t.text_secondary },
        TrayRect::new(rect.right() - s(22), rect.y, s(16), rect.height),
        DT_CENTER.0,
    );
}

fn draw_list_scrollbar<F: Fn(i32) -> i32>(
    c: &mut FrostedCanvas,
    t: &PopupTheme,
    list_rect: TrayRect,
    total_items: usize,
    visible_items: usize,
    scroll: usize,
    s: F,
) {
    if total_items <= visible_items || visible_items == 0 {
        return;
    }
    let track_y = list_rect.y + s(4);
    let track_h = (list_rect.height - s(8)).max(12);
    let thumb_h = ((track_h as f32) * (visible_items as f32 / total_items as f32))
        .max(s(16) as f32)
        .round() as i32;
    let max_scroll = (total_items - visible_items).max(1);
    let frac = (scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
    let thumb_y = track_y + ((track_h - thumb_h) as f32 * frac).round() as i32;
    let thumb_r = TrayRect::new(list_rect.right() - s(4), thumb_y, s(3), thumb_h);
    c.fill_rounded_rect(thumb_r, s(2) as f32, t.scrollbar_thumb);
}

#[cfg(test)]
pub fn render_preview_bgra(
    is_light: bool,
    expanded: ExpandedSection,
    model_dropdown_open: bool,
    confirm_idx: Option<usize>,
) -> (i32, i32, Vec<u32>) {
    let theme = theme::build_theme(is_light, true, None);
    let cfg = AppConfig::default();
    let langs = visible_languages(&cfg.model_id, false);
    let devices = vec![AudioDeviceItem {
        index: -1,
        id: String::new(),
        name: "Default System Microphone".to_string(),
    }];
    let snap = DaemonSnapshot {
        version: config::CURRENT_VERSION.to_string(),
        state: EngineState::ReadyCached,
        model_id: cfg.model_id.clone(),
        model_name: cfg.model_name.clone(),
        language: cfg.language_code.clone(),
        typing_mode: cfg.typing_mode.as_str().to_string(),
        open_mic_mode: true,
        hotkey: cfg.global_hotkey.clone(),
        hotkey_active: Some(cfg.global_hotkey.clone()),
        hotkey_error: None,
        ram_cache_seconds: 60,
        standby_remaining_seconds: Some(42),
        worker_pid: Some(1234),
        daemon_pid: 1000,
        private_mb: 1.8,
    };

    let layout = popup_layout::build_layout(
        96,
        snap.state,
        expanded,
        langs.len(),
        0,
        true,
        devices.len(),
        0,
        model_dropdown_open,
        confirm_idx.is_some(),
    );
    let screen_dc = unsafe { GetDC(None) };
    let mut canvas = FrostedCanvas::new(screen_dc, layout.width_px, layout.height_px).unwrap();
    unsafe {
        let _ = ReleaseDC(None, screen_dc);
    }
    let fonts = Fonts::create(96);
    let progress = if expanded == ExpandedSection::None {
        0.0
    } else {
        1.0
    };
    let md_progress = if expanded == ExpandedSection::Settings && model_dropdown_open {
        1.0
    } else {
        0.0
    };
    render_popup(
        &mut canvas,
        &fonts,
        &theme,
        true,
        &layout,
        &layout,
        &snap,
        &cfg,
        expanded,
        expanded,
        progress,
        model_dropdown_open,
        md_progress,
        confirm_idx,
        &[true, false, false],
        None,
        &langs,
        0,
        false,
        &devices,
        0,
        Some(HitKind::PrimaryToggle),
        None,
    );
    (
        layout.width_px,
        layout.height_px,
        canvas.main.pixels().to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_renders_frosted_dark_and_light_preview_bgra_cleanly() {
        let (dw, dh, dark_closed) = render_preview_bgra(false, ExpandedSection::None, false, None);
        let (dw2, dh2, dark_settings) =
            render_preview_bgra(false, ExpandedSection::Settings, false, None);
        let (dw3, dh3, dark_models) =
            render_preview_bgra(false, ExpandedSection::Settings, true, None);
        let (dw4, dh4, dark_confirm) =
            render_preview_bgra(false, ExpandedSection::Settings, true, Some(1));
        let (lw, lh, light_langs) =
            render_preview_bgra(true, ExpandedSection::Languages, false, None);

        assert_eq!((dw, dh), (dw2, dh2));
        assert_eq!((dw, dh), (dw3, dh3));
        assert_eq!((dw, dh), (dw4, dh4));
        assert_eq!((dw, dh), (lw, lh));
        assert_eq!(dark_closed.len(), (dw * dh) as usize);
        assert_ne!(dark_closed, dark_settings);
        assert_ne!(dark_settings, dark_models);
        assert_ne!(dark_models, dark_confirm);

        let d_corner = *dark_closed.last().unwrap();
        let l_corner = *light_langs.last().unwrap();
        // Transparent background pass-through for native #80000000 Acrylic, plus non-empty UI pixels
        assert_eq!(d_corner, 0x0000_0000);
        assert_eq!(l_corner, 0x0000_0000);
        assert!(dark_closed.iter().any(|&p| (p >> 24) > 0));
        assert!(light_langs.iter().any(|&p| (p >> 24) > 0));
    }
}
