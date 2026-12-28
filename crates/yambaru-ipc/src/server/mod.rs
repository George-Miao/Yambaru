mod inbox;

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::future::poll_fn;
use std::io;
use std::path::Path;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use compio::io::AsyncReadExt;
use compio::net::UnixStream;
use compio::runtime::CancelToken;
use compio::time::timeout;
use futures_util::future::{Either, select};
use futures_util::{StreamExt, TryStreamExt, stream};

use self::inbox::Inbox;
use crate::endpoint::{Endpoint, peer, socket_path};
use crate::native::Report;
use crate::protocol::{Incoming, incoming, send};
use crate::{Command, Failure, Handle, Outcome, Reply, Source};

const TURN: usize = 16;
const DEADLINE: Duration = Duration::from_secs(10);

/// An exclusive session socket. Dropping it also revokes its input handles.
#[derive(Debug)]
pub struct Server {
    endpoint: Endpoint,
    handle: Handle,
    slots: usize,
    jobs: usize,
}

impl Server {
    /// Bind the configured socket inside the session's Compio runtime.
    pub fn bind() -> io::Result<Self> {
        Self::bind_at(socket_path()?)
    }

    /// Bind a fresh socket in a private directory. Never remove a predecessor.
    pub fn bind_at(path: impl AsRef<Path>) -> io::Result<Self> {
        let epoch = getrandom::u64().map_err(|e| io::Error::other(e.to_string()))?;
        Self::bind_session(path.as_ref(), Handle::new(epoch, 64))
    }

