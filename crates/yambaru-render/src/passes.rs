use std::ops::Range;

use ash::vk;
use yambaru_color::{Kind, Target};
use yambaru_core::geometry::Magnification;

use crate::effects::{self, Panel};
use crate::scene::{Destination, clip};
use crate::window::{edges, intersect};
use crate::{Damage, DisplayCalibration, Draw, Error, Plan, Window, WindowScene};

/// Privacy is resolved once, before inspecting, retaining or recording any
/// source. A redacted placement has geometry but no texture or metadata.
pub(crate) enum Layer<'a> {
    Black(vk::Rect2D),
    Sample(Draw<'a>, vk::Rect2D),
}

/// A contiguous visible run. Admission and recording traverse the same
/// rectangles so a skipped layer never enters ownership or fence tracking.
pub(crate) struct Run {
    range: Range<usize>,
    pub rect: vk::Rect2D,
    pub window: Option<Window>,
}

pub(crate) struct Glass {
    pub rect: vk::Rect2D,
    pub constants: [f32; 8],
    pub split: usize,
}

// Privacy and slot isolation are independent of the output encoding.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audience {
    Display,
    Capture,
    Mirror,

    // Local working light at the display's SDR diffuse white, before
    // calibration, temperature, tone mapping or spatial dithering.
    Page { white: u16, backdrop: bool },
}

pub(crate) struct Scene<'a> {
    pub plan: Plan<'a>,
    pub audience: Audience,
    pub dest: Destination,
    pub glass: Option<Glass>,
    pub windows: &'a [Window],
    pub damage: Option<Damage<'a>>,
    pub repaint: vk::Rect2D,
    pub magnification: Magnification,
    pub calibration: Option<&'a DisplayCalibration>,
    denied: Vec<bool>,
}

impl<'a> Scene<'a> {
    pub fn new(plan: Plan<'a>, dest: Destination, panel: Option<Panel>) -> Result<Self, Error> {
        Self::windows(
            plan,
            dest,
            WindowScene {
                panel,
                ..Default::default()
            },
        )
    }

    pub fn windows(
        plan: Plan<'a>,
        dest: Destination,
        scene: WindowScene<'a>,
    ) -> Result<Self, Error> {
        let audience = if dest.color().is_some_and(|t| t.kind() == Kind::Capture) {
            Audience::Capture
        } else {
            Audience::Display
        };
        Self::prepare(plan, dest, scene, audience)
    }

    pub fn mirror(
        plan: Plan<'a>,
        target: Target,
        seed: u32,
        scene: WindowScene<'a>,
    ) -> Result<Self, Error> {
        if target.kind() == Kind::Capture || scene.damage.is_some() {
            return Err(Error::InvalidLayout);
        }
        Self::prepare(
            Plan {
                cursor: None,
                ..plan
            },
            Destination::Resolve { target, seed },
            scene,
            Audience::Mirror,
        )
    }

    fn prepare(
        plan: Plan<'a>,
        dest: Destination,
        scene: WindowScene<'a>,
        audience: Audience,
    ) -> Result<Self, Error> {
        let WindowScene {
            panel,
            windows,
            damage,
            magnification,
            calibration,
        } = scene;
        let target = dest.color();
        let calibration = calibration.filter(|_| target.is_some_and(|t| t.kind() == Kind::Sdr));
        let target = target.unwrap_or(Target::SDR);
        let public = audience != Audience::Display;
        if !magnification.fits(plan.size) || (public && magnification != Magnification::default()) {
            return Err(Error::InvalidLayout);
        }
        let mut end = 0;
        let mut force = Vec::new();
        for &w in windows {
            if w.first < end || w.count == 0 {
                return Err(Error::InvalidLayout);
            }
            end = w
                .first
                .checked_add(w.count)
                .filter(|&n| n <= plan.draws.len())
                .ok_or(Error::InvalidLayout)?;
            w.validate()?;
            if public && w.closing() {
                force.resize(plan.draws.len(), false);
                force[w.first..end].fill(true);
            }
        }
        let denied = if public {
            effects::redactions(plan, windows, &force)
        } else {
            Vec::new()
        };
        // Public draw geometry must be well formed even when clipped or
        // transparent. Only sampled layers need device and lease admission.
        // A redaction is geometry alone: never inspect its source metadata.
        for (index, draw) in plan.draws.iter().chain(plan.cursor.as_ref()).enumerate() {
            if denied.get(index) != Some(&true) {
                draw.validate()?;
                if !public && let crate::image::Source::Page(slot) = &*draw.texture.0 {
                    crate::page::validate(plan, windows, index, slot.transmittance())?;
                }
            }
        }
        let glass = if let Some(panel) = panel {
            let split = plan.draws.iter().take_while(|d| !d.overlay).count();
            if plan.draws[split..].iter().any(|d| !d.overlay)
                || windows
                    .iter()
                    .any(|w| w.first < split && w.first + w.count > split)
            {
                return Err(Error::InvalidLayout);
            }
            let constants = panel
                .constants(f32::from(target.white()) * 0.01)
                .ok_or(Error::InvalidLayout)?;
            clip(panel.origin, panel.size, plan.size).map(|rect| Glass {
                rect,
                constants,
                split,
            })
        } else {
            None
        };
        Ok(Self {
            plan,
            audience,
            dest,
            glass,
            windows,
            damage,
            magnification,
            calibration,
            repaint: vk::Rect2D::default().extent(vk::Extent2D {
                width: plan.size[0],
                height: plan.size[1],
            }),
            denied,
        })
    }

