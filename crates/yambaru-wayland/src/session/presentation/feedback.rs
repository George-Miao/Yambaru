use std::{cell::RefCell, rc::Rc, time::Duration};

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        wayland_server::DisplayHandle,
    },
    utils::{ClockSource, Monotonic},
    wayland::{
        compositor::SurfaceData,
        presentation::{PresentationFeedbackCachedState, PresentationState, Refresh},
    },
};

use super::super::State;

smithay::delegate_presentation!(State);

/// Advertise only on backends providing a matching monotonic flip clock.
pub(in super::super) fn install(display: &DisplayHandle) {
    PresentationState::new::<State>(display, Monotonic::ID as u32);
}

/// Backend observations, not submission time or a compositor frame counter.
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct Stamp {
    pub time: Duration,
    pub sequence: u64,
    pub flags: Kind,
    pub variable: bool,
}

/// The current sample remains eligible for later output deadlines even if
/// every submission so far has failed. On supersession its submitted clones
/// remain eligible. Only the last drop discards still-unclaimed requests.
#[derive(Clone, Debug)]
pub(in super::super) struct Feedback(Rc<RefCell<PresentationFeedbackCachedState>>);

impl Feedback {
    /// Take at this surface's pre-commit, before synchronized child states
    /// can merge. Keep the token with the sample through application. Frame
    /// callback prefixes remain in the session's independent pacing path.
    pub fn capture(data: &SurfaceData) -> Option<Self> {
        let mut cached = data.cached_state.get::<PresentationFeedbackCachedState>();
        let state = cached.pending();
        if state.callbacks.is_empty() {
            return None;
        }
        Some(Self(Rc::new(RefCell::new(std::mem::take(state)))))
    }

    pub(super) fn presented(self, head: &Output, stamp: Stamp, refresh: Duration) {
        // wp_presentation v2 uses the shortest interval when adaptive;
        // Smithay sends zero to a v1 client for this same observation.
        let rate = if stamp.variable {
            Refresh::variable(refresh)
        } else {
            Refresh::fixed(refresh)
        };
        for callback in self.0.take().callbacks.drain(..) {
            callback.presented(head, stamp.time, rate, stamp.sequence, stamp.flags);
        }
    }
}
