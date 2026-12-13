use crate::win_util::read_hkcu_dword;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    pub fn luminance(self) -> f32 {
        (0.2126 * (self.r as f32) + 0.7152 * (self.g as f32) + 0.0722 * (self.b as f32)) / 255.0
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let ch = |a: u8, b: u8| -> u8 { ((a as f32) + ((b as f32) - (a as f32)) * t).round() as u8 };
        Self {
            r: ch(self.r, other.r),
            g: ch(self.g, other.g),
            b: ch(self.b, other.b),
            a: ch(self.a, other.a),
        }
    }

    pub const fn to_colorref(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }
}

#[derive(Debug, Clone)]
pub struct PopupTheme {
    pub is_light: bool,
    pub enable_transparency: bool,
    pub acrylic_gradient_abgr: u32,
    pub bg_base: Rgba8,
    pub drawer_bg: Rgba8,
    pub drawer_border: Rgba8,
    pub drawer_scrim: Rgba8,
    pub card_bg: Rgba8,
    pub row_hover: Rgba8,
    pub segment_track: Rgba8,
    pub segment_selected_border: Rgba8,
    pub divider: Rgba8,
    pub switch_off_bg: Rgba8,
    pub switch_off_border: Rgba8,
    pub switch_knob: Rgba8,
    pub scrollbar_thumb: Rgba8,
    pub accent: Rgba8,
    pub glass_btn_tint: Rgba8,
    pub glass_btn_edge_alpha: u8,
    pub glass_btn_center_alpha: u8,
    pub glass_btn_hover_edge_alpha: u8,
    pub glass_btn_hover_center_alpha: u8,
    pub glass_btn_border: Rgba8,
    pub glass_danger_tint: Rgba8,
    pub top_sheen: Rgba8,
    pub text_primary: Rgba8,
    pub text_secondary: Rgba8,
    pub text_muted: Rgba8,
    pub danger_hover_bg: Rgba8,
    pub danger_text: Rgba8,
    pub status_idle: Rgba8,
    pub status_loading: Rgba8,
    pub status_listening: Rgba8,
    pub status_cached: Rgba8,
    pub dwm_border_colorref: u32,
}

pub fn detect_system_uses_light_theme() -> bool {
    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    if let Some(v) = read_hkcu_dword(PERSONALIZE, "SystemUsesLightTheme") {
        return v != 0;
    }
    if let Some(v) = read_hkcu_dword(PERSONALIZE, "AppsUseLightTheme") {
        return v != 0;
    }
    false
}

pub fn detect_transparency_enabled() -> bool {
    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    read_hkcu_dword(PERSONALIZE, "EnableTransparency")
        .map(|v| v != 0)
        .unwrap_or(true)
}

pub fn detect_accent_color() -> Option<Rgba8> {
    const DWM: &str = r"Software\Microsoft\Windows\DWM";
    let abgr = read_hkcu_dword(DWM, "AccentColor")?;
    let r = (abgr & 0xFF) as u8;
    let g = ((abgr >> 8) & 0xFF) as u8;
    let b = ((abgr >> 16) & 0xFF) as u8;
    Some(Rgba8::rgb(r, g, b))
}

fn adjust_accent(raw: Rgba8, is_light: bool) -> Rgba8 {
    let lum = raw.luminance();
    if is_light {
        if lum > 0.42 {
            raw.lerp(Rgba8::rgb(0, 40, 92), 0.38)
        } else {
            raw
        }
    } else if lum < 0.42 {
        raw.lerp(Rgba8::rgb(166, 217, 255), 0.45)
    } else {
        raw
    }
}

pub fn resolve_system_theme() -> PopupTheme {
    build_theme(
        detect_system_uses_light_theme(),
        detect_transparency_enabled(),
        detect_accent_color(),
    )
}

