use std::time::{Duration, Instant};

use compio::net::UnixStream;

use super::worker::Call;
use super::{Handle, Lease, Receipt};
use crate::desktop::Key;
use crate::{Color, Failure, Outcome, PickKind};

const WAIT: Duration = Duration::from_secs(60);

/// One interactive selection. Dropping the token cancels the request.
#[derive(Debug)]
pub struct Pick {
    handle: Handle,
    call: Call<(Outcome, Lease), PickKind>,
}

impl Pick {
    /// Check this kind's permission before opening the prompt.
    pub fn kind(&self) -> PickKind {
        self.call.kind
    }

    /// Check before showing the prompt and when processing input. The peer
    /// can withdraw before the server has polled its pending read.
    pub fn pending(&self) -> bool {
        self.call.pending()
    }

    /// Wake on withdrawal, expiry, shutdown or loss of visibility. Dropping
    /// this wait leaves the request pending and it may be awaited again.
    pub async fn cancelled(&mut self) {
        self.call.cancelled().await;
    }

    /// The current session cannot start a selection safely.
    pub fn unavailable(self) {
        self.call.finish(Err(Failure::Unavailable));
    }

    /// Share the explicitly confirmed, currently displayed public owner.
    /// Publish the latest desktop state first, without yielding in between.
    pub fn window(self, output: Key, workspace: Key, window: Key) {
        self.finish(output, workspace, window, None);
    }

    /// Share only the confirmed sRGB sample. Its owner must still control
    /// the displayed copy in the latest publication, as for [`Self::window`].
    pub fn color(self, output: Key, workspace: Key, window: Key, rgb: [u8; 3]) {
        self.finish(output, workspace, window, Some(Color::Srgb(rgb)));
    }

    fn finish(self, output: Key, workspace: Key, window: Key, color: Option<Color>) {
        let feed = &self.handle.0.desktop;
        if !self.pending() || !feed.owns(output, workspace, window) {
            return;
        }
        let epoch = self.handle.snapshot().epoch;
        let outcome = match (self.kind(), color) {
            (PickKind::Window, None) => Outcome::PickedWindow {
                epoch,
                output,
                workspace,
                window,
            },
            (PickKind::Color, Some(color)) => Outcome::PickedColor { epoch, color },
            _ => return,
        };
        let lease = Lease {
            deadline: self.call.deadline,
            visibility: feed.picks.reserve(),
        };
        self.call.finish(Ok((outcome, lease)));
    }
}

impl Handle {
    /// Register the sole picker while idle. Poll this only on a desktop
    /// configured for at least one kind of pick. Reject disabled kinds with
    /// [`Pick::unavailable`]. Keep the registration pinned across unrelated
    /// session wakes.
    ///
    /// # Panics
    ///
    /// Panics if another registration or its token is still live.
    pub async fn next_pick(&self) -> Pick {
        Pick {
            handle: self.clone(),
            call: self.0.desktop.picker.next().await,
        }
    }

    // Protect even a queued request from crossing a privacy transition before
    // dispatch. While the user chooses, the worker itself is revocable.
    pub(super) fn reserve_pick(&self) -> Option<Lease> {
        let feed = &self.0.desktop;
        (!feed.redacted()).then(|| Lease {
            deadline: Instant::now() + WAIT,
            visibility: feed.picks.reserve(),
        })
    }

    pub(super) fn pick(
        &self,
        peer: UnixStream,
        lease: Lease,
        kind: PickKind,
    ) -> Result<Receipt<(Outcome, Lease)>, Failure> {
        if lease.remaining().is_none() {
            return Err(Failure::Cancelled);
        }
        self.0.desktop.picker.start(peer, lease.deadline, kind)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net;
    use std::pin::pin;

    use compio::runtime::Runtime;
    use compio::time::timeout;
    use futures_util::future::join;
    use futures_util::poll;

    use super::*;

    #[test]
    fn expiry_before_and_after_dispatch_withdraws_the_original_request() {
        Runtime::new().unwrap().block_on(async {
            let handle = Handle::new(7, 1);
            for kind in [PickKind::Window, PickKind::Color] {
                let mut idle = pin!(handle.next_pick());
                assert!(poll!(idle.as_mut()).is_pending());
                let (_caller, socket) = net::UnixStream::pair().unwrap();
                let peer = UnixStream::from_std(socket).unwrap();
                let mut expired = handle.reserve_pick().unwrap();
                expired.deadline = Instant::now();
                assert!(matches!(
                    handle.pick(peer.clone(), expired, kind),
                    Err(Failure::Cancelled)
                ));
                assert!(poll!(idle.as_mut()).is_pending());

                let mut receipt = handle
                    .pick(peer, handle.reserve_pick().unwrap(), kind)
                    .unwrap();
                let mut pick = idle.await;
                assert!(pick.pending());
                // Advance just the server timer. The worker must wake even if
                // no more input arrives and its own deadline still looks live.
                receipt.deadline = Instant::now();
                let ((), result) = timeout(
                    Duration::from_secs(1),
                    join(pick.cancelled(), receipt.wait()),
                )
                .await
                .unwrap();
                assert!(matches!(result, Err(Failure::Cancelled)));
                assert!(!pick.pending());
            }
        });
    }
}
