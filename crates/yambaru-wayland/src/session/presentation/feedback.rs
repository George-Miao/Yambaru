use std::cell::{Cell, RefCell};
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

/// One token per applied surface commit, shared by its sample and all outputs.
/// The cached state's destructor discards unclaimed requests on supersession.
#[derive(Clone, Debug)]
pub(in super::super) struct Feedback(Rc<Requests>);

#[derive(Debug)]
struct Requests {
    state: RefCell<PresentationFeedbackCachedState>,
    submissions: Cell<usize>,
}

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
        Some(Self(Rc::new(Requests {
            state: RefCell::new(std::mem::take(state)),
            submissions: Cell::new(0),
        })))
    }
}

/// A failed submission is terminal only if no other output could still present
/// this same update. The sample cache itself is not an in-flight submission.
pub(super) struct Batch(Vec<Feedback>);

impl Batch {
    pub fn new(feedback: Vec<Feedback>) -> Self {
        for Feedback(requests) in &feedback {
            requests.submissions.set(requests.submissions.get() + 1);
        }
        Self(feedback)
    }

    pub fn presented(self, head: &Output, stamp: Stamp, refresh: Duration) {
        for Feedback(requests) in &self.0 {
            for callback in requests.state.take().callbacks.drain(..) {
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
}

impl Drop for Batch {
    fn drop(&mut self) {
        for Feedback(requests) in &self.0 {
            let remaining = requests.submissions.get() - 1;
            requests.submissions.set(remaining);
            if remaining == 0 {
                drop(requests.state.take());
            }
        }
    }
}
