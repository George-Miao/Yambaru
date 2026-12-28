use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use compio::net::UnixStream;
use compio::time::timeout;
use futures_channel::oneshot;
use rustix::io::Errno;
use rustix::net::{RecvFlags, recv};

use super::Handle;
use crate::Failure;

const WAIT: Duration = Duration::from_secs(4);

type Completion = RefCell<Option<oneshot::Sender<Result<(), Failure>>>>;

#[derive(Debug, Default)]
pub(super) enum Worker {
    #[default]
    Disabled,
    Idle(oneshot::Sender<Reload>),
    Loading(Weak<Completion>),
}

impl Worker {
    pub(super) fn cancel(&self) {
        if let Self::Loading(weak) = self
            && let Some(done) = weak.upgrade()
        {
            done.take();
        }
    }
}

/// One request for a fresh read of the session's own startup profile.
/// Dropping the token cancels only this caller's wait.
#[derive(Debug)]
pub struct Reload {
    peer: UnixStream,
    deadline: Instant,
    done: Rc<Completion>,
}

impl Reload {
    /// Check before starting the read and immediately before committing the
    /// update, without yielding. The worker can run before the server polls a
    /// pending EOF, so also check this dedicated connection without consuming
    /// input. Loss after the check can still leave the caller without a reply.
    pub fn pending(&self) -> bool {
        self.done
            .borrow()
            .as_ref()
            .is_some_and(|tx| !tx.is_canceled())
            && Instant::now() < self.deadline
            && matches!(
                recv(
                    &self.peer,
                    &mut [0_u8; 1][..],
                    RecvFlags::PEEK | RecvFlags::DONTWAIT
                ),
                Err(Errno::AGAIN)
            )
    }

    /// Confirm only after the live settings were accepted.
    pub fn applied(self) {
        self.finish(Ok(()));
    }

    /// Report a known rejection with the previous settings intact.
    pub fn rejected(self) {
        self.finish(Err(Failure::Rejected));
    }

    /// The session is ineligible to read or apply the requested settings.
    pub fn unavailable(self) {
        self.finish(Err(Failure::Unavailable));
    }

    fn finish(self, result: Result<(), Failure>) {
        if let Some(tx) = self.done.take() {
            let _ = tx.send(result);
        }
    }
}

pub(crate) struct Receipt {
    result: oneshot::Receiver<Result<(), Failure>>,
    deadline: Instant,
}

impl Receipt {
    pub(crate) async fn wait(self) -> Result<(), Failure> {
        self.wait_with(Instant::now).await
    }

    async fn wait_with(self, observed: impl FnOnce() -> Instant) -> Result<(), Failure> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        // Expiry withdraws the acknowledgement, not an update the worker
        // already committed before this task could observe its completion.
        match timeout(remaining, self.result).await {
            Ok(Ok(result)) if observed() < self.deadline => result,
            _ => Err(Failure::Cancelled),
        }
    }
}

impl Handle {
    /// Register the sole profile worker while idle. Only poll this on a
    /// configured desktop whose startup profile enables IPC reloads. Race it
    /// against signal readiness, not a running load: dropping the future
    /// withdraws registration until the next idle turn.
    ///
    /// # Panics
    ///
    /// Panics if another registration or its token is still live.
    pub async fn next_reload(&self) -> Reload {
        let (tx, rx) = oneshot::channel();
        {
            let mut worker = self.0.reload.borrow_mut();
            let available = match &*worker {
                Worker::Disabled => true,
                Worker::Idle(idle) => idle.is_canceled(),
                Worker::Loading(done) => done.strong_count() == 0,
            };
            assert!(available, "only one desktop profile worker may register");
            *worker = Worker::Idle(tx);
        }
        rx.await.expect("the session retains the idle registration")
    }

    pub(super) fn reload(&self, peer: UnixStream) -> Result<Receipt, Failure> {
        let mut worker = self.0.reload.borrow_mut();
        match &*worker {
            Worker::Disabled => return Err(Failure::Unavailable),
            Worker::Idle(tx) if !tx.is_canceled() => {}
            _ => return Err(Failure::Busy),
        }
        let (tx, result) = oneshot::channel();
        let done = Rc::new(RefCell::new(Some(tx)));
        let Worker::Idle(idle) =
            std::mem::replace(&mut *worker, Worker::Loading(Rc::downgrade(&done)))
        else {
            unreachable!()
        };
        drop(worker);
        let deadline = Instant::now() + WAIT;
        idle.send(Reload {
            peer,
            deadline,
            done,
        })
        .map_err(|_| Failure::Busy)?;
        Ok(Receipt { result, deadline })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net;
    use std::pin::pin;

    use compio::runtime::Runtime;
    use futures_util::poll;

    use super::*;

    async fn observe(finish: impl FnOnce(Reload), before_expiry: Duration) -> Result<(), Failure> {
        let handle = Handle::new(1, 1);
        let mut worker = pin!(handle.next_reload());
        assert!(poll!(worker.as_mut()).is_pending());
        let (_caller, socket) = net::UnixStream::pair().unwrap();
        let receipt = handle
            .reload(UnixStream::from_std(socket).unwrap())
            .unwrap();
        let observed = receipt.deadline - before_expiry;
        let request = worker.await;
        assert!(request.pending());
        finish(request);
        receipt.wait_with(|| observed).await
    }

    #[test]
    fn queued_success_must_be_observed_before_expiry() {
        Runtime::new().unwrap().block_on(async {
            assert_eq!(
                observe(Reload::applied, Duration::from_nanos(1)).await,
                Ok(())
            );
            assert_eq!(
                observe(Reload::applied, Duration::ZERO).await,
                Err(Failure::Cancelled)
            );
        });
    }

    #[test]
    fn abandoning_a_live_request_cancels_its_receipt() {
        Runtime::new().unwrap().block_on(async {
            assert_eq!(
                observe(drop, Duration::from_nanos(1)).await,
                Err(Failure::Cancelled)
            );
        });
    }
}
