//! One possible primary read per output, bounded even if a configure or
//! an earlier flip stalls. The texture copy always remains authoritative
//! for composition, snapshots and recovery.

use std::io;
use std::time::Instant;

use yambaru_color::Kind;
use yambaru_render::lease::Commit;

use super::{Head, Native, Pipeline, State, buffer};

pub(super) struct Offer {
    pub commit: Commit,
    pub plane: Option<buffer::Plane>,
    pub expires: Instant,
}

pub(super) struct Primary<'a> {
    pub controller: &'a mut Native,
    pub capture: bool,
}

impl Pipeline {
    pub(in crate::session) fn publish(
        &mut self,
        state: &mut State,
        native: Option<&Native>,
    ) -> io::Result<()> {
        let controller = native.filter(|n| !state.locked() && n.primary_enabled());
        let offers = controller.map(|_| &mut self.planes);
        for (surface, change) in state.buffers.dispatch(offers)? {
            state.published(&surface, change);
        }
        if controller.is_none() {
            for head in &mut self.heads {
                head.offer = None;
            }
            return Ok(());
        }
        let now = Instant::now();
        for head in &mut self.heads {
            if head.offer.is_none() && self.planes.is_empty() {
                continue;
            }
            let Some((commit, _)) = controller
                .filter(|n| {
                    !head.stopped && state.mirror_epoch(head.id) == 0 && n.accepts_offers(head.id)
                })
                .and_then(|_| state.fullscreen_primary(head.id))
            else {
                head.offer = None;
                continue;
            };
            if let Some(index) = self.planes.iter().position(|p| p.read.commit() == commit) {
                let plane = self.planes.swap_remove(index);
                head.offer = Some(Offer {
                    commit,
                    // Preserve the refusal reason but not a client read for
                    // a layout the primary plane cannot accept.
                    plane: (plane.layout.offset == 0).then_some(plane),
                    expires: now + head.refresh * 2,
                });
            } else if head
                .offer
                .as_ref()
                .is_some_and(|offer| offer.expires <= now || offer.commit != commit)
            {
                head.offer = None;
            }
        }
        self.planes.clear();
        Ok(())
    }
}

impl Head {
    pub(super) fn capturing(&self, state: &State, export: Option<usize>) -> bool {
        export == Some(self.id) || state.capturing(self.id) || state.mirror_epoch(self.id) != 0
    }

    pub(super) fn prepare_capture(&mut self, state: &mut State, export: Option<usize>) {
        let still =
            (export == Some(self.id) || state.pending_still(self.id)) && self.source_mapped(state);
        let Some(scene) = self.workspace.as_mut() else {
            return;
        };
        scene.request_copy(
            self.destination.kind() == Kind::Sdr
                && !state.locked()
                && state.cast_frame(self.id).is_none()
                && still,
        );
        if !self.scanout_requested
            && (scene.mirror_changed(state.mirror_epoch(self.id))
                || scene.needs_composition() && self.capturing(state, export))
        {
            // A mirror can attach while a plane is active or the desktop
            // is idle. A pending direct flip supplies no usable receipt.
            self.scanout_requested = true;
            state.dirty = true;
        }
    }
}
