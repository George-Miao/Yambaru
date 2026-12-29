use std::cell::RefCell;
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};
use std::{io, mem};

use compio::net::UnixStream;
use futures_util::future::{Either, select};
use futures_util::poll;
use local_event::Event;
use rustix::net::{Shutdown, shutdown};

use super::{Handle, Worker};
use crate::desktop::{Key, Snapshot, State};
use crate::native::Report;
use crate::{Failure, Outcome, PickKind, Reply};

#[derive(Debug)]
pub(super) struct Feed {
    latest: RefCell<Option<Publication>>,
    changed: Event,
    desktop: Writes,
    native: Delivery,
    placement: Delivery,
    pub(super) receipts: Delivery,
    pub(super) picker: Worker<(Outcome, Lease), PickKind>,
    pub(super) picks: Delivery,
}

// A receipt keeps its original deadline and visibility generation through
// the first write and every subsequent poll of that write.
#[derive(Debug)]
pub(crate) struct Lease {
    pub(super) deadline: Instant,
    pub(super) visibility: Weak<()>,
}

impl Lease {
    pub(crate) fn remaining(&self) -> Option<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        (self.visibility.strong_count() != 0 && !remaining.is_zero()).then_some(remaining)
    }
}

#[derive(Debug)]
pub(super) struct Delivery {
    generation: RefCell<Option<Rc<()>>>,
    writes: Writes,
}

#[derive(Debug)]
struct Writes {
    writers: RefCell<Vec<Writer>>,
    revoked: Event,
}

// A job holds at most one slot during a private write. Do not reuse a
// revoked slot until its writer has unwound.
#[derive(Debug)]
enum Writer {
    Idle,
    Sending(UnixStream),
    Revoked,
}

struct Pending<'a> {
    writes: &'a Writes,
    slot: usize,
    complete: bool,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut writers = self.writes.writers.borrow_mut();
        let writer = mem::replace(&mut writers[self.slot], Writer::Idle);
        // A timeout or cancellation can leave an operation owned by Compio.
        if !self.complete
            && let Writer::Sending(stream) = writer
        {
            let _ = shutdown(&stream, Shutdown::Write);
        }
    }
}

// No publication means this session does not support desktop queries. An
// unavailable publication actively revokes the last successful inventory.
#[derive(Debug)]
struct Publication {
    revision: u64,
    state: Option<Rc<State>>,
}

impl Writes {
    fn new() -> Self {
        Self {
            writers: RefCell::default(),
            revoked: Event::new(),
        }
    }

    fn pending(&self, stream: &UnixStream) -> Pending<'_> {
        let mut writers = self.writers.borrow_mut();
        let slot = writers
            .iter()
            .position(|w| matches!(w, Writer::Idle))
            .unwrap_or_else(|| {
                writers.push(Writer::Idle);
                writers.len() - 1
            });
        writers[slot] = Writer::Sending(stream.clone());
        Pending {
            writes: self,
            slot,
            complete: false,
        }
    }

    fn revoke(&self) {
        // Shut down the write side synchronously, before the peer can resume
        // a suspended body. A later publication cannot undo this boundary.
        let mut writers = self.writers.borrow_mut();
        for writer in &mut *writers {
            if let Writer::Sending(stream) = writer {
                let _ = shutdown(&*stream, Shutdown::Write);
                *writer = Writer::Revoked;
            }
        }
        drop(writers);
        self.revoked.notify_all();
    }
}

impl Delivery {
    fn new() -> Self {
        Self {
            generation: RefCell::default(),
            writes: Writes::new(),
        }
    }

    // Reservations share only weak references. Dropping the single owner
    // revokes them permanently, without a counter rollover or a wire field.
    pub(super) fn reserve(&self) -> Weak<()> {
        let mut generation = self.generation.borrow_mut();
        Rc::downgrade(generation.get_or_insert_with(|| Rc::new(())))
    }

    pub(super) fn pending(&self) -> bool {
        self.generation
            .borrow()
            .as_ref()
            .is_some_and(|generation| Rc::weak_count(generation) != 0)
    }

    pub(super) fn revoke(&self) {
        if self.generation.take().is_some() {
            self.writes.revoke();
        }
    }
}

impl Feed {
    pub(super) fn new() -> Self {
        Self {
            latest: RefCell::default(),
            changed: Event::new(),
            desktop: Writes::new(),
            native: Delivery::new(),
            placement: Delivery::new(),
            receipts: Delivery::new(),
            picker: Worker::new(),
            picks: Delivery::new(),
        }
    }

    pub(super) fn clear(&self) {
        self.latest.take();
        self.desktop.revoke();
        self.revoke_native();
    }

    fn revoke_native(&self) {
        self.native.revoke();
        self.placement.revoke();
        self.picker.cancel();
        self.picks.revoke();
    }

    pub(super) fn redacted(&self) -> bool {
        self.latest.borrow().as_ref().is_some_and(|last| {
            last.state
                .as_ref()
                .is_none_or(|state| state.outputs.is_empty())
        })
    }

    pub(super) fn owns(&self, output: Key, workspace: Key, window: Key) -> bool {
        // An idle worker alone is not proof of a desktop. State::fits
        // guarantees valid generations and a displayed controller.
        self.latest
            .borrow()
            .as_ref()
            .and_then(|last| last.state.as_ref())
            .and_then(|state| state.outputs.iter().find(|head| head.key == output))
            .and_then(|head| head.workspaces.iter().find(|space| space.key == workspace))
            .is_some_and(|space| {
                space
                    .placements
                    .iter()
                    .any(|placement| placement.window == window && placement.controller)
            })
    }

