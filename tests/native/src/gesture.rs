use std::io;

use serde::Serialize;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1 as pinch, zwp_pointer_gesture_swipe_v1 as swipe,
};

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Gesture {
    Swipe(Phase),
    Pinch(Phase),
}

// Report each event on its own terms, including orphaned updates or ends.
// Only begin carries a finger count on the wire.
#[derive(Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Phase {
    Begin {
        serial: u32,
        time: u32,
        fingers: u32,
    },

    #[serde(rename = "update")]
    SwipeUpdate { time: u32, dx: f64, dy: f64 },

    #[serde(rename = "update")]
    PinchUpdate {
        time: u32,
        dx: f64,
        dy: f64,
        scale: f64,
        rotation: f64,
    },

    End {
        serial: u32,
        time: u32,
        cancelled: bool,
    },
}

impl Gesture {
    pub fn swipe(target: &WlSurface, event: swipe::Event) -> io::Result<Self> {
        Ok(Self::Swipe(match event {
            swipe::Event::Begin {
                serial,
                time,
                surface,
                fingers,
            } if surface == *target => Phase::Begin {
                serial,
                time,
                fingers,
            },
            swipe::Event::Update { time, dx, dy } => Phase::SwipeUpdate { time, dx, dy },
            swipe::Event::End {
                serial,
                time,
                cancelled,
            } => Phase::End {
                serial,
                time,
                cancelled: cancelled != 0,
            },
            _ => return Err(io::Error::other("unexpected pointer swipe event or target")),
        }))
    }

    pub fn pinch(target: &WlSurface, event: pinch::Event) -> io::Result<Self> {
        Ok(Self::Pinch(match event {
            pinch::Event::Begin {
                serial,
                time,
                surface,
                fingers,
            } if surface == *target => Phase::Begin {
                serial,
                time,
                fingers,
            },
            pinch::Event::Update {
                time,
                dx,
                dy,
                scale,
                rotation,
            } => Phase::PinchUpdate {
                time,
                dx,
                dy,
                scale,
                rotation,
            },
            pinch::Event::End {
                serial,
                time,
                cancelled,
            } => Phase::End {
                serial,
                time,
                cancelled: cancelled != 0,
            },
            _ => return Err(io::Error::other("unexpected pointer pinch event or target")),
        }))
    }
}
