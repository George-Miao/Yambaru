//! The history image is the most recently confirmed working target. Damage
//! is evaluated against that image, not the previous attempted submission.

use std::rc::Rc;

use smithay::utils::{Rectangle, Size, Transform};
use smithay::wayland::compositor::Damage;
use yambaru_core::geometry::PixelRect;
use yambaru_render::Window;
use yambaru_render::effects::{Event, WindowProgram};

use super::super::crosshair;
use super::{Image, Pixels, Receipt, panel};
use crate::session::buffer;
use crate::session::projected::Raster;

struct Bounds {
    width: i32,
    height: i32,
    area: Option<[i32; 4]>,
}

impl Bounds {
    fn add(&mut self, [left, top, right, bottom]: [i32; 4]) {
        let [l, t, r, b] = [
            left.max(0),
            top.max(0),
            right.min(self.width),
            bottom.min(self.height),
        ];
        if l >= r || t >= b {
            return;
        }
        self.area = Some(match self.area {
            Some([x, y, u, v]) => [x.min(l), y.min(t), u.max(r), v.max(b)],
            None => [l, t, r, b],
        });
    }

    // Only desktop plans carry the complete scene. Keep smaller patches:
    // copying the thin undamaged perimeter still wins at 80% coverage.
    fn repaint(self) -> Option<[i32; 4]> {
        let [l, t, r, b] = self.area?;
        let total = i64::from(self.width) * i64::from(self.height);
        let changed = i64::from(r - l) * i64::from(b - t);
        if total - changed <= total / 100 {
            Some([0, 0, self.width, self.height])
        } else {
            self.area
        }
    }

    fn rect(&mut self, pixels: Pixels) {
        let (x, y) = (pixels.loc.x, pixels.loc.y);
        self.add([
            x,
            y,
            x.saturating_add(pixels.size.w),
            y.saturating_add(pixels.size.h),
        ]);
    }

    fn window(&mut self, window: Window) {
        let [l, t, r, b] = window.bounds;
        let [x, y, u, v] = window.clip;
        let extra = if window.animation.is_some() {
            WindowProgram::SAMPLE_RADIUS + WindowProgram::EXTRA_DRAW
        } else {
            0
        };
        let pad = (f32::from(window.style.shadow) * window.scale).max(0.5) + extra as f32;
        self.add([
            (l - pad).max(x).floor() as i32,
            (t - pad).max(y).floor() as i32,
            (r + pad).min(u).ceil() as i32,
            (b + pad).min(v).ceil() as i32,
        ]);
    }
}

// Surface damage is in post-viewport logical coordinates. Buffer damage
// precedes scale and the viewport source crop. Project through the full
// snapped surface, then clip; the visible part is not a new sampling grid.
pub(super) fn project(sample: &buffer::Sample, raster: &Raster) -> Option<[i32; 4]> {
    let full = raster.full;
    let clip = raster.visible;
    let mut patch = Bounds {
        width: clip.loc.x + clip.size.w,
        height: clip.loc.y + clip.size.h,
        area: None,
    };
    // A sub-texel viewport can magnify the shader's f32 crop rounding
    // across many output pixels. Include a texel on either side, in the
    // presented orientation, and at least one physical pixel for snapping.
    let src = sample.view.src.size;
    let scale = f64::from(sample.scale);
    let dx = (full.size.w / (src.w * scale)).max(1.);
    let dy = (full.size.h / (src.h * scale)).max(1.);
    for change in sample.damage.iter() {
        let (area, source) = match *change {
            Damage::Surface(rect) => (
                rect.to_f64(),
                Rectangle::from_size(sample.view.dst.to_f64()),
            ),
            Damage::Buffer(rect) => {
                let [width, height] = sample.content.layout.size;
                let dimensions = Size::from((f64::from(width), f64::from(height)));
                // to_logical inverts quarter turns. Mirrored transforms
                // reflect about their own axes and are self-inverse.
                let crop = match sample.transform {
                    Transform::_90 => Transform::_270,
                    Transform::_270 => Transform::_90,
                    other => other,
                };
                let rect = rect.to_f64().to_logical(scale, crop, &dimensions);
                (rect, sample.view.src)
            }
        };
        let x = |u: f64| full.loc.x + (u - source.loc.x) * full.size.w / source.size.w;
        let y = |v: f64| full.loc.y + (v - source.loc.y) * full.size.h / source.size.h;
        patch.add([
            ((x(area.loc.x) - dx).floor() as i32).max(clip.loc.x),
            ((y(area.loc.y) - dy).floor() as i32).max(clip.loc.y),
            (x(area.loc.x + area.size.w) + dx).ceil() as i32,
            (y(area.loc.y + area.size.h) + dy).ceil() as i32,
        ]);
    }
    patch.area
}

