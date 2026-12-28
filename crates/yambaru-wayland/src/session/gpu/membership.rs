//! The first connected output with a confirmed placement owns feedback.
//! A pending or failed submission never changes a surface's preference.

use std::collections::HashMap;
use std::mem;

use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;

use super::{Head, color};

// The buffer owner assigns a unique generation per wl_surface in this epoch.
// The client's protocol id alone may be reused, even by another live client.
pub(super) type Surfaces = HashMap<u64, WlSurface>;

#[derive(Default)]
pub(super) struct Members {
    shown: Surfaces,
    pub queued: Surfaces,
    passive: bool,
}

impl Members {
    pub fn surface(&self, generation: u64) -> Option<&WlSurface> {
        self.shown.get(&generation)
    }

    pub fn retain_shown(&mut self) {
        self.passive = true;
    }

    pub fn stage(&mut self) -> Surfaces {
        self.passive = false;
        self.queued.clear();
        mem::take(&mut self.queued)
    }

    pub fn leave(&self, remaining: &[Head]) {
        for (id, surface) in &self.shown {
            update(remaining, id, surface);
        }
    }
}

fn update(heads: &[Head], id: &u64, surface: &WlSurface) {
    if surface.is_alive() {
        let primary = heads
            .iter()
            .find(|head| head.members.shown.contains_key(id));
        color::preferred(surface, primary.map(|head| &head.output));
    }
}

pub(super) fn flipped(heads: &mut [Head], index: usize) {
    let head = &mut heads[index];
    if mem::take(&mut head.members.passive) {
        publish(head);
        return;
    }
    let members = &mut head.members;
    mem::swap(&mut members.shown, &mut members.queued);
    let members = &heads[index].members;
    // A flip changes both membership and signal. Detach departing surfaces
    // first, then notify continuous members, then link incoming surfaces.
    // Neither a departure's new signal nor an arrival's old one was visible.
    for (key, surface) in &members.queued {
        if !members.shown.contains_key(key) {
            update(heads, key, surface);
        }
    }
    publish(&mut heads[index]);
    let members = &heads[index].members;
    for (key, surface) in &members.shown {
        if !members.queued.contains_key(key) {
            update(heads, key, surface);
        }
    }
    heads[index].members.queued.clear();
}

fn publish(head: &mut Head) {
    if head.presented != Some(head.destination) {
        color::output(&head.output, Some(head.destination));
        head.presented = Some(head.destination);
    }
}
