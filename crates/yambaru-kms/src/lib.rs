//! Single-threaded libseat, DRM hotplug and atomic SDR/HDR presentation on
//! Compio.
//!
//! Dispatch once at startup, then after each readiness wake. One [`Display`]
//! owns all dispatch; pass only [`Devices`] to libinput. Drop libinput before
//! the display so the last restricted closes run while the seat is still open.

mod atomic;
mod card;
mod display;
mod gbm;
mod heads;
mod lease;
mod modeset;
mod render;
mod scanout;
mod seat;
mod signal;
mod stamp;
mod timing;
mod vrr;

pub use display::{Display, Event, Output, OutputId};
pub use lease::{LeaseDevice, LeaseDeviceId, LeaseId, LeaseOffer, LeaseOfferId};
pub use render::{RenderFile, RenderNode};
pub use scanout::{Admission, DirectFailure, DirectSource, FlipMode, ScanoutBuffer};
pub use seat::Devices;
pub use signal::{Encoding, SignalFailure, SignalPolicy, SignalState};
pub use stamp::FlipStamp;
pub use timing::{TimingFallback, VideoMode};
pub use vrr::{FrameRefresh, VrrFailure, VrrState};
