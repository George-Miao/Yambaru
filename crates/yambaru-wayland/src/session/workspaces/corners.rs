//! An overview corner is a pointer shortcut, not a timer on cursor position.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::time::Instant;

use yambaru_core::OutputId;
use yambaru_core::geometry::Point;
use yambaru_core::layout::Expansion;
use yambaru_core::navigation::corners::{Corners, Dwell, Hit};

use super::{Session, State, Workspaces, invalid, rect, valid_selector};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct OverviewCorners(BTreeMap<String, Corners>);

impl OverviewCorners {
    pub fn try_insert(&mut self, connector: String, names: &[String]) -> io::Result<()> {
        if !valid_selector(&connector) {
            return Err(invalid("expected an exact output connector name"));
        }
        if self.0.len() >= 64 {
            return Err(invalid("expected at most 64 overview corner displays"));
        }
        let mut corners = Corners::default();
        if names.is_empty() || !names.iter().all(|name| corners.insert(name)) {
            return Err(invalid(
                "choose distinct corners from top-left, top-right, bottom-left and bottom-right",
            ));
        }
        let Entry::Vacant(slot) = self.0.entry(connector) else {
            return Err(invalid("duplicate overview corner display"));
        };
        slot.insert(corners);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Trigger {
    settings: OverviewCorners,
    dwell: Dwell,
}

impl Session {
    /// Replace the entire profile. A cursor already in a corner must leave
    /// first.
    pub fn install_overview_corners(&mut self, settings: OverviewCorners) {
        if self.state.desktop() {
            self.state.workspaces.as_mut().unwrap().corners = Trigger {
                settings,
                dwell: Dwell::default(),
            };
        }
    }
}

impl Workspaces {
    fn game_on(&self, output: OutputId) -> bool {
        let Some(shown) = self.displayed.get(&output) else {
            return true;
        };
        if self.parked.contains(&output) || shown.targets.fullscreen.is_some() {
            return true;
        }
        self.scene.layout(shown.workspace).is_some_and(|layout| {
            matches!(layout.active_expansion(), Some((_, Expansion::Fullscreen)))
                || shown
                    .targets
                    .tiles
                    .iter()
                    .any(|(view, ..)| layout.simulated_fullscreen(view.target.placement.window))
        })
    }
}

impl State {
    pub(in crate::session) fn pointer_corner(&self) -> Option<Hit> {
        let lab = self.workspaces.as_ref()?;
        let settings = &lab.corners.settings.0;
        if settings.is_empty() {
            return None;
        }
        let (output, head) = self.pointed_head()?;
        let zones = settings.get(lab.scene.desktop().saved(output)?.hardware())?;
        // Layer reservations shrink the workspace, not the pointer's bounds.
        let area = rect(self.space.output_geometry(head)?);
        let point = self.pointer.current_location().to_i32_floor();
        let corner = zones.at(
            area,
            Point {
                x: point.x,
                y: point.y,
            },
        )?;
        Some(Hit {
            output,
            workspace: lab.displayed.get(&output)?.workspace,
            area,
            corner,
        })
    }

    fn corner_allowed(&self, hit: Hit) -> bool {
        let lab = self.workspaces.as_ref().expect("workspace corner");
        !self.idle.presenting
            && !self.layer_focused()
            && self.corner_keys_ready()
            && !lab.followers.contains(&hit.output)
            && !lab.game_on(hit.output)
            && self
                .focused_target()
                .is_none_or(|target| target.output == hit.output || !lab.game_on(target.output))
    }

    pub(in crate::session) fn corner_motion(&mut self, before: Option<Hit>) {
        let hit = self.pointer_corner();
        // Compare both endpoints under the *current* mapping. Reload, reflow,
        // pointer warps and clipped motion cannot manufacture an entry.
        if hit == before {
            return;
        }
        let allowed = hit.is_some_and(|hit| self.corner_allowed(hit));
        let lab = self.workspaces.as_mut().expect("workspace corner");
        lab.corners.dwell.motion(hit, allowed, Instant::now());
    }

    pub(in crate::session) fn cancel_corner(&mut self) {
        if let Some(lab) = &mut self.workspaces {
            lab.corners.dwell.cancel();
        }
    }

    pub(in crate::session) fn corner_deadline(&self) -> Option<Instant> {
        self.workspaces.as_ref()?.corners.dwell.deadline()
    }

    pub(in crate::session) fn tick_corner(&mut self, now: Instant) {
        let hit = self.pointer_corner();
        let allowed = hit.is_some_and(|hit| self.corner_allowed(hit));
        let lab = self.workspaces.as_mut().expect("armed workspace corner");
        if let Some(output) = lab.corners.dwell.update(hit, allowed, now) {
            self.open_overview(output);
        }
    }
}