    fn reports(&self, report: &Report) -> &Delivery {
        if report.seat.initial_placement.is_some() {
            &self.placement
        } else {
            &self.native
        }
    }

    fn replace(&self, state: Option<State>) {
        let mut latest = self.latest.borrow_mut();
        let revision = match latest.as_ref() {
            None => 0,
            Some(last) if last.state.as_deref() == state.as_ref() => return,
            Some(last) => {
                let Some(next) = last.revision.checked_add(1) else {
                    return;
                };
                next
            }
        };
        // Reserve the final revision for terminal exhaustion. No cursor can
        // then mistake wraparound for a fresh baseline in this epoch.
        let state = state.filter(|_| revision != u64::MAX);
        *latest = Some(Publication {
            revision,
            state: state.map(Rc::new),
        });
        drop(latest);
        // A confirmed owner must not outlive the inventory that proved it,
        // even if an identical placement is restored before the writer runs.
        self.picks.revoke();
        if self.redacted() {
            self.picker.cancel();
            self.desktop.revoke();
        }
        self.changed.notify_all();
    }
}

impl Handle {
    /// Compare a borrowed producer view against the current inventory without
    /// copying lists or labels. None before initialization or after rejection.
    pub fn desktop(&self) -> Option<Rc<State>> {
        self.0.desktop.latest.borrow().as_ref()?.state.clone()
    }

    /// Enable desktop queries or replace their current state. Equal updates
    /// do not advance the cursor. Publish an empty state on redaction; invalid
    /// or oversized inventories revoke availability until the next valid one.
    pub fn publish_desktop(&self, state: State) {
        if !self.0.closed.get() {
            self.0.desktop.replace(Some(state).filter(State::fits));
        }
    }

    /// Stop at the first exceeded [`crate::desktop`] limit. Existing watches
    /// receive `exhausted` unless an earlier frame is still in progress.
    /// Rejection or redaction interrupts that frame by closing its stream.
    pub fn reject_desktop(&self) {
        if !self.0.closed.get() {
            self.0.desktop.replace(None);
        }
    }

    pub(crate) fn desktop_outcome(&self, expected: Option<u64>) -> Outcome {
        let latest = self.0.desktop.latest.borrow();
        let error = match latest.as_ref() {
            None => Failure::Unavailable,
            Some(last) if expected.is_some_and(|rev| rev != last.revision) => {
                Failure::StaleRevision
            }
            Some(Publication {
                revision,
                state: Some(state),
            }) => {
                return Outcome::Desktop(Snapshot {
                    epoch: self.snapshot().epoch,
                    revision: *revision,
                    state: Rc::clone(state),
                });
            }
            Some(_) => Failure::Exhausted,
        };
        Outcome::Error { error }
    }

    /// Invalidate unredacted native samples and interactive picks on each
    /// protection transition, before polling IPC again. This is independent
    /// of desktop publication:
    /// the desktop can already be empty, or protection may have ended again.
    pub fn revoke_native(&self) {
        self.0.desktop.revoke_native();
    }

    /// Only compare the confirmed placement owner across dispatch while an
    /// explicit report carrying its receipt is reserved or being written.
    pub fn placement_pending(&self) -> bool {
        self.0.desktop.placement.pending()
    }

    /// Withdraw only the reports carrying an ineligible placement receipt.
    pub fn revoke_placement(&self) {
        self.0.desktop.placement.revoke();
    }

    pub(crate) fn native_generation(&self, report: &Report) -> Weak<()> {
        self.0.desktop.reports(report).reserve()
    }

    pub(crate) async fn while_visible(
        &self,
        stream: &UnixStream,
        reply: &Reply,
        write: impl Future<Output = io::Result<()>>,
    ) -> io::Result<()> {
        let feed = &self.0.desktop;
        let (writes, placement) = match (&reply.result, &reply.native) {
            (Outcome::Desktop(snapshot), _) if !snapshot.state.outputs.is_empty() => {
                (&feed.desktop, None)
            }
            (Outcome::Snapshot(_), Some(report)) if report.lock.is_none() => {
                let reports = feed.reports(report);
                (
                    &reports.writes,
                    report.seat.initial_placement.as_ref().map(|_| reports),
                )
            }
            (Outcome::Locked { .. }, _) => (&feed.receipts.writes, None),
            (outcome, _) if outcome.is_pick() => (&feed.picks.writes, None),
            _ => return write.await,
        };
        let mut write = pin!(write);
        if let Poll::Ready(result) = poll!(write.as_mut()) {
            return result;
        }
        // The reservation was consumed in the same turn as the first poll.
        // Keep a lease across any suspension so owner loss revokes the writer.
        let _placement = placement.map(Delivery::reserve);
        let mut pending = writes.pending(stream);
        match select(pin!(writes.revoked.listen()), write).await {
            Either::Left(_) => Err(io::ErrorKind::ConnectionAborted.into()),
            Either::Right((result, _)) => {
                pending.complete = result.is_ok();
                result
            }
        }
    }

    pub(crate) async fn desktop_changed(&self, revision: u64) {
        let feed = &self.0.desktop;
        while feed
            .latest
            .borrow()
            .as_ref()
            .is_some_and(|last| last.revision == revision)
        {
            feed.changed.listen().await;
        }
    }
}
