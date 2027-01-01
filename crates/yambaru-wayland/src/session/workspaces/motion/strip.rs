//! A strip moves past the viewport. Its offscreen slots are geometry, not
//! views: only the live side of the seam can receive input or feedback.

use std::rc::Rc;
use std::time::Duration;

use yambaru_color::style::Role;
use yambaru_core::control::Lifetime;
use yambaru_core::geometry::Rect;
use yambaru_core::motion::{Motion, Sample, Timing};
use yambaru_core::{OutputId, WorkspaceId};

use super::slide::Pane;
use super::{Picture, Workspaces};
use crate::session::projected::Departing;

#[derive(Default)]
pub(super) struct Strip {
    clipped: Option<Rc<[(Lifetime, Rect)]>>,
    moving: Vec<(Lifetime, Motion)>,
    panes: Vec<Pane>,
}

fn find<T: Copy>(tiles: &[(Lifetime, T)], member: Lifetime) -> Option<T> {
    let window = member.target().placement.window;
    let index = tiles
        .binary_search_by_key(&window, |(m, _)| m.target().placement.window)
        .ok()?;
    let (old, value) = tiles[index];
    (old == member).then_some(value)
}

impl Strip {
    pub(super) fn active(&self) -> bool {
        !self.moving.is_empty()
    }

    pub(super) fn panes(&self) -> impl Iterator<Item = &Pane> {
        self.panes.iter()
    }

    pub(super) fn motion(&self, member: Lifetime, at: Duration) -> Option<(Motion, Sample)> {
        let slot = find(self.clipped.as_deref()?, member)?;
        let motion = find(&self.moving, member).unwrap_or_else(|| Motion::track(slot));
        Some((motion, motion.sample(at)))
    }
}

impl Picture {
    pub(in crate::session::workspaces) fn same_strip(&self, prior: &Self) -> bool {
        self.strip.clipped == prior.strip.clipped
    }

    pub(in crate::session::workspaces) fn scroll(
        &mut self,
        lab: &Workspaces,
        output: OutputId,
        area: Rect,
        workspace: WorkspaceId,
        timing: Timing,
        departing: &mut Departing,
    ) {
        self.strip.clipped = lab.scene.clipped_tiles(workspace);
        let Some(tiles) = &self.strip.clipped else {
            return;
        };
        let Some(shown) = lab.displayed.get(&output) else {
            return;
        };
        let prior = &shown.picture;
        let returning = shown.workspace != workspace || shown.preview.is_some();
        if timing == Timing::REDUCED {
            return;
        }
        if returning {
            if prior.saved_panes(workspace).is_empty() {
                return;
            }
        } else if shown.targets.layout != lab.scene.layout(workspace).map(|l| l.mode())
            || shown.targets.fullscreen.is_some()
            || (!prior.strip.active() && self.same_strip(prior))
        {
            return;
        }
        let by = self.page_offset();
        for &(member, goal) in tiles.iter() {
            // A second key can target a tile that was outside both the old
            // and new viewports. Keep its in-flight position too, but never
            // visit a surface tree until the sample reaches the output.
            let (mut motion, sample) = if returning {
                // Resume the page's paint-only side with the same easing as
                // its live neighbors, from the last confirmed page offset.
                let Some(saved) = prior
                    .saved_panes(workspace)
                    .iter()
                    .find(|p| p.member == member)
                else {
                    continue;
                };
                (Motion::track(saved.sample.slot), saved.sample)
            } else if let Some(path) = prior.strip.motion(member, prior.at) {
                path
            } else if let Some(old) = prior
                .visuals
                .iter()
                .find(|v| v.lifetime == member && !v.frozen)
            {
                (old.motion, old.sample)
            } else {
                continue;
            };
            motion.retarget(sample, goal, self.at, timing);
            let sample = motion.sample(self.at);
            if !sample.active {
                continue;
            }
            self.strip.moving.push((member, motion));
            if let Some(clip) = lab.scene.strip_viewport(member.target())
                && sample.slot.intersection(clip).is_some()
                && let Some(pane) = Pane::scroll(lab, member, sample, clip, Role::Inactive)
            {
                pane.collect(lab, area, by, departing);
                self.strip.panes.push(pane);
            }
        }
    }
}
