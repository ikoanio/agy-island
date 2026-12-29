//! GPU-accelerated anti-aliased concentric dual progress ring rendered via
//! `gpui_kit::canvas` + `PathBuilder::stroke` with rounded line caps.
//! Outer ring = 5-hour quota; inner ring = weekly quota.

use gpui_kit::{
    canvas, point, px, App, Bounds, Hsla, IntoElement, LineCap, LineJoin, Path, PathBuilder,
    PathStyle, Pixels, StrokeOptions, Styled, Window,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    f32::consts::{FRAC_PI_2, PI, TAU},
};

type RingPathKey = (i32, i32, i32, i32, i32);

thread_local! {
    static RING_PATH_CACHE: RefCell<HashMap<RingPathKey, Path>> = RefCell::new(HashMap::new());
}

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

    let key: RingPathKey = (
        (cx * 4.0).round() as i32,
        (cy * 4.0).round() as i32,
        (r * 4.0).round() as i32,
        (stroke * 4.0).round() as i32,
        (f * 500.0).round() as i32,
    );
    if let Some(hit) = RING_PATH_CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return Some(hit);
    }

    let f_q = (key.4 as f32 / 500.0).clamp(0.0, 1.0);
    let mut builder = PathBuilder::stroke(px(stroke)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: stroke,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }));

    let pt = |angle: f32| point(px(cx + r * angle.cos()), px(cy + r * angle.sin()));
    let radii = point(px(r), px(r));
    let start = -FRAC_PI_2;

    if f_q >= 0.995 {
        builder.move_to(pt(start));
        builder.arc_to(radii, px(0.0), false, true, pt(FRAC_PI_2));
        builder.arc_to(radii, px(0.0), false, true, pt(start));
        builder.close();
    } else {
        let sweep = f_q * TAU;
        builder.move_to(pt(start));
        if sweep <= PI {
            builder.arc_to(radii, px(0.0), false, true, pt(start + sweep));
        } else {
            // Split arcs > 180 deg at 6 o'clock to prevent degenerate arc flags in Lyon.
            builder.arc_to(radii, px(0.0), false, true, pt(FRAC_PI_2));
            builder.arc_to(radii, px(0.0), false, true, pt(start + sweep));
        }
    }

    let path = builder.build().ok()?;
    RING_PATH_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(key, path.clone());
    });
    Some(path)
}

/// Circular progress ring around album art with optional soft halo and comet bead.
#[derive(Clone, Copy)]
pub struct CoverRingSpec {
    pub size: f32,
    pub stroke: f32,
    pub progress: f32,
    pub accent: Hsla,
    pub track: Hsla,
    pub show_bead: bool,
    pub is_dark: bool,
    pub show_glow: bool,
}

pub fn cover_progress_ring(spec: CoverRingSpec) -> impl IntoElement {
    let size = spec.size;
    canvas(
        move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| bounds,
        move |_bounds, bounds: Bounds<Pixels>, window: &mut Window, _cx: &mut App| {
            let w = bounds.size.width.as_f32();
            let h = bounds.size.height.as_f32();
            let diameter = w.min(h).max(12.0);
            let cx = bounds.origin.x.as_f32() + w * 0.5;
            let cy = bounds.origin.y.as_f32() + h * 0.5;
            let stroke = spec.stroke.max(1.2);
            let r = (diameter - stroke) * 0.5 - 0.5;

            if let Some(track) = build_ring_path(cx, cy, r, stroke, 1.0) {
                window.paint_path(track, spec.track);
            }

            let p = spec.progress.clamp(0.0, 1.0);
            if p > 0.002 {
                if spec.show_glow {
                    let halo_stroke = stroke * 2.25;
                    if let Some(halo) = build_ring_path(cx, cy, r, halo_stroke, p) {
                        window.paint_path(
                            halo,
                            spec.accent.opacity(if spec.is_dark { 0.24 } else { 0.16 }),
                        );
                    }
                }
                if let Some(arc) = build_ring_path(cx, cy, r, stroke, p) {
                    window.paint_path(arc, spec.accent);
                }
                if spec.show_bead {
                    let angle = -FRAC_PI_2 + p * TAU;
                    let bx = cx + r * angle.cos();
                    let by = cy + r * angle.sin();
                    if spec.show_glow {
                        let outer_r = stroke * 2.0;
                        if let Some(glow) = build_ring_path(bx, by, outer_r * 0.5, outer_r, 1.0) {
                            window.paint_path(
                                glow,
                                spec.accent.opacity(if spec.is_dark { 0.36 } else { 0.28 }),
                            );
                        }
                    }
                    let core_r = stroke * 0.96;
                    let core_color = if spec.is_dark {
                        Hsla {
                            h: 0.0,
                            s: 0.0,
                            l: 1.0,
                            a: 0.98,
                        }
                    } else {
                        spec.accent
                    };
                    if let Some(dot) = build_ring_path(bx, by, core_r * 0.5, core_r, 1.0) {
                        window.paint_path(dot, core_color);
                    }
                }
            }
        },
    )
    .size(px(size))
    .flex_shrink_0()
}
