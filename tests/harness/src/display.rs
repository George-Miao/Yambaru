use std::{
    collections::BTreeMap,
    thread::{self, ThreadId},
};

use crate::Clock;

/// A connector incarnation, valid only in the session that created it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Output {
    epoch: u64,
    connector: u32,
    generation: u64,
}

impl Output {
    pub fn connector(self) -> u32 {
        self.connector
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame {
    pub id: u64,
    pub output: Output,
    pub submitter: ThreadId,
}

/// Both outcomes retire a GPU use, but only a ready frame may reach scanout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Completion {
    Ready(Frame),
    Stale(Frame),
}

/// Synthetic connectors and GPU fences, independent of the host display and
/// clock.
#[derive(Debug)]
pub struct FakeDisplay {
    epoch: u64,
    generation: u64,
    frame_id: u64,
    outputs: BTreeMap<u32, Output>,
    pending: BTreeMap<(u64, u64), Frame>,
}

impl FakeDisplay {
    /// Use a distinct epoch for each simulated session.
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            generation: 0,
            frame_id: 0,
            outputs: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }

    /// Returns `None` when the connector is already live.
    pub fn plug(&mut self, connector: u32) -> Option<Output> {
        let std::collections::btree_map::Entry::Vacant(slot) = self.outputs.entry(connector) else {
            return None;
        };
        self.generation += 1;
        let output = Output {
            epoch: self.epoch,
            connector,
            generation: self.generation,
        };
        slot.insert(output);
        Some(output)
    }

    pub fn is_live(&self, output: Output) -> bool {
        self.outputs.get(&output.connector) == Some(&output)
    }

    /// Invalidate the output but leave submitted work in flight.
    pub fn unplug(&mut self, output: Output) -> bool {
        if !self.is_live(output) {
            return false;
        }
        self.outputs.remove(&output.connector);
        true
    }

    /// Schedule a fence at an absolute clock time. Reject obsolete work before
    /// submission.
    pub fn submit(&mut self, output: Output, ready_us: u64) -> Option<Frame> {
        if !self.is_live(output) {
            return None;
        }
        self.frame_id += 1;
        let frame = Frame {
            id: self.frame_id,
            output,
            submitter: thread::current().id(),
        };
        self.pending.insert((ready_us, frame.id), frame);
        Some(frame)
    }

    /// Deliver each signaled fence once, in deadline then submission order.
    pub fn poll(&mut self, clock: &Clock) -> Option<Completion> {
        let entry = self.pending.first_entry()?;
        if entry.key().0 > clock.now_us() {
            return None;
        }
        let frame = entry.remove();
        Some(if self.is_live(frame.output) {
            Completion::Ready(frame)
        } else {
            Completion::Stale(frame)
        })
    }
}
