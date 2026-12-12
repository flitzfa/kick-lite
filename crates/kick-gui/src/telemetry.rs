//! Animated Binary Telemetry canvas widget:
//! - `ScopeCanvas`: obsidian scientific oscilloscope with 1px ruler ticks, dashed crosshairs,
//!   circular reticle, and multi-layer spectral waveform.

use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry, LineDash, Path, Stroke};
use iced::{Color, Point, Rectangle, Renderer, Theme};

use crate::theme;

/// Animated scientific oscilloscope & conformal reticle for idle / audio-only viewport.
pub struct ScopeCanvas {
    pub elapsed_s: f32,
    pub audio_active: bool,
}

impl<Message> canvas::Program<Message> for ScopeCanvas {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        // Workaround for upstream `iced_tiny_skia 0.13.0` bug (`lib.rs:158` & `layer.rs:233`):
        // `Frame::new` stores `clip_bounds` at `(0, 0, size)` without the canvas's `(bounds.x, bounds.y)`
        // offset, then intersects untransformed `clip_bounds` against transformed window coords,
        // slicing off the bottom `bounds.y` pixels of any canvas below the top bar. Expanding the
        // frame clip size by `(bounds.x, bounds.y)` while drawing strictly within `bounds.size()`
        // makes both damage tracking and `clip_mask` cover 100% of the canvas.
        let clip_size = iced::Size::new(bounds.x + bounds.width, bounds.y + bounds.height);
        let mut frame = Frame::new(renderer, clip_size);
        let w = bounds.width;
        let h = bounds.height;
        if w < 32.0 || h < 32.0 {
            return vec![frame.into_geometry()];
        }
        let cx = w * 0.5;
        let cy = h * 0.5;
        let t = self.elapsed_s;

        // 1. Pure obsidian void background
        frame.fill_rectangle(Point::ORIGIN, bounds.size(), theme::BG_VOID);

        // 2. Perimeter 1px ruler ticks batched into a single crisp Path
        let ticks_path = Path::new(|b| {
            let mut x = 16.0;
            let mut idx = 1usize;
            while x < w - 12.0 {
                let len = if idx % 4 == 0 { 8.0 } else { 4.0 };
                b.move_to(Point::new(x, 0.0));
                b.line_to(Point::new(x, len));
                b.move_to(Point::new(x, h));
                b.line_to(Point::new(x, h - len));
                x += 16.0;
                idx += 1;
            }

            let mut y = 16.0;
            let mut idy = 1usize;
            while y < h - 12.0 {
                let len = if idy % 4 == 0 { 8.0 } else { 4.0 };
                b.move_to(Point::new(0.0, y));
                b.line_to(Point::new(len, y));
                b.move_to(Point::new(w, y));
                b.line_to(Point::new(w - len, y));
                y += 16.0;
                idy += 1;
            }
        });
        frame.stroke(
            &ticks_path,
            Stroke::default().with_color(theme::BORDER_TICK).with_width(1.0),
        );

        // 3. Dashed crosshair axes (2px dash, 4px gap) + inner dashed reticle
        let dash_stroke = Stroke {
            style: canvas::Style::Solid(theme::BORDER_HAIRLINE),
            width: 1.0,
            line_dash: LineDash {
                segments: &[2.0, 4.0],
                offset: 0,
            },
            ..Stroke::default()
        };
        let crosshairs = Path::new(|b| {
            b.move_to(Point::new(14.0, cy));
            b.line_to(Point::new(w - 14.0, cy));
            b.move_to(Point::new(cx, 14.0));
            b.line_to(Point::new(cx, h - 14.0));
        });
        frame.stroke(&crosshairs, dash_stroke);

        // 4. Concentric circular scientific reticles (scales cleanly for both banner & full stage)
        let r_outer = (w.min(h) * 0.40).clamp(30.0, 170.0);
        let r_inner = r_outer * 0.62;
        frame.stroke(
            &Path::circle(Point::new(cx, cy), r_outer),
            Stroke::default()
                .with_color(theme::BORDER_HAIRLINE)
                .with_width(1.0),
        );
        frame.stroke(&Path::circle(Point::new(cx, cy), r_inner), dash_stroke);

        // Orbiting phase nodes on the reticle
        let angle_a = t * 0.65;
        let angle_b = -t * 0.42 + 1.8;
        let p_a = Point::new(cx + r_outer * angle_a.cos(), cy + r_outer * angle_a.sin());
        let p_b = Point::new(cx + r_inner * angle_b.cos(), cy + r_inner * angle_b.sin());
        frame.fill(&Path::circle(p_a, 2.5), theme::SPECTRAL_CYAN);
        frame.fill(&Path::circle(p_b, 2.0), theme::SPECTRAL_GREEN);

        // 5. Multi-layer spectral harmonic waveforms flowing continuously edge-to-edge
        let amp_scale = if self.audio_active { 1.35 } else { 0.95 };
        let base_amp = (h * 0.25).clamp(16.0, 48.0) * amp_scale;

        let layers: &[(Color, f32, f32, f32, f32)] = &[
            (Color { a: 0.45, ..theme::SPECTRAL_COBALT }, 1.35, 1.1, 1.4, 1.0),
            (Color { a: 0.42, ..theme::SPECTRAL_MAGENTA }, 1.85, -1.4, 0.7, 1.0),
            (Color { a: 0.65, ..theme::SPECTRAL_GREEN }, 2.25, 1.7, 0.0, 1.2),
            (Color { a: 0.92, ..theme::SPECTRAL_CYAN }, 1.65, 2.2, 2.1, 1.5),
        ];

        let step = 8.0_f32;
        for &(color, freq, speed, phase, stroke_w) in layers {
            let breathe = 0.82 + 0.18 * (t * 0.85 + phase).sin();
            let path = Path::new(|b| {
                let mut px = 16.0;
                let mut first = true;
                while px <= w - 16.0 {
                    let norm = ((px - 16.0) / (w - 32.0).max(1.0)).clamp(0.0, 1.0);
                    // Gentle edge taper (never collapses to flat static lines at the ends)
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
                    if first {
                        b.move_to(Point::new(px, py));
                        first = false;
                    } else {
                        b.line_to(Point::new(px, py));
                    }
                    px += step;
                }
            });
            frame.stroke(&path, Stroke::default().with_color(color).with_width(stroke_w));
        }

        vec![frame.into_geometry()]
    }
}
