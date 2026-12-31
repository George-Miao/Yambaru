//! A reload changes intent immediately. The old destination still owns any
//! rendered or submitted frame until the renderer and CRTC retire it.

use std::io;

use yambaru_kms::{Display, SignalPolicy, SignalState};

use super::{DirectReason, OutputConfig, Pipeline, Screen, State, reset_fps};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Request {
    mode: SignalPolicy,
    white: u16,
}

impl Screen {
    pub(super) fn stage_signal(&mut self, output: &OutputConfig) -> bool {
        let applied = Request {
            mode: self.signal.policy,
            white: self.white_nits,
        };
        let next = Request {
            mode: output.mode,
            white: output.white_nits,
        };
        let changed = self.pending_signal.unwrap_or(applied) != next;
        self.pending_signal = (next != applied).then_some(next);
        changed
    }

    pub(super) fn settled(&self) -> bool {
        self.pending_signal.is_none() && self.signal.settled
    }

    pub(super) fn requested_white(&self) -> u16 {
        self.pending_signal
            .map_or(self.white_nits, |next| next.white)
    }

    pub(super) fn reported_signal(&self) -> SignalState {
        let Some(next) = self.pending_signal else {
            return self.signal;
        };
        SignalState {
            policy: next.mode,
            settled: false,
            ..self.signal
        }
    }

    pub(super) fn sync_signal(
        &mut self,
        display: &mut Display,
        state: &mut State,
        gpu: Option<&mut Pipeline>,
    ) -> io::Result<()> {
        let Some(next) = self.pending_signal else {
            return Ok(());
        };
        let id = self.mode.id.get() as usize;
        let queued = &state.head(id).queued;
        // Pending work owns a fence or flip wake. A queued plan alone has
        // no pixels yet, so it may use the replacement destination.
        if !self.signal.settled || queued.key.is_some() || queued.rendering.is_some() {
            return Ok(());
        }
        let pq = gpu.is_some() && state.buffers.renderer().supports_hdr();
        let Some(signal) = display.request_signal(self.mode.id, next.mode, next.white, pq)? else {
            return Ok(());
        };
        self.pending_signal = None;
        self.signal = signal;
        self.white_nits = next.white;
        self.vrr_request = None;
        self.direct_reason = Some(DirectReason::NoBuffer);
        self.damage = None;
        reset_fps(&self.head);
        state.invalidate_lock_output(id);
        if let Some(gpu) = gpu {
            gpu.retarget(state, id, self.destination()?);
            // Even identical SDR fallback needs a new, verified modeset.
            gpu.request_scanout(state, id);
        } else {
            self.dirty = true;
        }
        Ok(())
    }
}
