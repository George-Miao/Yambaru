use std::cell::OnceCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use compio::time::timeout;
use local_event::Event;

use super::{Decision, Handle};

const WAIT: Duration = Duration::from_secs(4);

// One event per outstanding batch, not a replayable "locked" bit. Taking
// this Rc out of the session before notifying ensures even a repeat while
// already covered requires a fresh dispatch and presentation check.
#[derive(Debug)]
pub(super) struct Cover {
    result: OnceCell<Confirmation>,
    changed: Event,
}

#[derive(Debug)]
enum Confirmation {
    Covered(Weak<()>),
    Interrupted,
}

pub(crate) struct Ticket {
    cover: Rc<Cover>,
    deadline: Instant,
}

impl Ticket {
    pub(crate) async fn confirmed(&self) -> bool {
        let wait = async {
            while self.cover.result.get().is_none() {
                self.cover.changed.listen().await;
            }
        };
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        // Also reject a late dispatch when the event and timer are both ready.
        timeout(remaining, wait).await.is_ok() && self.remaining().is_some()
    }

    pub(crate) fn remaining(&self) -> Option<Duration> {
        let Confirmation::Covered(proof) = self.cover.result.get()? else {
            return None;
        };
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        (proof.strong_count() != 0 && !remaining.is_zero()).then_some(remaining)
    }
}

impl Handle {
    pub(super) fn wait_for_cover(&self) -> Decision {
        let mut current = self.0.cover.borrow_mut();
        let cover = current.get_or_insert_with(|| {
            Rc::new(Cover {
                result: OnceCell::new(),
                changed: Event::new(),
            })
        });
        Decision::Waiting(Ticket {
            cover: Rc::clone(cover),
            deadline: Instant::now() + WAIT,
        })
    }

    /// Keep checking the requested interval until every live waiter and
    /// every confirmed but unfinished write has gone away.
    pub fn lock_pending(&self) -> bool {
        self.0
            .cover
            .borrow()
            .as_ref()
            .is_some_and(|cover| Rc::strong_count(cover) > 1)
            || self.0.desktop.receipts.pending()
    }

    /// Complete the outstanding batch only after stable dispatch confirms
    /// opaque coverage on every current output of the same active interval.
    pub fn lock_covered(&self) {
        self.finish_lock(|| Confirmation::Covered(self.0.desktop.receipts.reserve()));
    }

    /// Withdraw confirmations when proof lapses within the same interval.
    /// Unconfirmed waiters can still receive a fresh presentation.
    pub fn revoke_lock_receipts(&self) {
        self.0.desktop.receipts.revoke();
    }

    /// End the interval for both waiting and confirmed requests. This has
    /// no effect on protection itself, nor on later requests.
    pub fn interrupt_lock(&self) {
        self.revoke_lock_receipts();
        self.finish_lock(|| Confirmation::Interrupted);
    }

    fn finish_lock(&self, result: impl FnOnce() -> Confirmation) {
        if let Some(cover) = self.0.cover.take()
            && Rc::strong_count(&cover) > 1
        {
            cover
                .result
                .set(result())
                .expect("detached batch settles once");
            cover.changed.notify_all();
        }
    }
}
