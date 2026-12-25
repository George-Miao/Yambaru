//! Single-threaded Wayland session and trackpad motion for Yambaru.

pub mod native;
mod nested;
mod session;
mod trackpad;

#[cfg(feature = "test-input")]
pub use session::FrameMetrics;
pub use session::{
    Export, GraphicsConfig, NativeOutput, NativeStatus, OutputConfig, Session, Target, TestInput,
};
pub use trackpad::{Trackpad, TrackpadError};
pub use yambaru_kms::{Encoding, SignalFailure, SignalPolicy, SignalState};
