//! Prove which samples can contribute to the exported image in the same
//! front-to-back order used for presentation feedback. Only renderer-enforced
//! opacity counts: a client can lie about its wl_surface opaque region.

use yambaru_render::effects::WindowProgram;
use yambaru_render::{Format, Window};

use super::{Opacity, Pixels, Region32, Scene, crosshair, occluded, panel, union_rect, workspace};

impl Scene {
    pub(super) fn contributors(
        &self,
        mut windows: &[Window],
        glass: bool,
        hook: Option<&WindowProgram>,
        denied: impl Fn(usize) -> bool,
        mut visit: impl FnMut(usize),
    ) {
        let size = [self.clip.size.w as u32, self.clip.size.h as u32];
        let mut covered = Region32::default();
        if let Some(hot) = self.image.cross {
            for rect in crosshair(hot) {
                covered = union_rect(&covered, rect);
            }
        }
        for i in (0..self.samples.len()).rev() {
            if glass && i + 1 == self.overlays {
                expose_backdrop(&mut covered, size);
            }
            while windows.last().is_some_and(|w| i < w.first) {
                windows = &windows[..windows.len() - 1];
            }
            let group = windows.last().filter(|w| i < w.first + w.count);
            let blocked = denied(i);
            let mut rect = self.image.surfaces[i].1.intersection(self.clip).unwrap();
            if let Some(window) = group {
                if blocked && let Some([l, t, r, b]) = window.redaction_rect(size) {
                    if i == window.first {
                        covered = covered.union_rect(l, t, r.abs_diff(l), b.abs_diff(t));
                    }
                    continue;
                }
                if !blocked && (window.opacity == 0. || window.style.opacity == 0) {
                    continue;
                }
                let [x, y, right, bottom] = window.clip.map(|v| (v - 0.5).ceil() as i32);
                let viewport = Pixels::from_extremities((x, y), (right, bottom));
                let clipped = rect.intersection(viewport);
                if !blocked
                    && window.style.backdrop_dim == 255
                    && (window.animation.is_none() || !hook.is_some_and(WindowProgram::backdrop))
                {
                    // Full dim supplies alpha for the whole group interior,
                    // even outside the client's buffer or through ARGB holes.
                    if clipped.is_some_and(|r| !occluded(&covered, r)) {
                        visit(i);
                    }
                    if i == window.first {
                        covered = workspace::occlude(covered, window, &Opacity::Full, viewport);
                    }
                    continue;
                }
                let Some(clipped) = clipped else { continue };
                rect = clipped;
            }
            if occluded(&covered, rect) {
                continue;
            }
            if !blocked {
                visit(i);
                if !matches!(
                    self.samples[i].format,
                    Format::Xrgb8888 | Format::Xrgb2101010
                ) {
                    continue;
                }
                if let Some(window) = group {
                    if window.animation.is_none() || !hook.is_some_and(WindowProgram::backdrop) {
                        covered = workspace::occlude(covered, window, &Opacity::Full, rect);
                    }
                    continue;
                }
            }
            covered = union_rect(&covered, rect);
        }
    }
}

// Glass precedes overlays. Each exposed panel pixel reads a reduced 2x2
// block and one neighbor on each side in both blur passes. Keep coverage
// outside those taps, including when a cursor hides the entire panel.
fn expose_backdrop(covered: &mut Region32, size: [u32; 2]) {
    let pane = panel(size, 0.);
    let [x, y] = pane.origin;
    let [w, h] = pane.size;
    let visible = Region32::init_rect(x, y, w, h).subtract(covered);
    for rect in visible.rectangles() {
        let left = (rect.x1 & !1) - 2;
        let top = (rect.y1 & !1) - 2;
        let right = ((rect.x2 + 1) & !1) + 2;
        let bottom = ((rect.y2 + 1) & !1) + 2;
        let taps = Region32::init_rect(left, top, right.abs_diff(left), bottom.abs_diff(top));
        *covered = covered.subtract(&taps);
    }
}