    /// Repaint every tap used by the current glass panel. Retained pixels
    /// already contain the previous overlays and must never feed the blur.
    pub fn retain(&mut self, compatible: bool) {
        let Some(damage) = self.damage.take().filter(|_| compatible) else {
            return;
        };
        let Some(rect) = intersect(self.repaint, damage.rect) else {
            // The prior image already includes glass, overlays and cursor.
            // Keep it as the sole input to this resolve, without reapplying
            // any of those effects or issuing zero-area attachment clears.
            self.damage = Some(damage);
            self.repaint = vk::Rect2D::default();
            self.glass = None;
            self.windows = &[];
            return;
        };
        let mut dirty = edges(rect);
        if let Some(glass) = &self.glass {
            // At half resolution the three-tap kernel spans one previous
            // and next 2x2 block: up to three full-resolution pixels away.
            let [x, y, r, b] = edges(glass.rect);
            dirty[0] = dirty[0].min(x - 3);
            dirty[1] = dirty[1].min(y - 3);
            dirty[2] = dirty[2].max(r.saturating_add(3));
            dirty[3] = dirty[3].max(b.saturating_add(3));
        }
        let area = intersect(self.repaint, dirty).expect("nonempty damage");
        if area != self.repaint {
            self.damage = Some(damage);
            self.repaint = area;
        }
    }

    /// For an unchanged view, project the final linear damage, including
    /// glass expansion. Each half-open edge maps exactly to k * edge - pan.
    pub fn packed_repaint(&self) -> [i32; 4] {
        let rect = edges(self.repaint);
        if self.magnification == Magnification::default() {
            return rect;
        }
        let pan = self.magnification.pan();
        let [l, t, r, b] = std::array::from_fn(|i| {
            let axis = i % 2;
            let scaled = i64::from(rect[i]) << self.magnification.shift();
            (scaled - i64::from(pan[axis])).clamp(0, i64::from(self.plan.size[axis])) as i32
        });
        if l < r && t < b { [l, t, r, b] } else { [0; 4] }
    }

    pub fn blocked(&self, w: Window) -> bool {
        !w.direct() && self.denied.get(w.first) == Some(&true)
    }

    pub fn scratch(&self, backdrop: bool) -> ([u32; 2], bool) {
        let mut size = [0; 2];
        let mut behind = false;
        for &w in self.windows {
            if !w.direct()
                && !self.blocked(w)
                && let Some(r) = w.area(self.repaint, false)
            {
                size[0] = size[0].max(r.extent.width);
                size[1] = size[1].max(r.extent.height);
                behind |= backdrop && w.animation.is_some();
            }
        }
        (size, behind)
    }

    pub fn len(&self) -> usize {
        self.plan.draws.len() + usize::from(self.plan.cursor.is_some())
    }

    /// `span` may split ordinary draws at the panel, never a window.
    pub fn runs(&self, span: Range<usize>) -> impl Iterator<Item = Run> {
        let mut next = span.start;
        let end = span.end;
        let start = self.windows.partition_point(|w| w.first < next);
        self.windows[start..]
            .iter()
            .copied()
            .take_while(move |w| w.first < end)
            .map(Some)
            .chain([None])
            .flat_map(move |window| {
                let stop = window.map_or(end, |w| w.first);
                let gap = (next < stop && self.repaint.extent.width != 0).then_some(Run {
                    range: next..stop,
                    rect: self.repaint,
                    window: None,
                });
                let group = window.and_then(|w| {
                    next = w.first + w.count;
                    let rect = w.area(self.repaint, self.blocked(w))?;
                    Some(Run {
                        range: w.first..next,
                        rect,
                        window: Some(w),
                    })
                });
                [gap, group].into_iter().flatten()
            })
    }

    pub fn layers(&self, run: &Run) -> impl Iterator<Item = Layer<'a>> {
        let plan = self.plan;
        let bounds = edges(run.rect);
        run.range.clone().filter_map(move |index| {
            let draw = plan.draws.get(index).copied().or(plan.cursor)?;
            if self.denied.get(index) == Some(&true) {
                let rect = clip(draw.origin, draw.size, plan.size)?;
                Some(Layer::Black(intersect(rect, bounds)?))
            } else {
                let rect = draw.clip(plan.size)?;
                Some(Layer::Sample(draw, intersect(rect, bounds)?))
            }
        })
    }
}
