//! A signal at N also releases everything below N. Never signal past a
//! slower display read, even when a newer commit was cancelled before use.

use std::cell::RefCell;
use std::{fmt, io};

use super::{Commit, Release};

#[derive(Default)]
pub(super) struct Order(RefCell<Pending>);

#[derive(Default)]
struct Pending {
    // Descending, so the earliest releasable point is at the end. Equal
    // points form one barrier, not permission to reuse the first read.
    slots: Vec<Slot>,
    blocked: Option<u64>,
}

struct Slot {
    value: u64,
    done: Option<(Commit, Release)>,
}

impl fmt::Debug for Order {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Order")
            .field("pending", &self.0.borrow().slots.len())
            .finish()
    }
}

impl Order {
    pub fn register(&self, value: u64) -> io::Result<()> {
        let mut pending = self.0.borrow_mut();
        // A producer cannot accumulate unbounded cancellation callbacks
        // behind a single held scanout read.
        if pending.slots.len() >= 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many outstanding timeline releases",
            ));
        }
        let index = pending.slots.partition_point(|s| s.value >= value);
        pending.slots.insert(index, Slot { value, done: None });
        Ok(())
    }

    pub fn retire(
        &self,
        value: u64,
        id: Commit,
        result: io::Result<()>,
        report: impl FnOnce(Commit, io::Result<()>) + 'static,
        signal: impl Fn(u64) -> io::Result<()>,
    ) {
        let mut pending = self.0.borrow_mut();
        if result.is_err() {
            pending.block(value);
        }
        let index = pending
            .slots
            .iter()
            .position(|s| s.value == value && s.done.is_none())
            .unwrap();
        if index + 1 != pending.slots.len() {
            // Allocate a deferred report only for out-of-order retirement.
            pending.slots[index].done = Some((id, Box::new(report)));
            return;
        }
        pending.slots.pop();
        drop(pending);
        // Both callbacks run outside the borrow: reporting can retire another
        // lease.
        report(id, self.signal(value, &signal));
        while let Some((next, id, report)) = self.pop() {
            report(id, self.signal(next, &signal));
        }
    }

    fn signal(&self, value: u64, signal: impl FnOnce(u64) -> io::Result<()>) -> io::Result<()> {
        if self.0.borrow().blocked.is_some_and(|first| first <= value) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        signal(value).inspect_err(|_| self.0.borrow_mut().block(value))
    }

    fn pop(&self) -> Option<(u64, Commit, Release)> {
        let mut pending = self.0.borrow_mut();
        let slot = pending.slots.last_mut()?;
        let (id, report) = slot.done.take()?;
        let value = slot.value;
        pending.slots.pop();
        Some((value, id, report))
    }
}

impl Pending {
    fn block(&mut self, value: u64) {
        self.blocked = Some(self.blocked.map_or(value, |first| first.min(value)));
    }
}
