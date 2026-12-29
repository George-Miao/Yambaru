use std::time::{Duration, Instant};

use compio::net::UnixStream;

use super::worker::Call;
use super::{Handle, Receipt};
use crate::Failure;

const WAIT: Duration = Duration::from_secs(4);

/// One request for a fresh read of the session's own startup profile.
/// Dropping the token cancels only this caller's wait.
#[derive(Debug)]
pub struct Reload(Call<()>);

impl Reload {
    /// Check before starting the read and immediately before committing the
    /// update, without yielding. The worker can run before the server polls a
    /// pending EOF, so also check this dedicated connection without consuming
    /// input. Loss after the check can still leave the caller without a reply.
    pub fn pending(&self) -> bool {
        self.0.pending()
    }

    /// Confirm only after the live settings were accepted.
    pub fn applied(self) {
        self.0.finish(Ok(()));
    }

    /// Report a known rejection with the previous settings intact.
    pub fn rejected(self) {
        self.0.finish(Err(Failure::Rejected));
    }

    /// The session is ineligible to read or apply the requested settings.
    pub fn unavailable(self) {
        self.0.finish(Err(Failure::Unavailable));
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
        Reload(self.0.reload.next().await)
    }

    pub(super) fn reload(&self, peer: UnixStream) -> Result<Receipt<()>, Failure> {
        self.0.reload.start(peer, Instant::now() + WAIT, ())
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