pub fn build_theme(is_light: bool, enable_transparency: bool, raw_accent: Option<Rgba8>) -> PopupTheme {
    if is_light {
        let accent = raw_accent
            .map(|c| adjust_accent(c, true))
            .unwrap_or(Rgba8::rgb(0, 95, 184));
        let glass_btn_tint = accent.lerp(Rgba8::rgb(255, 255, 255), 0.14);

        PopupTheme {
            is_light: true,
            enable_transparency,
            acrylic_gradient_abgr: 0xB0FC_F9F8, // ~69% pure frosted white (ABGR)
            bg_base: Rgba8::rgba(246, 246, 248, 255),
            drawer_bg: Rgba8::rgba(250, 250, 252, if enable_transparency { 232 } else { 255 }),
            drawer_border: Rgba8::rgba(0, 0, 0, 24),
            drawer_scrim: Rgba8::rgba(15, 18, 26, 36),
            card_bg: Rgba8::rgba(255, 255, 255, 120),
            row_hover: Rgba8::rgba(0, 0, 0, 12),
            segment_track: Rgba8::rgba(0, 0, 0, 14),
            segment_selected_border: Rgba8::rgba(0, 0, 0, 32),
            divider: Rgba8::rgba(0, 0, 0, 20),
            switch_off_bg: Rgba8::rgba(0, 0, 0, 22),
            switch_off_border: Rgba8::rgba(0, 0, 0, 56),
            switch_knob: Rgba8::rgb(255, 255, 255),
            scrollbar_thumb: Rgba8::rgba(0, 0, 0, 68),
            accent,
            glass_btn_tint,
            glass_btn_edge_alpha: 26,
            glass_btn_center_alpha: 62,
            glass_btn_hover_edge_alpha: 40,
            glass_btn_hover_center_alpha: 86,
            glass_btn_border: accent.with_alpha(92),
            glass_danger_tint: Rgba8::rgb(216, 52, 62),
            top_sheen: Rgba8::rgba(255, 255, 255, 150),
            text_primary: Rgba8::rgb(24, 26, 34),
            text_secondary: Rgba8::rgb(84, 91, 107),
            text_muted: Rgba8::rgb(116, 123, 140),
            danger_hover_bg: Rgba8::rgba(196, 43, 28, 30),
            danger_text: Rgba8::rgb(184, 38, 28),
            status_idle: Rgba8::rgb(122, 132, 148),
            status_loading: Rgba8::rgb(214, 142, 0),
            status_listening: Rgba8::rgb(216, 52, 62),
            status_cached: Rgba8::rgb(0, 148, 174),
            dwm_border_colorref: Rgba8::rgb(212, 212, 218).to_colorref(),
        }
    } else {
        let accent = raw_accent
            .map(|c| adjust_accent(c, false))
            .unwrap_or(Rgba8::rgb(118, 168, 255));
        let glass_btn_tint = accent.lerp(Rgba8::rgb(160, 176, 205), 0.18);

        PopupTheme {
            is_light: false,
            enable_transparency,
            acrylic_gradient_abgr: 0x8000_0000, // Exact Windhawk TintedGlass #80000000
            bg_base: Rgba8::rgba(14, 14, 16, 255), // Opaque fallback only
            drawer_bg: Rgba8::rgba(10, 10, 12, if enable_transparency { 218 } else { 255 }),
            drawer_border: Rgba8::rgba(255, 255, 255, 26), // #1AFFFFFF
            drawer_scrim: Rgba8::rgba(0, 0, 0, 120),
            card_bg: Rgba8::rgba(255, 255, 255, 12),
            row_hover: Rgba8::rgba(255, 255, 255, 20),
            segment_track: Rgba8::rgba(0, 0, 0, 72),
            segment_selected_border: Rgba8::rgba(255, 255, 255, 44),
            divider: Rgba8::rgba(255, 255, 255, 26), // #1AFFFFFF
            switch_off_bg: Rgba8::rgba(255, 255, 255, 20),
            switch_off_border: Rgba8::rgba(255, 255, 255, 62),
            switch_knob: Rgba8::rgb(243, 245, 250),
            scrollbar_thumb: Rgba8::rgba(255, 255, 255, 72),
            accent,
            glass_btn_tint,
            glass_btn_edge_alpha: 34,
            glass_btn_center_alpha: 74,
            glass_btn_hover_edge_alpha: 52,
            glass_btn_hover_center_alpha: 104,
            glass_btn_border: accent.with_alpha(96),
            glass_danger_tint: Rgba8::rgb(235, 78, 88),
            top_sheen: Rgba8::rgba(255, 255, 255, 26),
            text_primary: Rgba8::rgb(243, 245, 250),
            text_secondary: Rgba8::rgb(178, 184, 200),
            text_muted: Rgba8::rgb(133, 140, 160),
            danger_hover_bg: Rgba8::rgba(235, 78, 88, 44),
            danger_text: Rgba8::rgb(255, 140, 146),
            status_idle: Rgba8::rgb(148, 158, 174),
            status_loading: Rgba8::rgb(255, 192, 48),
            status_listening: Rgba8::rgb(235, 78, 88),
            status_cached: Rgba8::rgb(64, 208, 230),
            dwm_border_colorref: Rgba8::rgb(42, 42, 46).to_colorref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_builds_distinct_frosted_dark_and_light_palettes() {
        let dark = build_theme(false, true, None);
        let light = build_theme(true, true, None);

        assert!(!dark.is_light);
        assert!(light.is_light);
        assert_eq!(dark.acrylic_gradient_abgr, 0x8000_0000);
        assert_eq!(light.acrylic_gradient_abgr, 0xB0FC_F9F8);
        assert!(dark.bg_base.luminance() < 0.15);
        assert!(light.bg_base.luminance() > 0.85);
        assert!(dark.text_primary.luminance() > 0.85);
        assert!(light.text_primary.luminance() < 0.15);
        assert!(dark.glass_btn_center_alpha > dark.glass_btn_edge_alpha);
        assert!(light.glass_btn_center_alpha > light.glass_btn_edge_alpha);

        let opaque = build_theme(false, false, Some(Rgba8::rgb(40, 80, 220)));
        assert_eq!(opaque.bg_base.a, 255);
        assert_eq!(opaque.drawer_bg.a, 255);
    }
}
