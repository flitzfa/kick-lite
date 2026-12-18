//! Binary Telemetry Obsidian HUD design system for `egui`.
//! Zero rounded corners (`0px`), crisp 1px hairlines, pure `#000000` void, and spectral accents.

use std::sync::Arc;

use eframe::egui::{
    self, Button, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame, Margin,
    Response, RichText, Stroke, Ui, Visuals,
};

// --- Surfaces ---
pub const BG_VOID: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
pub const BG_PANEL: Color32 = Color32::from_rgb(0x0B, 0x0B, 0x0D);
pub const BG_CARD: Color32 = Color32::from_rgb(0x12, 0x12, 0x16);
pub const BG_CONTROL: Color32 = Color32::from_rgb(0x16, 0x16, 0x1B);
pub const BG_CONTROL_HOVER: Color32 = Color32::from_rgb(0x1F, 0x1F, 0x26);

// --- Hairline Borders ---
pub const BORDER_HAIRLINE: Color32 = Color32::from_rgb(0x1D, 0x1D, 0x22);
pub const BORDER_TICK: Color32 = Color32::from_rgb(0x30, 0x30, 0x38);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x45, 0x45, 0x50);
pub const BORDER_ACTIVE: Color32 = Color32::from_rgb(0xF4, 0xF4, 0xF6);

// --- Text ---
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF4, 0xF4, 0xF6);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xA0, 0xA0, 0xAA);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x6A, 0x6A, 0x74);
pub const TEXT_DISABLED: Color32 = Color32::from_rgb(0x45, 0x45, 0x4E);

// --- Spectral Accents ---
pub const SPECTRAL_CYAN: Color32 = Color32::from_rgb(0x00, 0xCC, 0xF0);
pub const SPECTRAL_GREEN: Color32 = Color32::from_rgb(0x00, 0xD2, 0x5B);
pub const SPECTRAL_YELLOW: Color32 = Color32::from_rgb(0xEE, 0xD4, 0x00);
#[allow(dead_code)]
pub const SPECTRAL_ORANGE: Color32 = Color32::from_rgb(0xF0, 0x73, 0x00);
pub const SPECTRAL_MAGENTA: Color32 = Color32::from_rgb(0xD6, 0x00, 0xB2);
#[allow(dead_code)]
pub const SPECTRAL_COBALT: Color32 = Color32::from_rgb(0x23, 0x5C, 0xE8);
pub const SPECTRAL_RED: Color32 = Color32::from_rgb(0xE8, 0x30, 0x30);

pub fn apply_theme(ctx: &egui::Context) {
    // Load crisp Windows native Segoe UI & Consolas when available, keeping egui fallbacks.
    let mut fonts = FontDefinitions::default();
    #[cfg(windows)]
    {
        if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
            fonts
                .font_data
                .insert("segoe_ui".into(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "segoe_ui".into());
        }
        if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
            fonts
                .font_data
                .insert("consolas".into(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, "consolas".into());
        }
    }
    ctx.set_fonts(fonts);

    ctx.options_mut(|o| o.theme_preference = egui::ThemePreference::Dark);
    ctx.set_theme(egui::Theme::Dark);

    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_VOID;
    visuals.window_fill = BG_PANEL;
    visuals.extreme_bg_color = BG_CONTROL;
    visuals.faint_bg_color = BG_CARD;
    visuals.code_bg_color = BG_VOID;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(0x00, 0xCC, 0xF0, 50);
    visuals.selection.stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);

    let zero = CornerRadius::ZERO;
    visuals.window_corner_radius = zero;
    visuals.menu_corner_radius = zero;

    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_HAIRLINE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = zero;

    visuals.widgets.inactive.bg_fill = BG_CONTROL;
    visuals.widgets.inactive.weak_bg_fill = BG_CONTROL;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_HAIRLINE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = zero;

    visuals.widgets.hovered.bg_fill = BG_CONTROL_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_CONTROL_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = zero;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = BG_VOID;
    visuals.widgets.active.weak_bg_fill = BG_VOID;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
    visuals.widgets.active.corner_radius = zero;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = BG_CARD;
    visuals.widgets.open.weak_bg_fill = BG_CARD;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = zero;

    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.bar_inner_margin = 4.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.spacing.scroll.floating = false;
    ctx.set_style(style);
}

pub fn mono(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).monospace().size(size).color(color)
}

pub fn mono_bold(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text)
        .monospace()
        .strong()
        .size(size)
        .color(color)
}

