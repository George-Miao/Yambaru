use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Weak;

use compio::net::UnixStream;
use futures_channel::oneshot;

use crate::native::Report;
use crate::session::{Caller, Decision, Lease, Receipt, Ticket};
use crate::{Command, Failure, Handle, Outcome, Reply, Request, Source};

pub(super) enum Answer {
    Ready(Reply),
    Protected(Reply, Lease),
}

pub(super) struct Inbox<'a> {
    handle: &'a Handle,
    queue: RefCell<VecDeque<Pending<'a>>>,
    limit: usize,
}

impl<'a> Inbox<'a> {
    pub fn new(handle: &'a Handle, limit: usize) -> Self {
        Self {
            handle,
            queue: RefCell::new(VecDeque::with_capacity(limit)),
            limit,
        }
    }

    pub async fn request(
        &self,
        request: Request,
        source: Source,
        peer: Option<&UnixStream>,
    ) -> Answer {
        if self.queue.borrow().len() == self.limit {
            return Answer::Ready(Reply::error(request.id, Failure::Busy));
        }
        // Reserve a reply before admission. Each peer awaits this decision
        // before reading another frame, bounding both ingress and egress.
        let (tx, rx) = oneshot::channel();
        self.queue.borrow_mut().push_back(Pending {
            request,
            source,
            caller: peer.and_then(|peer| self.handle.caller(request.command, peer)),
            reply: tx,
            reservation: Reservation {
                handle: self.handle,
                cancelled: true,
            },
        });
        self.handle.account(|stats| stats.admitted += 1);
        let reply = match rx.await {
            Ok(Reserved::Ready { reply, visibility }) => {
                // Either display dispatch or a later lock in the same turn
                // can invalidate this report before the writer runs.
                if visibility.is_some_and(|generation| generation.strong_count() == 0) {
                    Reply::error(request.id, Failure::Cancelled)
                } else {
                    reply
                }
            }
            Ok(Reserved::Waiting(ticket, mut reservation)) => {
                if let Some(lease) = ticket.confirmed().await {
                    reservation.cancelled = false;
                    let epoch = self.handle.snapshot().epoch;
                    let reply = Reply::new(request.id, Outcome::Locked { epoch });
                    return Answer::Protected(reply, lease);
                }
                Reply::error(request.id, Failure::Cancelled)
            }
            Ok(Reserved::Reload(receipt, mut reservation)) => {
                let result = receipt.wait().await;
                reservation.cancelled = result == Err(Failure::Cancelled);
                match result {
                    Ok(()) => Reply::new(
                        request.id,
                        Outcome::Reloaded {
                            epoch: self.handle.snapshot().epoch,
                        },
                    ),
                    Err(error) => Reply::error(request.id, error),
                }
            }
            Ok(Reserved::Pick(receipt, mut reservation)) => match receipt.wait().await {
                Ok((outcome, lease)) if lease.remaining().is_some() => {
                    reservation.cancelled = false;
                    return Answer::Protected(Reply::new(request.id, outcome), lease);
                }
                Ok(_) => Reply::error(request.id, Failure::Cancelled),
                Err(error) => {
                    reservation.cancelled = error == Failure::Cancelled;
                    Reply::error(request.id, error)
                }
            },
            Err(_) => Reply::error(request.id, Failure::Cancelled),
        };
        Answer::Ready(reply)
    }

    // Return true only if another turn is needed, without waiting for I/O.
    pub fn dispatch(
        &self,
        limit: usize,
        sample: Option<&dyn Fn() -> Report>,
        lock: Option<&dyn Fn() -> bool>,
    ) -> bool {
        let mut wake = false;
        for _ in 0..limit {
            let Some(pending) = self.queue.borrow_mut().pop_front() else {
                return wake;
            };
            wake |= pending.resolve(sample, lock);
        }
        wake || !self.queue.borrow().is_empty()
    }

    pub fn cancel(&self) {
        self.queue.borrow_mut().clear();
    }
}

