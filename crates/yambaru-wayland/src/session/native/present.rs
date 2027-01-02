use std::io;
use std::time::Instant;

use super::State;

impl State {
    // Refused software frames have neither a GPU queue nor a flip to
    // wake them. Other activity must not make the atomic retry run early.
    pub(super) fn software_wake(&self, id: usize) -> Instant {
        let retry = self
            .heads
            .iter()
            .find(|head| head.id == id)
            .and_then(|head| head.software_retry)
            .unwrap_or(self.started);
        self.workspace_barrier_for(id)
            .map_or(retry, |at| at.max(retry))
    }

    pub(super) fn submitted(
        &mut self,
        id: usize,
        generation: u64,
        frame: u64,
        result: io::Result<bool>,
    ) -> io::Result<bool> {
        if matches!(result, Ok(true)) {
            if self.head(id).queued.workspace.is_some() {
                self.submit_workspace(id);
            }
            let head = self.head(id);
            head.software_retry = None;
            head.queued.key = Some((generation, frame));
        } else {
            // The display may decline even after drawing into the back buffer.
            // Keep the last presented geometry and all outstanding callbacks.
            // The retained linear backing, unlike the receipt, was overwritten.
            self.reject_cast(id);
            if let Some(lab) = &mut self.workspaces {
                lab.discard_canvas(id);
            }
            let head = self.head(id);
            head.queued.discard();
            if result.is_ok() {
                head.software_retry = Some(Instant::now() + head.clock.period());
            }
        }
        result
    }

    pub(super) fn discard_scanout(&mut self, generation: u64, frame: u64) -> bool {
        let Some(head) = self
            .heads
            .iter()
            .find(|head| head.queued.key == Some((generation, frame)))
        else {
            return false;
        };
        let id = head.id;
        self.invalidate_navigation(id);
        self.discard_scene(id);
        true
    }

    pub(in super::super) fn rehome_scanouts(&mut self) {
        let Some(bounds) = self
            .space
            .outputs()
            .next()
            .and_then(|head| self.space.output_geometry(head))
        else {
            return;
        };
        // map_element raises a window. Replay the affected suffix in stacking
        // order, but leave every reachable window at its user-chosen position.
        let mut restack = Vec::new();
        for window in self.space.elements() {
            let geometry = self.window_bounds(window).expect("mapped window");
            let mut location = geometry.loc;
            if !self
                .space
                .outputs()
                .filter_map(|head| self.space.output_geometry(head))
                .any(|rect| geometry.overlaps(rect))
            {
                let end = bounds.loc + bounds.size.to_point();
                location.x = location
                    .x
                    .clamp(bounds.loc.x, (end.x - geometry.size.w).max(bounds.loc.x));
                location.y = location
                    .y
                    .clamp(bounds.loc.y, (end.y - geometry.size.h).max(bounds.loc.y));
                self.clear_resize(window);
                let (_, origin) = self
                    .windows
                    .iter_mut()
                    .find(|(w, _)| w == window)
                    .expect("managed window");
                *origin += location - geometry.loc;
            }
            if !restack.is_empty() || location != geometry.loc {
                restack.push((window.clone(), location));
            }
        }
        for (window, location) in restack {
            self.space.map_element(window, location, false);
        }
    }

    pub(super) fn enter_scanout(&mut self) {
        self.keyboard_active = true;
        if self.locked() {
            return;
        }
        self.pointer_inside = true;
        if self.workspaces.is_some() {
            self.focus_workspace();
        } else {
            let window = self.layers.first().map(|layer| layer.window.clone());
            self.focus(window.as_ref());
        }
        self.refocus();
    }

    pub(super) fn retire_scanout(&mut self, id: usize) {
        self.retire_last_input(id);
        self.keyboard_active = false;
        if self.workspaces.is_none() {
            self.layers.clear();
        }
        self.remove_output(id);
    }
}
