//! The first connected output with a confirmed placement owns feedback.
//! A pending or failed submission never changes a surface's preference.

use std::collections::HashMap;
use std::mem;
use std::ops::Range;

use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_color::Temperature;

use super::privacy::Node;
use super::{Head, color};

// The buffer owner assigns a unique generation per wl_surface in this epoch.
// The client's protocol id alone may be reused, even by another live client.
pub(super) type Surfaces = HashMap<u64, WlSurface>;

#[derive(Default)]
pub(super) struct Members {
    shown: Surfaces,
    pub queued: Surfaces,
    passive: bool,
    overlays: Overlays,
    next: Overlays,
    following: Surfaces,
    following_passive: bool,
    following_overlays: Overlays,
}

// Passive previews preserve the canonical output membership, not the cursor
// and drag tree that preceded the preview. Swap these on every accepted flip.
#[derive(Default)]
struct Overlays {
    leaves: Vec<(u64, Range<usize>)>,
    nodes: Vec<Node>,
}

impl Members {
    pub fn surface(&self, generation: u64) -> Option<&WlSurface> {
        self.shown.get(&generation)
    }

    pub fn track(&mut self, generation: u64, surface: &WlSurface) {
        let first = self.next.nodes.len();
        self.next.nodes.extend(Node::path(surface));
        self.next
            .leaves
            .push((generation, first..self.next.nodes.len()));
    }

    pub fn overlay(&self, generation: u64) -> Option<(&[Node], WlSurface)> {
        let (_, range) = self
            .overlays
            .leaves
            .iter()
            .find(|(id, _)| *id == generation)?;
        let path = &self.overlays.nodes[range.clone()];
        let (leaf, ancestors) = path.split_first()?;
        let surface = leaf.current()?;
        ancestors
            .iter()
            .all(|node| node.current().is_some())
            .then_some((path, surface))
    }

    pub fn exchange(&mut self) {
        mem::swap(&mut self.queued, &mut self.following);
        mem::swap(&mut self.passive, &mut self.following_passive);
        mem::swap(&mut self.next, &mut self.following_overlays);
    }

    pub fn discard(&mut self) {
        self.queued.clear();
        self.passive = false;
        self.next.leaves.clear();
        self.next.nodes.clear();
    }

    pub fn retain_shown(&mut self) {
        self.passive = true;
    }

    pub fn stage(&mut self) -> Surfaces {
        self.discard();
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
    mem::swap(&mut head.members.overlays, &mut head.members.next);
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
    // A local white-point adjustment must not change a client's preferred
    // color description, even on a late flip from before the adjustment.
    let signal = head.destination.with_temperature(Temperature::NEUTRAL);
    if head.presented != Some(signal) {
        color::output(&head.output, Some(signal));
        head.presented = Some(signal);
    }
}
