use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Instant;

use compio::net::UnixStream;
use compio::time::timeout;
use futures_channel::oneshot;
use local_event::Event;
use rustix::io::Errno;
use rustix::net::{RecvFlags, recv};

use crate::Failure;

/// The registration and its single outstanding call are mutually exclusive.
#[derive(Debug)]
pub(super) struct Worker<T, K = ()>(RefCell<State<T, K>>);

#[derive(Debug)]
enum State<T, K> {
    Disabled,
    Idle(oneshot::Sender<Call<T, K>>),
    Active(Weak<Completion<T>>),
}

#[derive(Debug)]
struct Completion<T> {
    open: RefCell<Option<Connection<T>>>,
    cancelled: Event,
}

#[derive(Debug)]
struct Connection<T> {
    peer: UnixStream,
    reply: oneshot::Sender<Result<T, Failure>>,
}

impl<T> Completion<T> {
    fn cancel(&self) {
        if self.open.take().is_some() {
            self.cancelled.notify_all();
        }
    }
}

impl<T, K> Worker<T, K> {
    pub(super) fn new() -> Self {
        Self(RefCell::new(State::Disabled))
    }

    pub(super) fn cancel(&self) {
        if let State::Active(weak) = &*self.0.borrow()
            && let Some(done) = weak.upgrade()
        {
            done.cancel();
        }
    }

    pub(super) async fn next(&self) -> Call<T, K> {
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.0.borrow_mut();
            let available = match &*state {
                State::Disabled => true,
                State::Idle(idle) => idle.is_canceled(),
                State::Active(done) => done.strong_count() == 0,
            };
            assert!(available, "only one worker may register for this command");
            *state = State::Idle(tx);
        }
        rx.await.expect("the session retains the idle registration")
    }

    pub(super) fn start(
        &self,
        peer: UnixStream,
        deadline: Instant,
        kind: K,
    ) -> Result<Receipt<T>, Failure> {
        let mut state = self.0.borrow_mut();
        match &*state {
            State::Disabled => return Err(Failure::Unavailable),
            State::Idle(tx) if !tx.is_canceled() => {}
            _ => return Err(Failure::Busy),
        }
        let (reply, result) = oneshot::channel();
        let done = Rc::new(Completion {
            open: RefCell::new(Some(Connection { peer, reply })),
            cancelled: Event::new(),
        });
        let State::Idle(idle) = std::mem::replace(&mut *state, State::Active(Rc::downgrade(&done)))
        else {
            unreachable!()
        };
        drop(state);
        let receipt = Receipt {
            result,
            deadline,
            done: Rc::downgrade(&done),
        };
        idle.send(Call {
            kind,
            deadline,
            done,
        })
        .map_err(|_| Failure::Busy)?;
        Ok(receipt)
    }
}

#[derive(Debug)]
pub(super) struct Call<T, K = ()> {
    pub(super) kind: K,
    pub(super) deadline: Instant,
    done: Rc<Completion<T>>,
}

impl<T, K> Call<T, K> {
    pub(super) fn pending(&self) -> bool {
        self.done.open.borrow().as_ref().is_some_and(|connection| {
            !connection.reply.is_canceled()
                && Instant::now() < self.deadline
                && connected(&connection.peer)
        })
    }

    pub(super) async fn cancelled(&self) {
        if self.pending() {
            self.done.cancelled.listen().await;
        }
    }

    pub(super) fn finish(self, result: Result<T, Failure>) {
        if let Some(connection) = self.done.open.take() {
            let _ = connection.reply.send(result);
        }
    }
}

// This connection is dedicated to one request. Extra input, like EOF,
// withdraws it even when the asynchronous reader has not woken yet.
pub(crate) fn connected(peer: &UnixStream) -> bool {
    matches!(
        recv(
            peer,
            &mut [0_u8; 1][..],
            RecvFlags::PEEK | RecvFlags::DONTWAIT
        ),
        Err(Errno::AGAIN)
    )
}

pub(crate) struct Receipt<T> {
    result: oneshot::Receiver<Result<T, Failure>>,
    pub(super) deadline: Instant,
    done: Weak<Completion<T>>,
}

impl<T> Receipt<T> {
    pub(crate) async fn wait(self) -> Result<T, Failure> {
        self.wait_with(Instant::now).await
    }

    pub(super) async fn wait_with(
        mut self,
        observed: impl FnOnce() -> Instant,
    ) -> Result<T, Failure> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        // A late acknowledgement is not evidence of a timely completion, even
        // when the result and timer become ready in the same server turn.
        match timeout(remaining, &mut self.result).await {
            Ok(Ok(result)) if observed() < self.deadline => result,
            _ => Err(Failure::Cancelled),
        }
    }
}

impl<T> Drop for Receipt<T> {
    fn drop(&mut self) {
        // A disconnect or timeout can win even before the worker receives its
        // token. Release the peer and wake any already registered waiter.
        if let Some(done) = self.done.upgrade() {
            done.cancel();
        }
    }
}
