//! A render can follow one accepted desktop flip. The two slots own
//! independent client tickets, callback watermarks, output membership and
//! working images. Only the first slot is visible to presentation policy.

use std::time::Instant;
use std::{io, mem};

use super::{Head, Native, State};
use crate::session::scene::Queued;

fn desktop(queued: &Queued) -> bool {
    !queued.withdrawn
        && queued.cast.is_none()
        && queued.workspace.as_ref().is_some_and(|plan| {
            !plan.passive()
                && !plan.fullscreen()
                && !plan.dialog()
                && plan.picker().is_none()
                && plan.magnification.shift() == 0
        })
}

impl Head {
    // A change to any of these conditions must drain before a successor
    // gets to KMS. In particular a direct-to-composed capture handoff is
    // not a new workspace sample.
    fn composable(&self, state: &State, export: Option<usize>) -> bool {
        !state.locked()
            && state.desktop()
            && !self.scanout_requested
            && self.offer.is_none()
            && !self.primary_in_use()
            && !self.capturing(state, export)
            && state.cast_frame(self.id).is_none()
            && !state.navigation_blocked()
            && desktop(&self.output(state).queued)
            && self
                .output(state)
                .queued
                .workspace
                .as_ref()
                .is_some_and(|plan| !plan.active() || plan.continues(state))
    }

    pub(super) fn arm(
        &mut self,
        state: &State,
        export: Option<usize>,
        epoch: u64,
        revision: &mut u64,
        now: Instant,
    ) -> io::Result<()> {
        if !self.composable(state, export)
            || state
                .workspace_barrier_for(self.id)
                .is_some_and(|at| at > now)
        {
            return Ok(());
        }
        // New trajectories start from a confirmed pose. Only continue an
        // existing trajectory; do not sample its launch frame twice.
        let active = self
            .output(state)
            .queued
            .workspace
            .as_ref()
            .unwrap()
            .active();
        if active != state.scene_active(self.id) {
            return Ok(());
        }
        // The previous flip gates submission, not preparation. This permit
        // is consumed on the first render, even if that render is cancelled.
        self.queue.allow_overlap();
        self.queue.release_pacing(self.next, now);
        self.next = now;
        if !self.queue.has_plan() && (active || state.animating()) {
            *revision += 1;
            self.schedule(epoch, *revision, now)?;
        }
        Ok(())
    }

    // Use the normal composition and admission paths with a separate slot,
    // restoring the accepted receipt even on a renderer refusal. After its
    // matching flip, a final exchange promotes the successor for dispatch.
    pub(super) fn exchange(&mut self, state: &mut State) {
        let output = state.head(self.id);
        mem::swap(&mut output.queued, &mut output.following);
        self.workspace.as_mut().unwrap().exchange();
        self.members.exchange();
    }

    pub(super) fn cancel_successor(&mut self, state: &mut State) {
        self.queue.hold();
        let Some(target) = self.queue.speculative() else {
            return;
        };
        let behind = self.queue.submitted().is_some();
        if behind {
            self.exchange(state);
        }
        // Discard only this submission's core tickets. An unshown render
        // cannot revoke the predecessor's capture or mirrored image.
        self.queue.failed(target);
        state.discard_workspace(self.id);
        state.head(self.id).queued.discard();
        self.members.discard();
        self.workspace.as_mut().unwrap().reject();
        if behind {
            self.exchange(state);
        }
    }

    pub(super) fn check_successor(
        &mut self,
        state: &mut State,
        export: Option<usize>,
        native: Option<&Native>,
    ) {
        let speculative = self.queue.speculative().is_some();
        let planned = self.queue.has_plan();
        if !speculative && (!planned || !self.queue.allows_overlap()) {
            return;
        }
        // A new buffer for the same leaf is the next frame, not a reason
        // to drop this one. Input and policy changes still replace it.
        let stale =
            speculative && planned && !self.workspace.as_ref().is_some_and(|w| w.pixels_only())
                || native.is_some_and(|controller| !controller.can_overlap(self.id))
                || !self.composable(state, export)
                || speculative && self.queue.submitted().is_some() && {
                    let following = &self.output(state).following;
                    !desktop(following) || !following.shell_current(state)
                };
        if !stale {
            return;
        }
        // A newer revision supersedes only the speculative image. Keep its
        // plan (and configure barrier), and wait for the old flip before
        // rendering again. Cancellation alone must rearm a replacement.
        self.cancel_successor(state);
        if speculative && !planned {
            state.dirty = true;
        }
    }
}
