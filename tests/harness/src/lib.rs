//! Deterministic input and display fixtures and a synchronous Wayland test client.

mod client;
mod clock;
mod display;
mod replay;

pub use client::{ClientEvent, Surface, XdgClient};
pub use clock::Clock;
pub use display::{Completion, FakeDisplay, Frame, Output};
pub use replay::{Motion, Replay, State, replay};
