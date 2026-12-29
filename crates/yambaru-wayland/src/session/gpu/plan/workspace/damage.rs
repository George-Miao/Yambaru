//! The history image is the most recently confirmed working target. Damage
//! is evaluated against that image, not the previous attempted submission.

use std::rc::Rc;

use yambaru_core::geometry::PixelRect;
use yambaru_render::Window;
use yambaru_render::effects::{Event, WindowProgram};

use super::super::crosshair;
use super::{Image, Pixels, Receipt, panel};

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
        // Include both sides of removals, reorders and metadata-only commits.
        // The projection also supplies conservative subtree/optics extents.
        for (here, there) in [(self, prior), (prior, self)] {
            let image = &here.scene.image;
            let other = &there.scene.image;
            for (i, surface) in image.surfaces.iter().enumerate() {
                // Scrolling across a clipped surface can change the sampled
                // texels without changing the commit or the visible rectangle.
                if other.surfaces.get(i) != Some(surface)
                    || here.scene.samples[i].source != there.scene.samples[i].source
                {
                    damage.rect(surface.1);
                }
            }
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
        damage.area
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
