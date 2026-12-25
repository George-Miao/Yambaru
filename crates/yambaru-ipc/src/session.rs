use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use local_event::Event;

use crate::{Change, Command, Failure, Outcome, Reply, Request, Snapshot, Source, VERSION};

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
    // All cursors share this one bounded history, not a copy per reader.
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
    }

    /// Dispatch a test-action key press synchronously, on the same revision
    /// timeline as remote actions. Late input after shutdown has no effect.
    pub fn binding(&self) {
        self.reduce(Request::new(0, Command::TestAction), Source::Binding);
    }

    pub(crate) fn reduce(&self, request: Request, source: Source) -> Reply {
        let current = self.snapshot();
        let reject = |error| Reply::error(request.id, error);
        if self.0.closed.get() {
            return reject(Failure::Cancelled);
        }
        if request.version != VERSION {
            return reject(Failure::UnsupportedVersion);
        }
        if request.epoch.is_some_and(|epoch| epoch != current.epoch) {
            return reject(Failure::StaleEpoch);
        }
        if request
            .expected_revision
            .is_some_and(|rev| rev != current.revision)
        {
            return reject(Failure::StaleRevision);
        }
        let result = match request.command {
            Command::Version => Outcome::Version {
                server: env!("CARGO_PKG_VERSION").to_owned(),
            },
            Command::Snapshot | Command::Subscribe => Outcome::Snapshot(current),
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
        Reply::new(request.id, result)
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