pub fn hud_button(ui: &mut Ui, label: &str, active: bool) -> Response {
    hud_button_impl(ui, None, label, 11.0, active, false)
}

pub fn hud_button_sized(
    ui: &mut Ui,
    size: impl Into<egui::Vec2>,
    label: &str,
    font_size: f32,
    muted: bool,
) -> Response {
    hud_button_impl(ui, Some(size.into()), label, font_size, false, muted)
}

fn hud_button_impl(
    ui: &mut Ui,
    size: Option<egui::Vec2>,
    label: &str,
    font_size: f32,
    active: bool,
    muted: bool,
) -> Response {
    let (fill, stroke_col, txt_col) = if active {
        (BG_VOID, BORDER_ACTIVE, SPECTRAL_CYAN)
    } else if muted {
        (BG_CONTROL, BORDER_HAIRLINE, TEXT_SECONDARY)
    } else {
        (BG_CONTROL, BORDER_HAIRLINE, TEXT_PRIMARY)
    };
    let resp = ui
        .scope(|ui| {
            let w = &mut ui.visuals_mut().widgets;
            w.inactive.weak_bg_fill = fill;
            w.inactive.bg_fill = fill;
            w.inactive.bg_stroke = Stroke::new(1.0_f32, stroke_col);
            w.hovered.weak_bg_fill = BG_CONTROL_HOVER;
            w.hovered.bg_fill = BG_CONTROL_HOVER;
            w.hovered.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
            w.hovered.expansion = 0.0;
            w.active.weak_bg_fill = BG_VOID;
            w.active.bg_fill = BG_VOID;
            w.active.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
            w.active.expansion = 0.0;

            let text = if muted {
                mono(label, font_size, txt_col)
            } else {
                mono_bold(label, font_size, txt_col)
            };
            let btn = Button::new(text).corner_radius(CornerRadius::ZERO);
            if let Some(sz) = size {
                ui.add_sized(sz, btn)
            } else {
                ui.add(btn)
            }
        })
        .inner;
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn primary_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    primary_button_impl(ui, None, label, enabled)
}

pub fn primary_button_sized(
    ui: &mut Ui,
    size: impl Into<egui::Vec2>,
    label: &str,
    enabled: bool,
) -> Response {
    primary_button_impl(ui, Some(size.into()), label, enabled)
}

fn primary_button_impl(
    ui: &mut Ui,
    size: Option<egui::Vec2>,
    label: &str,
    enabled: bool,
) -> Response {
    let resp = ui
        .scope(|ui| {
            let w = &mut ui.visuals_mut().widgets;
            if enabled {
                w.inactive.weak_bg_fill = TEXT_PRIMARY;
                w.inactive.bg_fill = TEXT_PRIMARY;
                w.inactive.bg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
                w.hovered.weak_bg_fill = SPECTRAL_CYAN;
                w.hovered.bg_fill = SPECTRAL_CYAN;
                w.hovered.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
                w.hovered.expansion = 0.0;
                w.active.weak_bg_fill = Color32::from_rgb(0x00, 0xA8, 0xC8);
                w.active.bg_fill = Color32::from_rgb(0x00, 0xA8, 0xC8);
                w.active.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_CYAN);
                w.active.expansion = 0.0;
            } else {
                w.noninteractive.weak_bg_fill = BG_CONTROL;
                w.noninteractive.bg_fill = BG_CONTROL;
                w.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_TICK);
                w.inactive.weak_bg_fill = BG_CONTROL;
                w.inactive.bg_fill = BG_CONTROL;
                w.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_TICK);
            }
            let txt_col = if enabled { BG_VOID } else { TEXT_MUTED };
            let btn = Button::new(mono_bold(label, 11.0, txt_col)).corner_radius(CornerRadius::ZERO);
            ui.add_enabled_ui(enabled, |ui| {
                if let Some(sz) = size {
                    ui.add_sized(sz, btn)
                } else {
                    ui.add(btn)
                }
            })
            .inner
        })
        .inner;
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Sharp 0px Binary Telemetry volume slider (replaces egui's default round knob).
pub fn hud_slider(ui: &mut Ui, value: &mut f64, width: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 20.0), egui::Sense::click_and_drag());
    let mut changed = false;
    if (resp.clicked() || resp.dragged())
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let t = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let new_val = (t as f64 * 100.0).round();
        if (new_val - *value).abs() >= 0.5 {
            *value = new_val;
            changed = true;
        }
    }

    let painter = ui.painter();
    let track_h = 4.0_f32;
    let cy = rect.center().y;
    let track = egui::Rect::from_min_max(
        egui::pos2(rect.left(), cy - track_h * 0.5),
        egui::pos2(rect.right(), cy + track_h * 0.5),
    );
    painter.rect_filled(track, CornerRadius::ZERO, BG_CONTROL_HOVER);

    let frac = (*value as f32 / 100.0).clamp(0.0, 1.0);
    let fill_x = rect.left() + rect.width() * frac;
    let filled = egui::Rect::from_min_max(
        egui::pos2(rect.left(), cy - track_h * 0.5),
        egui::pos2(fill_x, cy + track_h * 0.5),
    );
    painter.rect_filled(filled, CornerRadius::ZERO, SPECTRAL_CYAN);

    let thumb_w = 6.0_f32;
    let thumb_h = 14.0_f32;
    let tx = fill_x.clamp(rect.left() + thumb_w * 0.5, rect.right() - thumb_w * 0.5);
    let thumb = egui::Rect::from_center_size(egui::pos2(tx, cy), egui::vec2(thumb_w, thumb_h));
    let thumb_col = if resp.hovered() || resp.dragged() {
        SPECTRAL_CYAN
    } else {
        TEXT_PRIMARY
    };
    painter.rect_filled(thumb, CornerRadius::ZERO, thumb_col);

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    changed
}

