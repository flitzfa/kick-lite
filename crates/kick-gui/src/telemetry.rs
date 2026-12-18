//! GPU-accelerated Binary Telemetry oscilloscope rendered via `egui::Painter` (OpenGL).

use eframe::egui::{Color32, Pos2, Rect, Shape, Stroke, Ui};

use crate::theme;

pub fn draw_scope(ui: &mut Ui, rect: Rect, elapsed_s: f32, audio_active: bool) {
    let painter = ui.painter_at(rect);
    let w = rect.width();
    let h = rect.height();
    if w < 32.0 || h < 32.0 {
        return;
    }

    let left = rect.left();
    let top = rect.top();
    let cx = rect.center().x;
    let cy = rect.center().y;
    let t = elapsed_s;

    // 1. Pure obsidian void background
    painter.rect_filled(rect, 0.0, theme::BG_VOID);

    // 2. Perimeter 1px ruler ticks
    let tick_stroke = Stroke::new(1.0_f32, theme::BORDER_TICK);
    let mut x = 16.0;
    let mut idx = 1usize;
    while x < w - 12.0 {
        let len = if idx.is_multiple_of(4) { 8.0 } else { 4.0 };
        painter.line_segment(
            [Pos2::new(left + x, top), Pos2::new(left + x, top + len)],
            tick_stroke,
        );
        painter.line_segment(
            [
                Pos2::new(left + x, top + h),
                Pos2::new(left + x, top + h - len),
            ],
            tick_stroke,
        );
        x += 18.0;
        idx += 1;
    }

    let mut y = 16.0;
    let mut idy = 1usize;
    while y < h - 12.0 {
        let len = if idy.is_multiple_of(4) { 8.0 } else { 4.0 };
        painter.line_segment(
            [Pos2::new(left, top + y), Pos2::new(left + len, top + y)],
            tick_stroke,
        );
        painter.line_segment(
            [
                Pos2::new(left + w, top + y),
                Pos2::new(left + w - len, top + y),
            ],
            tick_stroke,
        );
        y += 18.0;
        idy += 1;
    }

    // 3. Crosshair axes + concentric scientific reticles (GPU-accelerated, zero CPU lag)
    let hairline = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0x30, 0x30, 0x38, 130));
    painter.line_segment(
        [Pos2::new(left + 14.0, cy), Pos2::new(left + w - 14.0, cy)],
        hairline,
    );
    painter.line_segment(
        [Pos2::new(cx, top + 14.0), Pos2::new(cx, top + h - 14.0)],
        hairline,
    );

    let r_outer = (w.min(h) * 0.40).clamp(30.0, 170.0);
    let r_inner = r_outer * 0.62;
    painter.circle_stroke(Pos2::new(cx, cy), r_outer, hairline);
    painter.circle_stroke(
        Pos2::new(cx, cy),
        r_inner,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0x28, 0x28, 0x30, 110)),
    );

    // Orbiting phase nodes
    let angle_a = t * 0.65;
    let angle_b = -t * 0.42 + 1.8;
    let p_a = Pos2::new(cx + r_outer * angle_a.cos(), cy + r_outer * angle_a.sin());
    let p_b = Pos2::new(cx + r_inner * angle_b.cos(), cy + r_inner * angle_b.sin());
    painter.circle_filled(p_a, 2.5, theme::SPECTRAL_CYAN);
    painter.circle_filled(p_b, 2.0, theme::SPECTRAL_GREEN);

    // 4. Multi-layer spectral harmonic waveforms flowing continuously edge-to-edge
    let amp_scale = if audio_active { 1.35 } else { 0.95 };
    let base_amp = (h * 0.25).clamp(16.0, 48.0) * amp_scale;

    let layers: &[(Color32, f32, f32, f32, f32)] = &[
        (
            Color32::from_rgba_unmultiplied(0x23, 0x5C, 0xE8, 125),
            1.35,
            1.1,
            1.4,
            1.1,
        ),
        (
            Color32::from_rgba_unmultiplied(0xD6, 0x00, 0xB2, 115),
            1.85,
            -1.4,
            0.7,
            1.1,
        ),
        (
            Color32::from_rgba_unmultiplied(0x00, 0xD2, 0x5B, 170),
            2.25,
            1.7,
            0.0,
            1.3,
        ),
        (
            Color32::from_rgba_unmultiplied(0x00, 0xCC, 0xF0, 235),
            1.65,
            2.2,
            2.1,
            1.6,
        ),
    ];

    let step = 8.0_f32;
    for &(color, freq, speed, phase, stroke_w) in layers {
        let breathe = 0.82 + 0.18 * (t * 0.85 + phase).sin();
        let mut points = Vec::with_capacity(((w / step) as usize) + 2);
        let mut px = 16.0;
        while px <= w - 16.0 {
            let norm = ((px - 16.0) / (w - 32.0).max(1.0)).clamp(0.0, 1.0);
            let edge_l = (norm / 0.06).clamp(0.0, 1.0);
            let edge_r = ((1.0 - norm) / 0.06).clamp(0.0, 1.0);
            let env = (0.35 + 0.65 * (norm * std::f32::consts::PI).sin().max(0.0))
                * edge_l.min(edge_r);
            let w1 = (norm * freq * std::f32::consts::TAU + t * speed + phase).sin();
            let w2 = (norm * (freq * 2.15) * std::f32::consts::TAU - t * (speed * 0.85)
                + phase * 0.5)
                .cos()
                * 0.42;
            let py = cy + (w1 + w2) * base_amp * env * breathe;
            points.push(Pos2::new(left + px, py));
            px += step;
        }
        painter.add(Shape::line(points, Stroke::new(stroke_w, color)));
    }
}
