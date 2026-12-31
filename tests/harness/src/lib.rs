//! Deterministic input and display fixtures and a synchronous Wayland test
//! client.

mod client;
mod clock;
mod display;
#[cfg(feature = "replay")]
mod replay;

pub use client::{ClientEvent, OutputInfo, Surface, TabletEvent, XdgClient, ime};
pub use clock::Clock;
pub use display::{Completion, FakeDisplay, Frame, Output};
#[cfg(feature = "replay")]
pub use replay::{Motion, Replay, State, replay};
