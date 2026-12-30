//! Physical coverage is shared by software and GPU capture. Never use a
//! client-supplied opaque region as proof that pixels cannot be recovered.

use smithay::reexports::pixman::{Box32, Overlap, Region32};

use super::Pixels;

fn box32(rect: Pixels) -> Box32 {
    Box32 {
        x1: rect.loc.x,
        y1: rect.loc.y,
        x2: rect.loc.x + rect.size.w,
        y2: rect.loc.y + rect.size.h,
    }
}

pub(in crate::session) fn occluded(covered: &Region32, rect: Pixels) -> bool {
    covered.contains_rectangle(box32(rect)) == Overlap::In
}

// For a rounded rectangle the innermost pixel of each uncovered box is
// the one nearest its center on both axes. If even that pixel is outside
// the content, no client sample in the box can reach the capture.
pub(in crate::session) fn body_exposed(
    covered: &Region32,
    rect: Pixels,
    [l, t, r, b]: [f64; 4],
    samples: impl Fn(f64, f64) -> bool,
) -> bool {
    let nearest = |area: &Box32| {
        let x = ((l + r) * 0.5)
            .floor()
            .clamp(f64::from(area.x1), f64::from(area.x2 - 1));
        let y = ((t + b) * 0.5)
            .floor()
            .clamp(f64::from(area.y1), f64::from(area.y2 - 1));
        samples(x + 0.5, y + 0.5)
    };
    let area = box32(rect);
    match covered.contains_rectangle(area) {
        Overlap::In => false,
        Overlap::Out => nearest(&area),
        Overlap::Part => union_rect(&Region32::default(), rect)
            .subtract(covered)
            .rectangles()
            .iter()
            .any(nearest),
    }
}

pub(in crate::session) fn union_rect(region: &Region32, rect: Pixels) -> Region32 {
    region.union_rect(
        rect.loc.x,
        rect.loc.y,
        rect.size.w as u32,
        rect.size.h as u32,
    )
}

// Only fully covered physical pixels count. Keep the curved antialias
// band out of the proof, even when the implementation rounds to opacity.
// A ring is opaque independently of the contents of the subtree.
pub(in crate::session) fn solid_parts(
    [l, t, r, b]: [f64; 4],
    radius: f64,
    ring: Option<f64>,
    clip: Pixels,
    mut emit: impl FnMut(Pixels),
) {
    let radius = radius.min(0.5 * (r - l).min(b - t));
    let mut band = |l: f64, t: f64, r: f64, b: f64| {
        let (x, y) = (l.ceil() as i32, t.ceil() as i32);
        let (right, bottom) = (r.floor() as i32, b.floor() as i32);
        let x = x.max(clip.loc.x);
        let y = y.max(clip.loc.y);
        let right = right.min(clip.loc.x + clip.size.w);
        let bottom = bottom.min(clip.loc.y + clip.size.h);
        if x < right && y < bottom {
            emit(Pixels::from_extremities((x, y), (right, bottom)));
        }
    };
    if let Some(w) = ring {
        if w < 1. {
            return;
        }
        band(l + radius, t, r - radius, (t + w).min(b));
        band(l + radius, (b - w).max(t), r - radius, b);
        band(l, t + radius, (l + w).min(r), b - radius);
        band((r - w).max(l), t + radius, r, b - radius);
    } else {
        band(l + radius, t, r - radius, b);
        if radius > 0. {
            band(l, t + radius, r, b - radius);
        }
    }
}