// Ready decisions settle in dispatch; pending work retains the reservation
// until the client gets a final decision or disconnects.
enum Reserved<'a> {
    Ready {
        reply: Reply,
        visibility: Option<Weak<()>>,
    },
    Waiting(Ticket, Reservation<'a>),
    Reload(Receipt<()>, Reservation<'a>),
    Pick(Receipt<(Outcome, Lease)>, Reservation<'a>),
}

struct Pending<'a> {
    request: Request,
    source: Source,
    caller: Option<Caller>,
    reply: oneshot::Sender<Reserved<'a>>,
    reservation: Reservation<'a>,
}

impl Pending<'_> {
    fn resolve(
        mut self,
        sample: Option<&dyn Fn() -> Report>,
        lock: Option<&dyn Fn() -> bool>,
    ) -> bool {
        // A complete, admitted lock request survives the caller even when the
        // peer disconnected between queuing it and this dispatch.
        if self.request.command != Command::Lock && self.reply.is_canceled() {
            return false;
        }
        let decision = self
            .reservation
            .handle
            .reduce(self.request, self.source, lock, self.caller);
        let reserved = match decision {
            Decision::Ready(mut reply) => {
                let mut visibility = None;
                if self.request.command == Command::Snapshot
                    && matches!(reply.result, Outcome::Snapshot(_))
                    && let Some(sample) = sample
                {
                    let report = sample();
                    if report.fits() {
                        if report.lock.is_none() {
                            visibility = Some(self.reservation.handle.native_generation(&report));
                        }
                        reply.native = Some(Box::new(report));
                    } else {
                        reply = Reply::error(self.request.id, Failure::Exhausted);
                    }
                }
                self.reservation.cancelled = matches!(
                    reply.result,
                    Outcome::Error {
                        error: Failure::Cancelled
                    }
                );
                Reserved::Ready { reply, visibility }
            }
            Decision::Waiting(ticket) => Reserved::Waiting(ticket, self.reservation),
            Decision::Reload(receipt) => Reserved::Reload(receipt, self.reservation),
            Decision::Pick(receipt) => Reserved::Pick(receipt, self.reservation),
        };
        let wake = matches!(reserved, Reserved::Waiting(..));
        let _ = self.reply.send(reserved);
        wake
    }
}

// Follows a request through the inbox and any subsequent completion wait.
// Shutdown, disconnect and timeout each drop the same reservation exactly once.
struct Reservation<'a> {
    handle: &'a Handle,
    cancelled: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.handle.account(|stats| {
            stats.settled += 1;
            if self.cancelled {
                stats.cancelled += 1;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures_util::poll;

    use super::*;
    use crate::Stats;

    #[test]
    fn one_slot_preserves_its_reply_and_settles_abandoned_and_shutdown_requests() {
        compio::runtime::Runtime::new().unwrap().block_on(async {
            let handle = Handle::new(1, 1);
            let inbox = Inbox::new(&handle, 1);
            let request = async |id| {
                let Answer::Ready(reply) = inbox
                    .request(
                        Request::new(id, Command::TestAction),
                        Source::Ipc {
                            pid: std::process::id(),
                            request_id: id,
                        },
                        None,
                    )
                    .await
                else {
                    panic!("test action returned a lock receipt");
                };
                reply
            };
            {
                let mut lost = pin!(request(1));
                assert!(poll!(lost.as_mut()).is_pending());
                assert_eq!(request(2).await, Reply::error(2, Failure::Busy));
            }
            inbox.dispatch(1, None, None);
            assert_eq!(handle.snapshot().revision, 0);
            let mut live = pin!(request(3));
            assert!(poll!(live.as_mut()).is_pending());
            inbox.dispatch(1, None, None);
            let reply = live.await;
            assert_eq!(reply.id, 3);
            assert!(matches!(reply.result, Outcome::Applied(change) if change.state.revision == 1));
            let mut closing = pin!(request(4));
            assert!(poll!(closing.as_mut()).is_pending());
            inbox.cancel();
            assert_eq!(closing.await, Reply::error(4, Failure::Cancelled));
            assert_eq!(handle.snapshot().counter, 1);
            assert_eq!(
                handle.stats(),
                Stats {
                    admitted: 3,
                    settled: 3,
                    cancelled: 2,
                    active: 0
                }
            );
        });
    }
}
