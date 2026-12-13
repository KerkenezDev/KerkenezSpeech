use crate::config::AVAILABLE_MODELS;
use crate::daemon::lifecycle::EngineState;

pub const POPUP_DIP_WIDTH: i32 = 312;
pub const CACHE_PRESETS: &[(i32, &str)] = &[
    (0, "0s"),
    (30, "30s"),
    (60, "1m"),
    (300, "5m"),
    (-1, "∞"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrayRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl TrayRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub const fn contains(self, px: i32, py: i32) -> bool {
        self.width > 0
            && self.height > 0
            && px >= self.x
            && px < self.right()
            && py >= self.y
            && py < self.bottom()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExpandedSection {
    #[default]
    None,
    Languages,
    Microphones,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    PrimaryToggle,
    ModeRealtime,
    ModeSentence,
    OpenMicToggle,
    UnloadModel,
    SecLanguages,
    LangRow(usize),
    LangShowAll,
    SecMicrophones,
    MicRow(usize),
    SecSettings,
    HotkeyCycle,
    CacheOption(i32),
    AutoStartToggle,
    TrailingSpaceToggle,
    ClipboardToggle,
    OpenLog,
    ModelDropdownToggle,
    ModelDropdownBackdrop,
    ModelRow(usize),
    ModelInstallConfirm,
    ModelInstallCancel,
    DrawerClose,
    DrawerBackdrop,
    FooterConfig,
    FooterExit,
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub kind: HitKind,
    pub bounds: TrayRect,
}

#[derive(Debug, Clone)]
pub struct PopupLayout {
    pub width_px: i32,
    pub height_px: i32,
    pub header_rect: TrayRect,
    pub unload_rect: Option<TrayRect>,
    pub primary_rect: TrayRect,
    pub segment_track_rect: TrayRect,
    pub mode_realtime_rect: TrayRect,
    pub mode_sentence_rect: TrayRect,
    pub open_mic_rect: TrayRect,
    pub open_mic_switch_rect: TrayRect,
    pub divider1_y: i32,

    // Stationary trigger rows & footer
    pub sec_languages_rect: TrayRect,
    pub sec_microphones_rect: TrayRect,
    pub sec_settings_rect: TrayRect,
    pub divider2_y: i32,
    pub footer_config_rect: TrayRect,
    pub footer_exit_rect: TrayRect,

    // Upper overlay drawer (slides up over upper stage, never moves triggers)
    pub drawer_rect: TrayRect,
    pub drawer_header_rect: TrayRect,
    pub drawer_close_rect: TrayRect,
    pub drawer_list_rect: Option<TrayRect>,
    pub lang_show_all_rect: Option<TrayRect>,
    pub settings_hotkey_rect: Option<TrayRect>,
    pub settings_cache_label_rect: Option<TrayRect>,
    pub settings_cache_rects: Vec<(i32, &'static str, TrayRect)>,
    pub settings_autostart_rect: Option<(TrayRect, TrayRect)>,
    pub settings_trailing_rect: Option<(TrayRect, TrayRect)>,
    pub settings_clipboard_rect: Option<(TrayRect, TrayRect)>,
    pub settings_log_rect: Option<TrayRect>,
    pub settings_model_rect: Option<TrayRect>,

    // Downward-expanding model selector dropdown below More Settings
    pub model_dropdown_rect: TrayRect,
    pub model_row_rects: Vec<TrayRect>,
    pub model_confirm_btn_rect: TrayRect,
    pub model_cancel_btn_rect: TrayRect,

    pub list_row_height: i32,
    pub visible_list_rows: usize,
    pub hit_regions: Vec<HitRegion>,
}

impl PopupLayout {
    pub fn hit_test(&self, px: i32, py: i32) -> Option<HitKind> {
        self.hit_regions
            .iter()
            .rev()
            .find(|r| r.bounds.contains(px, py))
            .map(|r| r.kind)
    }
}

pub fn scale_dip(dip: i32, dpi: i32) -> i32 {
    ((dip as f64) * (dpi.max(96) as f64) / 96.0).round() as i32
}

pub fn compute_popup_bounds(
    anchor_x: i32,
    anchor_y: i32,
    width_px: i32,
    height_px: i32,
    work_area: TrayRect,
    margin_px: i32,
    pinned_bottom_y: Option<i32>,
) -> TrayRect {
    let max_w = (work_area.width - margin_px * 2).max(1);
    let max_h = (work_area.height - margin_px * 2).max(1);
    let w = width_px.min(max_w);
    let h = height_px.min(max_h);

    let min_x = work_area.x + margin_px;
    let max_x = (work_area.right() - margin_px - w).max(min_x);
    let x = (anchor_x - w / 2).clamp(min_x, max_x);

    let min_y = work_area.y + margin_px;
    let max_y = (work_area.bottom() - margin_px - h).max(min_y);

    let y = if let Some(pinned) = pinned_bottom_y {
        (pinned - h).clamp(min_y, max_y)
    } else if anchor_y - margin_px - h >= min_y {
        (anchor_y - margin_px - h).clamp(min_y, max_y)
    } else if anchor_y + margin_px + h <= work_area.bottom() - margin_px {
        (anchor_y + margin_px).clamp(min_y, max_y)
    } else {
        max_y
    };

    TrayRect::new(x, y, w, h)
}

#[allow(clippy::too_many_arguments)]
pub fn build_layout(
    dpi: i32,
    state: EngineState,
    expanded: ExpandedSection,
    lang_count: usize,
    lang_scroll: usize,
    show_all_langs_toggle: bool,
    mic_count: usize,
    mic_scroll: usize,
    model_dropdown_open: bool,
    model_confirm_open: bool,
) -> PopupLayout {
    let s = |d: i32| scale_dip(d, dpi);
    let width_px = s(POPUP_DIP_WIDTH);
    let pad_x = s(12);
    let inner_w = width_px - pad_x * 2;
    let card_x = s(8);
    let card_w = width_px - s(16);

    let mut hit_regions = Vec::with_capacity(38);
    let mut y = s(10);

    // 1. Fixed-height Header (with optional Unload pill on the right when ReadyCached)
    let header_rect = TrayRect::new(card_x, y, card_w, s(42));
    let unload_rect = if state == EngineState::ReadyCached {
        let uw = s(64);
        let uh = s(22);
        let r = TrayRect::new(
            header_rect.right() - uw - s(6),
            header_rect.y + (header_rect.height - uh) / 2,
            uw,
            uh,
        );
        hit_regions.push(HitRegion {
            kind: HitKind::UnloadModel,
            bounds: r,
        });
        Some(r)
    } else {
        None
    };
    y += header_rect.height + s(6);

    // 2. Primary Start / Stop Button
    let primary_rect = TrayRect::new(pad_x, y, inner_w, s(38));
    hit_regions.push(HitRegion {
        kind: HitKind::PrimaryToggle,
        bounds: primary_rect,
    });
    y += primary_rect.height + s(8);

    // 3. Typing Mode Segmented Control
    let seg_h = s(32);
    let segment_track_rect = TrayRect::new(pad_x, y, inner_w, seg_h);
    let seg_pad = s(3);
    let seg_half_w = (inner_w - seg_pad * 3) / 2;
    let mode_realtime_rect = TrayRect::new(
        pad_x + seg_pad,
        y + seg_pad,
        seg_half_w,
        seg_h - seg_pad * 2,
    );
    let mode_sentence_rect = TrayRect::new(
        mode_realtime_rect.right() + seg_pad,
        y + seg_pad,
        inner_w - seg_pad * 3 - seg_half_w,
        seg_h - seg_pad * 2,
    );
    hit_regions.push(HitRegion {
        kind: HitKind::ModeRealtime,
        bounds: mode_realtime_rect,
    });
    hit_regions.push(HitRegion {
        kind: HitKind::ModeSentence,
        bounds: mode_sentence_rect,
    });
    y += seg_h + s(6);

    // 4. Open Mic Row
    let open_mic_rect = TrayRect::new(card_x, y, card_w, s(30));
    let sw_w = s(34);
    let sw_h = s(17);
    let open_mic_switch_rect = TrayRect::new(
        width_px - pad_x - sw_w,
        y + (open_mic_rect.height - sw_h) / 2,
        sw_w,
        sw_h,
    );
    hit_regions.push(HitRegion {
        kind: HitKind::OpenMicToggle,
        bounds: open_mic_rect,
    });
    y += open_mic_rect.height + s(6);

    // Divider 1 (completely fixed Y)
    let divider1_y = y;
    let mut ty = divider1_y + s(1) + s(5);

    // Stationary Trigger Rows (never shift!)
    let sec_languages_rect = TrayRect::new(card_x, ty, card_w, s(28));
    ty += sec_languages_rect.height + s(2);
    let sec_microphones_rect = TrayRect::new(card_x, ty, card_w, s(28));
    ty += sec_microphones_rect.height + s(2);
    let sec_settings_rect = TrayRect::new(card_x, ty, card_w, s(28));
    ty += sec_settings_rect.height + s(4);

    // Divider 2 (completely fixed Y)
    let divider2_y = ty;
    ty = divider2_y + s(1) + s(6);

    // Stationary Compact Footer
    let footer_h = s(28);
    let exit_w = s(88);
    let cfg_w = (inner_w - exit_w - s(6)).max(80);
    let footer_config_rect = TrayRect::new(card_x, ty, cfg_w + s(4), footer_h);
    let footer_exit_rect = TrayRect::new(width_px - card_x - exit_w, ty, exit_w, footer_h);
    let total_height_px = ty + footer_h + s(8);

    // Upper Overlay Drawer bounds (sits cleanly above divider1_y)
    let drawer_top = s(8);
    let drawer_bottom = divider1_y - s(4);
    let drawer_rect = TrayRect::new(card_x, drawer_top, card_w, (drawer_bottom - drawer_top).max(40));
    let drawer_header_rect = TrayRect::new(
        drawer_rect.x + s(6),
        drawer_rect.y + s(4),
        drawer_rect.width - s(12),
        s(26),
    );
    let close_sz = s(22);
    let drawer_close_rect = TrayRect::new(
        drawer_header_rect.right() - close_sz,
        drawer_header_rect.y + (drawer_header_rect.height - close_sz) / 2,
        close_sz,
        close_sz,
    );

    let list_row_h = s(25);
    let visible_list_rows = 5usize;

    let mut drawer_list_rect = None;
    let mut lang_show_all_rect = None;
    let mut settings_hotkey_rect = None;
    let mut settings_cache_label_rect = None;
    let mut settings_cache_rects = Vec::new();
    let mut settings_autostart_rect = None;
    let mut settings_trailing_rect = None;
    let mut settings_clipboard_rect = None;
    let mut settings_log_rect = None;
    let mut settings_model_rect = None;

    if expanded != ExpandedSection::None {
        // Block clicks from falling through to covered upper-stage buttons
        hit_regions.push(HitRegion {
            kind: HitKind::DrawerBackdrop,
            bounds: drawer_rect,
        });
        hit_regions.push(HitRegion {
            kind: HitKind::DrawerClose,
            bounds: drawer_close_rect,
        });

        let content_top = drawer_header_rect.bottom() + s(4);
        let content_x = drawer_rect.x + s(6);
        let content_w = drawer_rect.width - s(12);

        match expanded {
            ExpandedSection::Languages => {
                if show_all_langs_toggle {
                    let pill_w = s(64);
                    let pill_h = s(20);
                    let sa = TrayRect::new(
                        drawer_close_rect.x - pill_w - s(6),
                        drawer_header_rect.y + (drawer_header_rect.height - pill_h) / 2,
                        pill_w,
                        pill_h,
                    );
                    hit_regions.push(HitRegion {
                        kind: HitKind::LangShowAll,
                        bounds: sa,
                    });
                    lang_show_all_rect = Some(sa);
                }

                let vis = lang_count.clamp(1, visible_list_rows);
                let list_h = (vis as i32) * list_row_h;
                let lr = TrayRect::new(content_x, content_top, content_w, list_h);
                drawer_list_rect = Some(lr);

                let row_w = if lang_count > visible_list_rows {
                    content_w - s(8)
                } else {
                    content_w
                };
                for i in 0..vis {
                    let idx = lang_scroll + i;
                    if idx < lang_count {
                        hit_regions.push(HitRegion {
                            kind: HitKind::LangRow(idx),
                            bounds: TrayRect::new(
                                lr.x,
                                lr.y + (i as i32) * list_row_h,
                                row_w,
                                list_row_h,
                            ),
                        });
                    }
                }
            }
            ExpandedSection::Microphones => {
                let vis = mic_count.clamp(1, visible_list_rows);
                let list_h = (vis as i32) * list_row_h;
                let mr = TrayRect::new(content_x, content_top, content_w, list_h);
                drawer_list_rect = Some(mr);

                let row_w = if mic_count > visible_list_rows {
                    content_w - s(8)
                } else {
                    content_w
                };
                for i in 0..vis {
                    let idx = mic_scroll + i;
                    if idx < mic_count {
                        hit_regions.push(HitRegion {
                            kind: HitKind::MicRow(idx),
                            bounds: TrayRect::new(
                                mr.x,
                                mr.y + (i as i32) * list_row_h,
                                row_w,
                                list_row_h,
                            ),
                        });
                    }
                }
            }
            ExpandedSection::Settings => {
                // Compact Log pill inside Settings drawer header next to Close
                let log_w = s(44);
                let log_h = s(20);
                let log_r = TrayRect::new(
                    drawer_close_rect.x - log_w - s(6),
                    drawer_header_rect.y + (drawer_header_rect.height - log_h) / 2,
                    log_w,
                    log_h,
                );
                hit_regions.push(HitRegion {
                    kind: HitKind::OpenLog,
                    bounds: log_r,
                });
                settings_log_rect = Some(log_r);

                let mut sy = content_top;
                let row_h = s(20);
                let sw_w = s(28);
                let sw_h = s(14);

                let hk_r = TrayRect::new(content_x, sy, content_w, row_h);
                hit_regions.push(HitRegion {
                    kind: HitKind::HotkeyCycle,
                    bounds: hk_r,
                });
                settings_hotkey_rect = Some(hk_r);
                sy += row_h + s(2);

                // Inline RAM Cache row (label left + 5 pills right)
                let cache_row_h = s(21);
                let label_w = s(74);
                settings_cache_label_rect =
                    Some(TrayRect::new(content_x + s(4), sy, label_w, cache_row_h));

                let pills_x = content_x + label_w + s(6);
                let pills_avail = (content_w - label_w - s(8)).max(120);
                let gap = s(3);
                let n = CACHE_PRESETS.len() as i32;
                let pill_w = (pills_avail - gap * (n - 1)) / n;
                for (i, &(secs, label)) in CACHE_PRESETS.iter().enumerate() {
                    let px = pills_x + (i as i32) * (pill_w + gap);
                    let pr = TrayRect::new(px, sy + s(1), pill_w, cache_row_h - s(2));
                    hit_regions.push(HitRegion {
                        kind: HitKind::CacheOption(secs),
                        bounds: pr,
                    });
                    settings_cache_rects.push((secs, label, pr));
                }
                sy += cache_row_h + s(2);

                let mut add_toggle = |kind: HitKind| -> (TrayRect, TrayRect) {
                    let r = TrayRect::new(content_x, sy, content_w, row_h);
                    let sw = TrayRect::new(
                        r.right() - s(4) - sw_w,
                        sy + (row_h - sw_h) / 2,
                        sw_w,
                        sw_h,
                    );
                    hit_regions.push(HitRegion { kind, bounds: r });
                    sy += row_h + s(1);
                    (r, sw)
                };

                settings_autostart_rect = Some(add_toggle(HitKind::AutoStartToggle));
                settings_trailing_rect = Some(add_toggle(HitKind::TrailingSpaceToggle));
                settings_clipboard_rect = Some(add_toggle(HitKind::ClipboardToggle));

                // Model selector dropdown trigger right at the bottom of More Settings
                let model_r = TrayRect::new(
                    content_x,
                    (drawer_rect.bottom() - s(24)).max(sy + s(1)),
                    content_w,
                    s(21),
                );
                hit_regions.push(HitRegion {
                    kind: HitKind::ModelDropdownToggle,
                    bounds: model_r,
                });
                settings_model_rect = Some(model_r);
            }
            ExpandedSection::None => {}
        }
    }

    // Push stationary triggers & footer
    hit_regions.push(HitRegion {
        kind: HitKind::SecLanguages,
        bounds: sec_languages_rect,
    });
    hit_regions.push(HitRegion {
        kind: HitKind::SecMicrophones,
        bounds: sec_microphones_rect,
    });
    hit_regions.push(HitRegion {
        kind: HitKind::SecSettings,
        bounds: sec_settings_rect,
    });
    hit_regions.push(HitRegion {
        kind: HitKind::FooterConfig,
        bounds: footer_config_rect,
    });
    hit_regions.push(HitRegion {
        kind: HitKind::FooterExit,
        bounds: footer_exit_rect,
    });

    // Downward-expanding Model Selector Dropdown directly below More Settings drawer
    let md_y = drawer_rect.bottom() + s(2);
    let md_h = (total_height_px - s(8) - md_y).min(s(134));
    let model_dropdown_rect = TrayRect::new(drawer_rect.x + s(4), md_y, drawer_rect.width - s(8), md_h);

    let row_pad = s(5);
    let row_gap = s(2);
    let model_count = AVAILABLE_MODELS.len();
    let row_h = ((md_h - row_pad * 2 - row_gap * ((model_count as i32) - 1)) / (model_count as i32)).max(s(34));
    let mut model_row_rects = Vec::with_capacity(model_count);
    for i in 0..model_count {
        model_row_rects.push(TrayRect::new(
            model_dropdown_rect.x + s(5),
            model_dropdown_rect.y + row_pad + (i as i32) * (row_h + row_gap),
            model_dropdown_rect.width - s(10),
            row_h,
        ));
    }

    let btn_h = s(27);
    let btn_y = model_dropdown_rect.bottom() - s(9) - btn_h;
    let btn_gap = s(8);
    let btn_w = (model_dropdown_rect.width - s(20) - btn_gap) / 2;
    let model_confirm_btn_rect =
        TrayRect::new(model_dropdown_rect.x + s(10), btn_y, btn_w, btn_h);
    let model_cancel_btn_rect = TrayRect::new(
        model_confirm_btn_rect.right() + btn_gap,
        btn_y,
        btn_w,
        btn_h,
    );

    if expanded == ExpandedSection::Settings && model_dropdown_open {
        // Push LAST so clicks inside downward dropdown override covered lower rows
        hit_regions.push(HitRegion {
            kind: HitKind::ModelDropdownBackdrop,
            bounds: model_dropdown_rect,
        });
        if model_confirm_open {
            hit_regions.push(HitRegion {
                kind: HitKind::ModelInstallConfirm,
                bounds: model_confirm_btn_rect,
            });
            hit_regions.push(HitRegion {
                kind: HitKind::ModelInstallCancel,
                bounds: model_cancel_btn_rect,
            });
        } else {
            for (i, &r) in model_row_rects.iter().enumerate() {
                hit_regions.push(HitRegion {
                    kind: HitKind::ModelRow(i),
                    bounds: r,
                });
            }
        }
    }

    PopupLayout {
        width_px,
        height_px: total_height_px,
        header_rect,
        unload_rect,
        primary_rect,
        segment_track_rect,
        mode_realtime_rect,
        mode_sentence_rect,
        open_mic_rect,
        open_mic_switch_rect,
        divider1_y,
        sec_languages_rect,
        sec_microphones_rect,
        sec_settings_rect,
        divider2_y,
        footer_config_rect,
        footer_exit_rect,
        drawer_rect,
        drawer_header_rect,
        drawer_close_rect,
        drawer_list_rect,
        lang_show_all_rect,
        settings_hotkey_rect,
        settings_cache_label_rect,
        settings_cache_rects,
        settings_autostart_rect,
        settings_trailing_rect,
        settings_clipboard_rect,
        settings_log_rect,
        settings_model_rect,
        model_dropdown_rect,
        model_row_rects,
        model_confirm_btn_rect,
        model_cancel_btn_rect,
        list_row_height: list_row_h,
        visible_list_rows,
        hit_regions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_bounds_pins_above_taskbar_and_clamps_to_work_area() {
        let work = TrayRect::new(0, 0, 1920, 1040);
        let bounds = compute_popup_bounds(1850, 1050, 312, 319, work, 8, None);
        assert_eq!(bounds.right(), 1920 - 8);
        assert_eq!(bounds.bottom(), 1040 - 8);
    }

    #[test]
    fn triggers_and_height_never_shift_across_states_or_drawers() {
        let closed = build_layout(96, EngineState::Unloaded, ExpandedSection::None, 10, 0, true, 3, 0, false, false);
        let settings_open = build_layout(96, EngineState::ReadyCached, ExpandedSection::Settings, 10, 0, true, 3, 0, false, false);
        let model_open = build_layout(96, EngineState::ReadyCached, ExpandedSection::Settings, 10, 0, true, 3, 0, true, false);
        let confirm_open = build_layout(96, EngineState::ReadyCached, ExpandedSection::Settings, 10, 0, true, 3, 0, true, true);

        for l in [&settings_open, &model_open, &confirm_open] {
            assert_eq!(l.height_px, closed.height_px);
            assert_eq!(l.sec_languages_rect, closed.sec_languages_rect);
            assert_eq!(l.sec_microphones_rect, closed.sec_microphones_rect);
            assert_eq!(l.sec_settings_rect, closed.sec_settings_rect);
            assert_eq!(l.footer_config_rect, closed.footer_config_rect);
            assert_eq!(l.footer_exit_rect, closed.footer_exit_rect);
        }

        // Model trigger sits at bottom of Settings drawer, and dropdown expands downward below it
        let model_trigger = settings_open.settings_model_rect.unwrap();
        assert!(model_open.model_dropdown_rect.y >= model_trigger.bottom());
        assert!(model_open.model_dropdown_rect.bottom() <= model_open.height_px);

        let center = |r: TrayRect| (r.x + r.width / 2, r.y + r.height / 2);
        let (mx, my) = center(model_trigger);
        assert_eq!(model_open.hit_test(mx, my), Some(HitKind::ModelDropdownToggle));

        let (rx, ry) = center(model_open.model_row_rects[1]);
        assert_eq!(model_open.hit_test(rx, ry), Some(HitKind::ModelRow(1)));

        let (cx, cy) = center(confirm_open.model_confirm_btn_rect);
        assert_eq!(confirm_open.hit_test(cx, cy), Some(HitKind::ModelInstallConfirm));
    }
}
