//! GPU-accelerated anti-aliased concentric dual progress ring rendered via
//! `gpui_kit::canvas` + `PathBuilder::stroke` with rounded line caps.
//! Outer ring = 5-hour quota; inner ring = weekly quota.

use gpui_kit::{
    canvas, point, px, App, Bounds, Hsla, IntoElement, LineCap, LineJoin, Path, PathBuilder,
    PathStyle, Pixels, StrokeOptions, Styled, Window,
};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

#[derive(Clone, Copy)]
pub struct DualRingSpec {
    pub size: f32,
    pub outer_fraction: Option<f32>,
    pub inner_fraction: Option<f32>,
    pub outer_color: Hsla,
    pub inner_color: Hsla,
    pub outer_track: Hsla,
    pub inner_track: Hsla,
    pub error: bool,
    pub error_color: Hsla,
}

pub fn dual_quota_ring(spec: DualRingSpec) -> impl IntoElement {
    let size = spec.size;
    canvas(
        move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| bounds,
        move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut App| {
            let w = bounds.size.width.as_f32();
            let h = bounds.size.height.as_f32();
            let diameter = w.min(h).max(8.0);
            let cx = bounds.origin.x.as_f32() + w * 0.5;
            let cy = bounds.origin.y.as_f32() + h * 0.5;

            let outer_stroke = (diameter * 0.13).clamp(1.5, 4.5);
            let inner_stroke = (diameter * 0.105).clamp(1.3, 3.6);
            let ring_gap = (diameter * 0.065).clamp(0.9, 2.8);
            let outer_r = (diameter - outer_stroke) * 0.5 - 0.5;
            let inner_r = (outer_r - outer_stroke * 0.5 - ring_gap - inner_stroke * 0.5).max(2.2);

            let outer_track_color = if spec.error {
                spec.error_color.opacity(0.32)
            } else {
                spec.outer_track
            };
            if let Some(p) = build_ring_path(cx, cy, outer_r, outer_stroke, 1.0) {
                window.paint_path(p, outer_track_color);
            }
            if let Some(p) = build_ring_path(cx, cy, inner_r, inner_stroke, 1.0) {
                window.paint_path(p, spec.inner_track);
            }

            if !spec.error {
                if let Some(f) = spec.outer_fraction {
                    if let Some(p) = build_ring_path(cx, cy, outer_r, outer_stroke, f) {
                        window.paint_path(p, spec.outer_color);
                    }
                }
                if let Some(f) = spec.inner_fraction {
                    if let Some(p) = build_ring_path(cx, cy, inner_r, inner_stroke, f) {
                        window.paint_path(p, spec.inner_color);
                    }
                }
            } else {
                let dot_r = (diameter * 0.065).clamp(1.1, 2.4);
                if let Some(dot) = build_ring_path(cx, cy, dot_r, dot_r * 2.0, 1.0) {
                    window.paint_path(dot, spec.error_color);
                }
            }
        },
    )
    .size(px(size))
    .flex_shrink_0()
}

fn build_ring_path(cx: f32, cy: f32, r: f32, stroke: f32, fraction: f32) -> Option<Path> {
    let f = fraction.clamp(0.0, 1.0);
    if f <= 0.005 || r <= 0.1 {
        return None;
    }

    let mut builder = PathBuilder::stroke(px(stroke)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: stroke,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }));

    let pt = |angle: f32| point(px(cx + r * angle.cos()), px(cy + r * angle.sin()));
    let radii = point(px(r), px(r));
    let start = -FRAC_PI_2;

    if f >= 0.995 {
        builder.move_to(pt(start));
        builder.arc_to(radii, px(0.0), false, true, pt(FRAC_PI_2));
        builder.arc_to(radii, px(0.0), false, true, pt(start));
        builder.close();
    } else {
        let sweep = f * TAU;
        builder.move_to(pt(start));
        if sweep <= PI {
            builder.arc_to(radii, px(0.0), false, true, pt(start + sweep));
        } else {
            // Split arcs > 180 deg at 6 o'clock to prevent degenerate arc flags in Lyon.
            builder.arc_to(radii, px(0.0), false, true, pt(FRAC_PI_2));
            builder.arc_to(radii, px(0.0), false, true, pt(start + sweep));
        }
    }

    builder.build().ok()
}
