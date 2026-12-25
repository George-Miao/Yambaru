//! Single-threaded Wayland session and trackpad motion for Yambaru.

mod nested;
mod session;
mod trackpad;

pub use session::{Session, Target, TestInput};
pub use trackpad::{Trackpad, TrackpadError};
