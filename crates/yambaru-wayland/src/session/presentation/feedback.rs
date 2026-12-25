use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{ClockSource, Monotonic};
use smithay::wayland::compositor::SurfaceData;
use smithay::wayland::presentation::{PresentationFeedbackCachedState, PresentationState, Refresh};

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
        for callback in self.0.take().callbacks.drain(..) {
            callback.presented(
                head,
                stamp.time,
                Refresh::fixed(refresh),
                stamp.sequence,
                stamp.flags,
            );
        }
    }
}
