use std::ptr::null_mut;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HBITMAP, HDC,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

use crate::daemon::lifecycle::EngineState;

pub struct IconSet {
    pub unloaded: HICON,
    pub loading: Option<HICON>,
    pub listening: Option<HICON>,
    pub cached: Option<HICON>,
}

unsafe impl Send for IconSet {}
unsafe impl Sync for IconSet {}

impl IconSet {
    pub fn create() -> Self {
        Self {
            unloaded: render_mic_icon(EngineState::Unloaded),
            loading: None,
            listening: None,
            cached: None,
        }
    }

    pub fn for_state(&mut self, state: EngineState) -> HICON {
        match state {
            EngineState::Unloaded => self.unloaded,
            EngineState::Loading => *self
                .loading
                .get_or_insert_with(|| render_mic_icon(EngineState::Loading)),
            EngineState::ActiveListening => *self
                .listening
                .get_or_insert_with(|| render_mic_icon(EngineState::ActiveListening)),
            EngineState::ReadyCached => *self
                .cached
                .get_or_insert_with(|| render_mic_icon(EngineState::ReadyCached)),
        }
    }

    pub fn release_transient_icons(&mut self) {
        unsafe {
            for slot in [&mut self.loading, &mut self.listening, &mut self.cached] {
                if let Some(icon) = slot.take()
                    && !icon.is_invalid()
                    && !icon.0.is_null()
                {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }
}

impl Drop for IconSet {
    fn drop(&mut self) {
        unsafe {
            if !self.unloaded.is_invalid() && !self.unloaded.0.is_null() {
                let _ = DestroyIcon(self.unloaded);
            }
            for icon in [self.loading, self.listening, self.cached].into_iter().flatten() {
                if !icon.is_invalid() && !icon.0.is_null() {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Rgba {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

impl Rgba {
    const TRANSPARENT: Self = Self { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };

    const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: 1.0,
        }
    }

    fn over(self, dst: Rgba) -> Rgba {
        let inv_a = 1.0 - self.a;
        let out_a = self.a + dst.a * inv_a;
        if out_a <= 1e-6 {
            return Rgba::TRANSPARENT;
        }
        Rgba {
            r: (self.r * self.a + dst.r * dst.a * inv_a) / out_a,
            g: (self.g * self.a + dst.g * dst.a * inv_a) / out_a,
            b: (self.b * self.a + dst.b * dst.a * inv_a) / out_a,
            a: out_a,
        }
    }
}

fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let ab_len2 = abx * abx + aby * aby;
    if ab_len2 <= 1e-8 {
        return (apx * apx + apy * apy).sqrt();
    }
    let t = ((apx * abx + apy * aby) / ab_len2).clamp(0.0, 1.0);
    let cx = ax + t * abx;
    let cy = ay + t * aby;
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

fn sample_mic_pixel(x: f32, y: f32, state: EngineState) -> Rgba {
    let (capsule_col, cradle_col, dot_col) = match state {
        EngineState::ActiveListening => (
            Rgba::rgb(255, 65, 65),
            Rgba::rgb(255, 115, 115),
            Some(Rgba::rgb(255, 235, 0)),
        ),
        EngineState::ReadyCached => (
            Rgba::rgb(0, 200, 220),
            Rgba::rgb(85, 215, 235),
            Some(Rgba::rgb(0, 255, 210)),
        ),
        EngineState::Loading => (
            Rgba::rgb(255, 185, 0),
            Rgba::rgb(255, 215, 80),
            Some(Rgba::rgb(255, 255, 110)),
        ),
        EngineState::Unloaded => (
            Rgba::rgb(215, 222, 230),
            Rgba::rgb(145, 155, 168),
            None,
        ),
    };

    let mut out = Rgba::TRANSPARENT;

    // 1. Microphone capsule (vertical rounded pill centered at x=16, y=8.5..13.5, r=4.8)
    let d_cap = dist_segment(x, y, 16.0, 8.2, 16.0, 13.8) - 4.7;
    if d_cap <= 0.0 {
        out = capsule_col.over(out);
    }

    // 2. Cradle U-arc (center=(16, 13.8), rx=8.0, ry=7.8, lower half y >= 13.8)
    let dx = (x - 16.0) / 8.0;
    let dy = (y - 13.8) / 7.8;
    let r_ell = (dx * dx + dy * dy).sqrt();
    let approx_dist_arc = (r_ell - 1.0).abs() * 7.9;
    let in_cradle_arc = y >= 13.5 && approx_dist_arc <= 1.15;

    // Round endcaps on the U-arc at (8.0, 13.8) and (24.0, 13.8)
    let d_left_cap = ((x - 8.0).powi(2) + (y - 13.8).powi(2)).sqrt();
    let d_right_cap = ((x - 24.0).powi(2) + (y - 13.8).powi(2)).sqrt();

    // Stem: (16, 21.6) to (16, 26.8)
    let d_stem = dist_segment(x, y, 16.0, 21.6, 16.0, 26.8);
    // Base: (10.5, 27.0) to (21.5, 27.0)
    let d_base = dist_segment(x, y, 10.5, 27.0, 21.5, 27.0);

    if in_cradle_arc || d_left_cap <= 1.15 || d_right_cap <= 1.15 || d_stem <= 1.15 || d_base <= 1.15 {
        out = cradle_col.over(out);
    }

    // 3. Status dot (top-right corner: center=(27.0, 5.0), r=3.2 with dark border)
    if let Some(dot) = dot_col {
        let d_dot = ((x - 27.0).powi(2) + (y - 5.0).powi(2)).sqrt();
        if d_dot <= 3.1 {
            out = dot.over(out);
        } else if d_dot <= 4.1 {
            out = Rgba::rgb(30, 30, 30).over(out);
        }
    }

    out
}

fn render_mic_icon(state: EngineState) -> HICON {
    const SIZE: usize = 32;
    const SUB: usize = 4;
    let mut pixels = vec![0u32; SIZE * SIZE];

    for py in 0..SIZE {
        for px in 0..SIZE {
            let mut sum_r = 0.0f32;
            let mut sum_g = 0.0f32;
            let mut sum_b = 0.0f32;
            let mut sum_a = 0.0f32;

            for sy in 0..SUB {
                for sx in 0..SUB {
                    let fx = px as f32 + (sx as f32 + 0.5) / SUB as f32;
                    let fy = py as f32 + (sy as f32 + 0.5) / SUB as f32;
                    let c = sample_mic_pixel(fx, fy, state);
                    sum_r += c.r * c.a;
                    sum_g += c.g * c.a;
                    sum_b += c.b * c.a;
                    sum_a += c.a;
                }
            }

            let n = (SUB * SUB) as f32;
            let a = (sum_a / n).clamp(0.0, 1.0);
            let (r, g, b) = if a > 1e-5 {
                (
                    ((sum_r / sum_a).clamp(0.0, 1.0) * 255.0).round() as u32,
                    ((sum_g / sum_a).clamp(0.0, 1.0) * 255.0).round() as u32,
                    ((sum_b / sum_a).clamp(0.0, 1.0) * 255.0).round() as u32,
                )
            } else {
                (0, 0, 0)
            };
            let alpha = (a * 255.0).round() as u32;
            pixels[py * SIZE + px] = (alpha << 24) | (r << 16) | (g << 8) | b;
        }
    }

    unsafe { create_hicon_from_bgra(SIZE as i32, SIZE as i32, &pixels) }
}

unsafe fn create_hicon_from_bgra(width: i32, height: i32, bgra: &[u32]) -> HICON {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut core::ffi::c_void = null_mut();
    let hbm_color: HBITMAP = unsafe {
        CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    }
    .unwrap_or_default();

    if hbm_color.is_invalid() || bits_ptr.is_null() {
        return HICON::default();
    }

    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u32, bgra.len());
    }

    // 1-bit zeroed AND mask (alpha channel controls transparency)
    let mask_bytes = (((width + 31) / 32) * 4 * height) as usize;
    let mask_buf = vec![0u8; mask_bytes];
    let hbm_mask: HBITMAP =
        unsafe { CreateBitmap(width, height, 1, 1, Some(mask_buf.as_ptr() as *const _)) };

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };

    let hicon = unsafe { CreateIconIndirect(&icon_info) }.unwrap_or_default();

    unsafe {
        let _ = DeleteObject(hbm_color);
        if !hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_mask);
        }
    }

    hicon
}
