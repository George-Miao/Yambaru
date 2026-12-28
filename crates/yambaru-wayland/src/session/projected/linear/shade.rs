use std::rc::Rc;

use smithay::utils::Rectangle;
use yambaru_color::style::{Role, Style};
use yambaru_core::geometry::Rect;
use yambaru_core::presented::Fit;

use super::pixels::{Light, Plane, decode, over};
use super::{Location, Pixels, Visual, pixel};

/// Last visible body only, before any styling, backdrop, transient or HUD.
/// Keeping the original full projection avoids stretching a cropped copy on
/// close. The outgoing copy has no surface, buffer, callback or render ID.
#[derive(Clone)]
pub(in crate::session) struct Snapshot {
    pub(super) body: Rc<Plane>,
    pub(super) bounds: [f64; 4],
}

impl Snapshot {
    pub(in crate::session) fn bytes(&self) -> usize {
        size_of_val(self.body.pixels.as_slice())
    }
}

#[derive(Clone, Copy)]
pub(super) struct View {
    pub origin: Location,
    pub scale: f64,
}

impl View {
    pub fn workspace(self, outer: &Fit) -> Self {
        Self {
            origin: outer.unmap(self.origin.x, self.origin.y).into(),
            scale: self.scale * outer.scale(),
        }
    }

    pub fn rect(self, rect: Rect, crop: Pixels) -> Option<Pixels> {
        let a = (f64::from(rect.origin.x), f64::from(rect.origin.y));
        let b = (rect.right() as f64, rect.bottom() as f64);
        let edge = |p| pixel(p, self.origin, self.scale).to_i32_round::<i32>();
        let mut a = edge(a.into());
        let mut b = edge(b.into());
        a.x = a.x.max(crop.loc.x);
        a.y = a.y.max(crop.loc.y);
        b.x = b.x.min(crop.loc.x + crop.size.w);
        b.y = b.y.min(crop.loc.y + crop.size.h);
        (a.x < b.x && a.y < b.y).then(|| Rectangle::from_extremities(a, b))
    }

    pub fn bounds(self, fit: Fit) -> [f64; 4] {
        let [x, y, right, bottom] = fit.bounds();
        [
            (x - self.origin.x) * self.scale,
            (y - self.origin.y) * self.scale,
            (right - self.origin.x) * self.scale,
            (bottom - self.origin.y) * self.scale,
        ]
    }

    pub fn paint(
        self,
        dst: &mut Plane<&mut [Light]>,
        visual: &Visual,
        style: Style,
        image: &Snapshot,
        viewport: [f32; 4],
    ) {
        let fit = visual.fit;
        let Some(crop) = super::super::hard_clip(viewport, dst.area) else {
            return;
        };
        let bounds = self.bounds(fit);
        let [l, t, r, b] = bounds;
        let shade = Shade::new(style, visual.role, visual.opacity);
        if shade.opacity == 0. || r <= l || b <= t {
            return;
        }
        let pad = self.scale * shade.shadow;
        let left = crop.loc.x.max((l - pad).floor() as i32);
        let top = crop.loc.y.max((t - pad).floor() as i32);
        let right = (crop.loc.x + crop.size.w).min((r + pad).ceil() as i32);
        let bottom = (crop.loc.y + crop.size.h).min((b + pad).ceil() as i32);
        if left >= right || top >= bottom {
            return;
        }
        // Only snapshots whose shape changed on exit require resampling.
        let [u, v, end_u, end_v] = image.bounds;
        let sx = (end_u - u) / (r - l);
        let sy = (end_v - v) / (b - t);
        let resample = image.bounds != bounds;
        let inset = fit.radius().max(shade.width) * self.scale + 0.5;
        for y in top..bottom {
            let py = y as f64 + 0.5;
            let j = if resample {
                (v + (py - t) * sy).floor() as i32
            } else {
                y
            };
            let inside = py >= t + inset && py <= b - inset;
            let ly = self.origin.y + py / self.scale;
            let row = dst.row(left, y, right - left);
            for (pixel, x) in row.iter_mut().zip(left..right) {
                let px = x as f64 + 0.5;
                let i = if resample {
                    (u + (px - l) * sx).floor() as i32
                } else {
                    x
                };
                let src = image.body.sample(i, j);
                // The middle rectangle has no edge, ring or shadow work.
                let color = if inside && px >= l + inset && px <= r - inset {
                    shade.content(src)
                } else {
                    let d = fit.distance(self.origin.x + px / self.scale, ly);
                    shade.edge(src, d, self.scale)
                };
                over(pixel, color);
            }
        }
    }
}

struct Shade {
    opacity: f32,
    gain: f32,
    backdrop: f32,
    shadow: f64,
    strength: f32,
    width: f64,
    ring: Light,
}

impl Shade {
    fn new(style: Style, role: Role, opacity: f32) -> Self {
        let [r, g, b] = role.rgb();
        Self {
            opacity: opacity * (f32::from(style.opacity) / 255.),
            gain: style.gain(role),
            backdrop: f32::from(style.backdrop_dim) / 255.,
            shadow: f64::from(style.shadow),
            strength: f32::from(style.shadow_alpha) / 255.,
            width: f64::from(style.ring),
            ring: decode(u32::from_be_bytes([255, r, g, b])),
        }
    }

    fn content(&self, [r, g, b, a]: Light) -> Light {
        let k = self.gain * self.opacity;
        [
            r * k,
            g * k,
            b * k,
            (a + (1. - a) * self.backdrop) * self.opacity,
        ]
    }

    fn edge(&self, src: Light, distance: f64, scale: f64) -> Light {
        let coverage = |d: f64| (0.5 - d * scale).clamp(0., 1.) as f32;
        let body = coverage(distance);
        let inner = coverage(distance + self.width);
        // Ring, content and outside are disjoint subpixel areas. Blending the
        // ring over the whole body instead would darken antialiased edges.
        let ring = (body - inner) * self.opacity;
        let content = self.content(src);
        let mut color = std::array::from_fn(|i| inner * content[i] + ring * self.ring[i]);
        if body < 1. && self.shadow > 0. && distance < self.shadow {
            let falloff = (1. - distance.max(0.) / self.shadow) as f32;
            color[3] += (1. - body) * self.opacity * self.strength * falloff * falloff;
        }
        color
    }
}