    pub(crate) fn bind_session(path: &Path, handle: Handle) -> io::Result<Self> {
        Ok(Self {
            endpoint: Endpoint::bind(path)?,
            handle,
            slots: 64,
            jobs: 32,
        })
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// Drive I/O and reduction locally. No client can outlive this future.
    /// Shutdown takes priority over the inbox, including when it is full.
    pub async fn run(self, shutdown: impl Future<Output = ()>) -> io::Result<()> {
        self.drive(shutdown, None).await
    }

    /// Drive a native session. Sample current state synchronously on this
    /// thread during each accepted, revision-matched snapshot query. The
    /// callback must be nonblocking. Reports exceeding
    /// [`crate::native::MAX_OUTPUTS`] heads, 64 pads or 255 bytes per string
    /// fail with `exhausted`. Sampling never increments a revision or
    /// contributes to subscription history.
    pub async fn run_native(
        self,
        shutdown: impl Future<Output = ()>,
        sample: impl Fn() -> Report,
    ) -> io::Result<()> {
        self.drive(shutdown, Some(&sample)).await
    }

    async fn drive(
        self,
        shutdown: impl Future<Output = ()>,
        sample: Option<&dyn Fn() -> Report>,
    ) -> io::Result<()> {
        let mut shutdown = pin!(shutdown);
        let stop = CancelToken::new();
        let inbox = Inbox::new(&self.handle, self.slots);
        let mut clients = pin!(self.clients(&inbox, &stop));
        let result = poll_fn(|cx| {
            if shutdown.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            if let Poll::Ready(result) = clients.as_mut().poll(cx) {
                return Poll::Ready(Some(result));
            }
            if inbox.dispatch(TURN, sample) {
                cx.waker().wake_by_ref();
            }
            Poll::Pending
        })
        .await;
        if let Some(result) = result {
            return result;
        }
        self.handle.close();
        stop.clone().cancel();
        inbox.cancel();
        // Give already reserved replies (including cancellations) a chance to
        // flush, without waiting on a peer that has stopped reading.
        timeout(Duration::from_millis(100), clients)
            .await
            .unwrap_or(Ok(()))
    }

    async fn clients(&self, inbox: &Inbox<'_>, stop: &CancelToken) -> io::Result<()> {
        let turn = Turn::default();
        let incoming = stream::unfold((), |()| async {
            turn.permit().await;
            Some((self.endpoint.listener.accept().await, ()))
        });
        // The extra slot is exclusively for answering Busy. Once that is
        // occupied we stop accepting; there is no unbounded task spawn path.
        let mut clients = pin!(
            incoming
                .take_until(stop.clone().wait())
                .try_for_each_concurrent(self.jobs + 1, |(stream, _)| async {
                    // A failed or truncated client must not take down the
                    // listener.
                    let _ = self.serve(stream, inbox, stop, &turn).await;
                    Ok(())
                },)
        );
        poll_fn(|cx| {
            turn.0.set(TURN);
            clients.as_mut().poll(cx)
        })
        .await
    }

    async fn serve(
        &self,
        stream: UnixStream,
        inbox: &Inbox<'_>,
        stop: &CancelToken,
        turn: &Turn,
    ) -> io::Result<()> {
        let cred = peer(&stream)?;
        let Some(_job) = Active::acquire(&self.handle, self.jobs) else {
            if let Ok(Ok(Some(message))) = timeout(Duration::from_secs(1), incoming(&stream)).await
            {
                let reply = match message {
                    Incoming::Request(request) => Reply::error(request.id, Failure::Busy),
                    Incoming::Unsupported(id) => Reply::error(id, Failure::UnsupportedVersion),
                };
                send(&stream, &reply).await?;
            }
            return Ok(());
        };
        loop {
            let read = timeout(DEADLINE, incoming(&stream));
            let Either::Right((result, _)) = select(pin!(stop.clone().wait()), pin!(read)).await
            else {
                return Ok(());
            };
            let Ok(Ok(Some(message))) = result else {
                return Ok(());
            };
            let (reply, subscribe) = match message {
                Incoming::Request(request) => {
                    let source = Source::Ipc {
                        pid: cred.pid.as_raw_pid() as u32,
                        request_id: request.id,
                    };
                    (
                        inbox.request(request, source).await,
                        request.command == Command::Subscribe,
                    )
                }
                Incoming::Unsupported(id) => {
                    turn.permit().await;
                    (Reply::error(id, Failure::UnsupportedVersion), false)
                }
            };
            timeout(DEADLINE, send(&stream, &reply))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)??;
            if subscribe && let Outcome::Snapshot(state) = &reply.result {
                // Watch for EOF even while no changes are being published.
                let mut reader = &stream;
                let peer_closed = pin!(reader.read_u8());
                let cancelled = pin!(stop.clone().wait());
                let events = self.publish(&stream, reply.id, state.revision, turn);
                let ended = select(cancelled, peer_closed);
                return match select(ended, pin!(events)).await {
                    Either::Left(_) => Ok(()),
                    Either::Right((result, _)) => result,
                };
            }
            if matches!(
                reply.result,
                Outcome::Error {
                    error: Failure::Busy | Failure::Cancelled
                }
            ) {
                return Ok(());
            }
        }
    }

    async fn publish(
        &self,
        stream: &UnixStream,
        id: u64,
        mut revision: u64,
        turn: &Turn,
    ) -> io::Result<()> {
        loop {
            let (next, event) = self.handle.next(revision).await;
            turn.permit().await;
            send(stream, &Reply::new(id, event)).await?;
            revision = next;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.close();
    }
}

// Even when every operation is immediately ready on the polling driver,
// return control to the session between batches of accepts and notifications.
#[derive(Default)]
struct Turn(Cell<usize>);

impl Turn {
    async fn permit(&self) {
        poll_fn(|cx| {
            if let Some(left) = self.0.get().checked_sub(1) {
                self.0.set(left);
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    }
}

struct Active<'a>(&'a Handle);

impl<'a> Active<'a> {
    fn acquire(handle: &'a Handle, limit: usize) -> Option<Self> {
        if handle.stats().active == limit {
            return None;
        }
        handle.account(|stats| stats.active += 1);
        Some(Self(handle))
    }
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.account(|stats| stats.active -= 1);
    }
}