pub fn danger_button(ui: &mut Ui, label: &str) -> Response {
    danger_button_impl(ui, None, label)
}

pub fn danger_button_sized(ui: &mut Ui, size: impl Into<egui::Vec2>, label: &str) -> Response {
    danger_button_impl(ui, Some(size.into()), label)
}

fn danger_button_impl(ui: &mut Ui, size: Option<egui::Vec2>, label: &str) -> Response {
    let resp = ui
        .scope(|ui| {
            let w = &mut ui.visuals_mut().widgets;
            w.inactive.weak_bg_fill = BG_VOID;
            w.inactive.bg_fill = BG_VOID;
            w.inactive.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_RED);
            w.hovered.weak_bg_fill = Color32::from_rgb(0x2E, 0x0C, 0x0C);
            w.hovered.bg_fill = Color32::from_rgb(0x2E, 0x0C, 0x0C);
            w.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0xFF, 0x52, 0x52));
            w.hovered.expansion = 0.0;
            w.active.weak_bg_fill = Color32::from_rgb(0x4A, 0x10, 0x10);
            w.active.bg_fill = Color32::from_rgb(0x4A, 0x10, 0x10);
            w.active.bg_stroke = Stroke::new(1.0_f32, SPECTRAL_RED);
            w.active.expansion = 0.0;

            let btn = Button::new(mono_bold(label, 11.0, SPECTRAL_RED))
                .corner_radius(CornerRadius::ZERO);
            if let Some(sz) = size {
                ui.add_sized(sz, btn)
            } else {
                ui.add(btn)
            }
        })
        .inner;
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn signal_badge(ui: &mut Ui, label: &str, accent: Color32) {
    Frame::new()
        .fill(BG_VOID)
        .stroke(Stroke::new(1.0_f32, accent))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(mono_bold(label, 10.0, accent));
        });
}

pub fn module_card() -> Frame {
    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
        .inner_margin(Margin::same(10))
}

pub fn telemetry_box() -> Frame {
    Frame::new()
        .fill(BG_VOID)
        .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
        .inner_margin(Margin::symmetric(8, 4))
}

pub fn draw_led(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, color);
}

pub fn parse_hex_color(hex: Option<&str>) -> Color32 {
    let Some(raw) = hex else {
        return SPECTRAL_CYAN;
    };
    let s = raw.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return SPECTRAL_CYAN;
    }
    let Ok(r) = u8::from_str_radix(&s[0..2], 16) else {
        return SPECTRAL_CYAN;
    };
    let Ok(g) = u8::from_str_radix(&s[2..4], 16) else {
        return SPECTRAL_CYAN;
    };
    let Ok(b) = u8::from_str_radix(&s[4..6], 16) else {
        return SPECTRAL_CYAN;
    };
    // Ensure legibility on pure obsidian background
    let luma = (0.299 * r as f32) + (0.587 * g as f32) + (0.114 * b as f32);
    if luma < 75.0 {
        Color32::from_rgb(
            r.saturating_add(70),
            g.saturating_add(70),
            b.saturating_add(70),
        )
    } else {
        Color32::from_rgb(r, g, b)
    }
}
