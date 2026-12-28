use std::cell::RefCell;
use std::collections::VecDeque;

use futures_channel::oneshot;

use crate::native::Report;
use crate::{Command, Failure, Handle, Outcome, Reply, Request, Source};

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

    pub async fn request(&self, request: Request, source: Source) -> Reply {
        if self.queue.borrow().len() == self.limit {
            return Reply::error(request.id, Failure::Busy);
        }
        // Reserve a reply before admission. Each peer awaits this decision
        // before reading another frame, bounding both ingress and egress.
        let (tx, rx) = oneshot::channel();
        self.queue.borrow_mut().push_back(Pending {
            handle: self.handle,
            request,
            source,
            reply: Some(tx),
        });
        self.handle.account(|stats| stats.admitted += 1);
        rx.await
            .expect("every pending request resolves or cancels on drop")
    }

    // Return true only if another turn is needed, without waiting for I/O.
    pub fn dispatch(&self, limit: usize, sample: Option<&dyn Fn() -> Report>) -> bool {
        for _ in 0..limit {
            let Some(pending) = self.queue.borrow_mut().pop_front() else {
                return false;
            };
            pending.resolve(sample);
        }
        !self.queue.borrow().is_empty()
    }

    pub fn cancel(&self) {
        self.queue.borrow_mut().clear();
    }
}

struct Pending<'a> {
    handle: &'a Handle,
    request: Request,
    source: Source,
    reply: Option<oneshot::Sender<Reply>>,
}

impl Pending<'_> {
    fn resolve(mut self, sample: Option<&dyn Fn() -> Report>) {
        if self
            .reply
            .as_ref()
            .is_some_and(oneshot::Sender::is_canceled)
        {
            return;
        }
        let mut reply = self.handle.reduce(self.request, self.source);
        if self.request.command == Command::Snapshot
            && matches!(reply.result, Outcome::Snapshot(_))
            && let Some(sample) = sample
        {
            let report = sample();
            if report.fits() {
                reply.native = Some(Box::new(report));
            } else {
                reply = Reply::error(self.request.id, Failure::Exhausted);
            }
        }
        let _ = self.reply.take().expect("one reserved reply").send(reply);
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.handle.account(|stats| {
            stats.settled += 1;
            if self.reply.is_some() {
                stats.cancelled += 1;
            }
        });
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(Reply::error(self.request.id, Failure::Cancelled));
        }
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
            let request = |id| {
                inbox.request(
                    Request::new(id, Command::TestAction),
                    Source::Ipc {
                        pid: std::process::id(),
                        request_id: id,
                    },
                )
            };
            {
                let mut lost = pin!(request(1));
                assert!(poll!(lost.as_mut()).is_pending());
                assert_eq!(request(2).await, Reply::error(2, Failure::Busy));
            }
            inbox.dispatch(1, None);
            assert_eq!(handle.snapshot().revision, 0);
            let mut live = pin!(request(3));
            assert!(poll!(live.as_mut()).is_pending());
            inbox.dispatch(1, None);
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