impl Receipt {
    pub(super) fn damage(
        &self,
        prior: &Self,
        motion: &[PixelRect],
        shell: &Image,
    ) -> Option<[i32; 4]> {
        let size = self.scene.clip.size;
        let mut damage = Bounds {
            width: size.w,
            height: size.h,
            area: None,
        };
        for rect in motion {
            damage.add([
                rect.left.max(0) as i32,
                rect.top.max(0) as i32,
                rect.right.min(size.w.into()) as i32,
                rect.bottom.min(size.h.into()) as i32,
            ]);
        }
        // Compare each band independently. Inserting a panel must not dirty
        // the wallpaper or shift the indices of every workspace window.
        let (bottom, top) = shell.surfaces.split_at(self.below);
        let (old_bottom, old_top) = prior.shell.surfaces.split_at(prior.below);
        for (here, there) in [
            (bottom, old_bottom),
            (old_bottom, bottom),
            (top, old_top),
            (old_top, top),
        ] {
            for (i, key) in here.iter().enumerate() {
                if there.get(i) != Some(key) {
                    damage.rect(key.1);
                }
            }
        }
        // Only a receipt in the preceding attachment's unchanged range
        // can serve as the base for client damage.
        let current = &self.scene;
        let old = &prior.scene;
        for (i, &(commit, pixels)) in current.image.surfaces.iter().enumerate() {
            let Some(&(previous, before)) = old.image.surfaces.get(i) else {
                damage.rect(pixels);
                continue;
            };
            let sample = &current.samples[i];
            let last = &old.samples[i];
            if pixels == before
                && sample.source == last.source
                && sample.format == last.format
                && sample.transform == last.transform
                && sample.color == last.color
                && sample.private == last.private
            {
                // A frame callback or input update can advance the Wayland
                // commit without replacing the detached, immutable texture.
                if commit == previous || Rc::ptr_eq(&sample.texture, &last.texture) {
                    continue;
                }
                if let Some((base, patch)) = sample.patch
                    && (base..commit.serial).contains(&previous.serial)
                    && commit.epoch == previous.epoch
                    && commit.surface == previous.surface
                    && commit.generation == previous.generation
                    && sample.texture.size() == last.texture.size()
                {
                    damage.add(patch);
                    continue;
                }
            }
            // A clipped scroll can change source texels at fixed bounds.
            damage.rect(before);
            damage.rect(pixels);
        }
        for &(_, pixels) in old.image.surfaces.iter().skip(current.image.surfaces.len()) {
            damage.rect(pixels);
        }
        for (here, there) in [(self, prior), (prior, self)] {
            let image = &here.scene.image;
            let other = &there.scene.image;
            for (i, window) in here.windows.iter().enumerate() {
                if there.windows.get(i) != Some(window)
                    || window
                        .animation
                        .is_some_and(|a| a.event != Event::Stable && WindowProgram::TIME_DEPENDENT)
                {
                    damage.window(*window);
                }
            }
            if image.cross != other.cross
                && let Some(hot) = image.cross
            {
                for rect in crosshair(hot) {
                    damage.rect(rect);
                }
            }
            for (i, fill) in here.fills.iter().enumerate() {
                if there
                    .fills
                    .get(i)
                    .is_none_or(|old| old.rect != fill.rect || old.color != fill.color)
                {
                    damage.rect(fill.rect);
                }
            }
            if let Some((mark, _)) = &here.picker
                && there.picker.as_ref().is_none_or(|(old, _)| old != mark)
            {
                damage.rect(mark.area);
            }
            if let Some(upload) = &here.hud
                && there
                    .hud
                    .as_ref()
                    .is_none_or(|old| !Rc::ptr_eq(upload, old))
            {
                let [x, y] = upload.hud.origin;
                let [w, h] = upload.hud.size;
                damage.add([x, y, x + w as i32, y + h as i32]);
            }
            if here.clock != there.clock
                && let Some(seconds) = here.clock
            {
                // The renderer expands this footprint for the blur taps.
                let panel = panel([size.w as u32, size.h as u32], seconds);
                let [x, y] = panel.origin;
                let [w, h] = panel.size;
                damage.add([x, y, x + w as i32, y + h as i32]);
            }
        }
        damage.repaint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repaint_keeps_a_panel_but_drops_a_one_percent_sliver() {
        let repaint = |areas: &[[i32; 4]]| {
            let mut bounds = Bounds {
                width: 2000,
                height: 2000,
                area: None,
            };
            for &rect in areas {
                bounds.add(rect);
            }
            bounds.repaint()
        };
        assert_eq!(repaint(&[[0, -20, 2000, 0]]), None);
        let panel = [0, 21, 2000, 2000];
        assert_eq!(repaint(&[panel]), Some(panel));
        // Separate moving windows combine into one repair rectangle.
        assert_eq!(
            repaint(&[[-40, 20, 1200, 2000], [1600, 20, 2100, 2000]]),
            Some([0, 0, 2000, 2000])
        );
    }

    #[test]
    fn moving_halo_repaints_both_positions_but_not_the_adjacent_viewport() {
        let mut damage = Bounds {
            width: 960,
            height: 720,
            area: None,
        };
        let mut window = Window::plain(0, 1, [10., 20., 850., 700.]);
        window.scale = 1.5;
        window.style.shadow = 7;
        window.bounds = [-30., 60., 120., 205.];
        damage.window(window);
        assert_eq!(damage.area, Some([10, 49, 131, 216]));
        window.bounds = [628., 450., 860., 710.];
        damage.window(window);
        assert_eq!(damage.area, Some([10, 49, 850, 700]));
    }
}
