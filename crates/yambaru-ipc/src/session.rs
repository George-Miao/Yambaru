mod desktop;
mod lock;
mod pick;
mod reload;
mod worker;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use compio::net::UnixStream;
use local_event::Event;

pub(crate) use self::desktop::Lease;
pub(crate) use self::lock::Ticket;
pub use self::pick::Pick;
pub use self::reload::Reload;
use self::worker::Worker;
pub(crate) use self::worker::{Receipt, connected};
use crate::{Change, Command, Failure, Outcome, PickKind, Reply, Request, Snapshot, Source};

pub(crate) enum Decision {
    Ready(Reply),
    Waiting(Ticket),
    Reload(Receipt<()>),
    Pick(Receipt<(Outcome, Lease)>),
}

pub(crate) enum Caller {
    Reload(UnixStream),
    Pick(UnixStream, Lease, PickKind),
}

/// Counts authenticated requests accepted into the inbox. Settlement is the
/// final decision, not delivery over a socket that may already have closed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stats {
    pub admitted: u64,
    pub settled: u64,
    pub cancelled: u64,

    /// Live client jobs, excluding the single overload responder.
    pub active: usize,
}

/// The session-thread handle used by the input dispatcher.
#[derive(Clone, Debug)]
pub struct Handle(Rc<Session>);

#[derive(Debug)]
struct Session {
    state: Cell<Snapshot>,
    stats: Cell<Stats>,
    closed: Cell<bool>,
    changed: Event,
    desktop: desktop::Feed,
    cover: RefCell<Option<Rc<lock::Cover>>>,
    reload: Worker<()>,
    // All policy cursors share this one bounded history, not a copy per reader.
    history: RefCell<VecDeque<Change>>,
    limit: usize,
}

impl Handle {
    pub(crate) fn new(epoch: u64, limit: usize) -> Self {
        Self(Rc::new(Session {
            state: Cell::new(Snapshot {
                epoch,
                revision: 0,
                counter: 0,
            }),
            stats: Cell::default(),
            closed: Cell::new(false),
            changed: Event::new(),
            desktop: desktop::Feed::new(),
            cover: RefCell::default(),
            reload: Worker::new(),
            history: RefCell::new(VecDeque::with_capacity(limit)),
            limit,
        }))
    }

    pub fn snapshot(&self) -> Snapshot {
        self.0.state.get()
    }

    pub fn stats(&self) -> Stats {
        self.0.stats.get()
    }

    pub(crate) fn account(&self, f: impl FnOnce(&mut Stats)) {
        let mut stats = self.stats();
        f(&mut stats);
        self.0.stats.set(stats);
    }

    pub(crate) fn close(&self) {
        self.0.closed.set(true);
        self.0.desktop.clear();
        self.interrupt_lock();
        self.0.reload.cancel();
    }

    /// Dispatch a test-action key press synchronously, on the same revision
    /// timeline as remote actions. Late input after shutdown has no effect.
    pub fn binding(&self) {
        self.reduce(
            Request::new(0, Command::TestAction),
            Source::Binding,
            None,
            None,
        );
    }

    pub(crate) fn caller(&self, command: Command, peer: &UnixStream) -> Option<Caller> {
        if command == Command::Reload {
            return Some(Caller::Reload(peer.clone()));
        }
        let kind = command.pick_kind()?;
        let lease = self.reserve_pick()?;
        Some(Caller::Pick(peer.clone(), lease, kind))
    }

    pub(crate) fn reduce(
        &self,
        request: Request,
        source: Source,
        lock: Option<&dyn Fn() -> bool>,
        caller: Option<Caller>,
    ) -> Decision {
        let current = self.snapshot();
        let reject = |error| Decision::Ready(Reply::error(request.id, error));
        if self.0.closed.get() {
            return reject(Failure::Cancelled);
        }
        if request.epoch.is_some_and(|epoch| epoch != current.epoch) {
            return reject(Failure::StaleEpoch);
        }
        let result = match request.command {
            Command::Desktop | Command::WatchDesktop => {
                self.desktop_outcome(request.expected_revision)
            }
            _ if request
                .expected_revision
                .is_some_and(|rev| rev != current.revision) =>
            {
                return reject(Failure::StaleRevision);
            }
            Command::Version => Outcome::Version {
                server: env!("CARGO_PKG_VERSION").to_owned(),
            },
            Command::Snapshot | Command::Subscribe => Outcome::Snapshot(current),
            Command::Lock => {
                let Some(admit) = lock else {
                    return reject(Failure::Unavailable);
                };
                if !admit() {
                    return reject(Failure::Cancelled);
                }
                return self.wait_for_cover();
            }
            Command::Reload => {
                let Some(Caller::Reload(peer)) = caller else {
                    return reject(Failure::Unavailable);
                };
                return match self.reload(peer) {
                    Ok(receipt) => Decision::Reload(receipt),
                    Err(error) => reject(error),
                };
            }
            Command::PickWindow | Command::PickColor => {
                let Some(Caller::Pick(peer, lease, kind)) = caller else {
                    return reject(Failure::Unavailable);
                };
                return match self.pick(peer, lease, kind) {
                    Ok(receipt) => Decision::Pick(receipt),
                    Err(error) => reject(error),
                };
            }
            Command::TestAction => {
                let Some(revision) = current.revision.checked_add(1) else {
                    return reject(Failure::Exhausted);
                };
                let state = Snapshot {
                    revision,
                    counter: current.counter + 1,
                    ..current
                };
                let change = Change { state, source };
                let mut history = self.0.history.borrow_mut();
                if history.len() == self.0.limit {
                    history.pop_front();
                }
                history.push_back(change);
                drop(history);
                self.0.state.set(state);
                self.0.changed.notify_all();
                Outcome::Applied(change)
            }
        };
        Decision::Ready(Reply::new(request.id, result))
    }

    pub(crate) async fn next(&self, revision: u64) -> (u64, Outcome) {
        // No yield between checking the cursor and registering the listener:
        // publication and subscription both run on this same thread.
        while self.snapshot().revision == revision {
            self.0.changed.listen().await;
        }
        let state = self.snapshot();
        let history = self.0.history.borrow();
        let behind = state.revision - revision;
        if behind > history.len() as u64 {
            (state.revision, Outcome::Snapshot(state))
        } else {
            let change = history[history.len() - behind as usize];
            (change.state.revision, Outcome::Delta(change))
        }
    }
}
