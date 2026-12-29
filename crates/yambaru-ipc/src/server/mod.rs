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

use self::inbox::{Answer, Inbox};
use crate::endpoint::{Endpoint, peer, socket_path};
use crate::native::Report;
use crate::protocol::{Incoming, incoming, send};
use crate::session::connected;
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
        self.drive(shutdown, None, None).await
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
        self.drive(shutdown, Some(&sample), None).await
    }

    /// As [`Self::run_native`], with desktop protection. On each validated
    /// request, `lock` must enter protection and publish redactions before
    /// returning true, without waiting for presentation. Wake the display
    /// on its next poll. While [`Handle::lock_pending`], reconcile coverage
    /// before polling IPC again. Call [`Handle::revoke_lock_receipts`] on
    /// lost proof, [`Handle::lock_covered`] on current coverage, and
    /// [`Handle::interrupt_lock`] if the interval ended. Returning false
    /// denies the request without a receipt.
    pub async fn run_desktop(
        self,
        shutdown: impl Future<Output = ()>,
        sample: impl Fn() -> Report,
        lock: impl Fn() -> bool,
    ) -> io::Result<()> {
        self.drive(shutdown, Some(&sample), Some(&lock)).await
    }

    async fn drive(
        self,
        shutdown: impl Future<Output = ()>,
        sample: Option<&dyn Fn() -> Report>,
        lock: Option<&dyn Fn() -> bool>,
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
            if inbox.dispatch(TURN, sample, lock) {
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
                self.write(&stream, &reply).await?;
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
                    let response = inbox.request(request, source, Some(&stream));
                    if matches!(
                        request.command,
                        Command::Lock | Command::Reload | Command::PickWindow
                    ) {
                        // Each owns its connection. A disconnect withdraws a
                        // reload or pick, but never reverses an admitted lock.
                        let mut reader = &stream;
                        let mut closed = pin!(reader.read_u8());
                        let Either::Left((answer, _)) =
                            select(pin!(response), closed.as_mut()).await
                        else {
                            return Ok(());
                        };
                        let write = self.write_answer(&stream, request.id, answer);
                        if request.command == Command::PickWindow {
                            return match select(closed, pin!(write)).await {
                                Either::Left(_) => Ok(()),
                                Either::Right((result, _)) => result,
                            };
                        }
                        return write.await;
                    }
                    let Answer::Ready(mut reply) = response.await else {
                        unreachable!("only dedicated connections receive protected answers");
                    };
                    // A redaction may have landed between inbox settlement
                    // and this writer's turn. Start from the current state.
                    if matches!(reply.result, Outcome::Desktop(_)) {
                        reply.result = self.handle.desktop_outcome(request.expected_revision);
                    }
                    (
                        reply,
                        matches!(request.command, Command::Subscribe | Command::WatchDesktop),
                    )
                }
                Incoming::Unsupported(id) => {
                    turn.permit().await;
                    (Reply::error(id, Failure::UnsupportedVersion), false)
                }
            };
            self.write(&stream, &reply).await?;
            if subscribe && let Some(cursor) = Cursor::new(&reply.result) {
                let id = reply.id;
                drop(reply);
                // Watch for EOF even while no changes are being published.
                let mut reader = &stream;
                let peer_closed = pin!(reader.read_u8());
                let cancelled = pin!(stop.clone().wait());
                let events = self.publish(&stream, id, cursor, turn);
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
        mut cursor: Cursor,
        turn: &Turn,
    ) -> io::Result<()> {
        loop {
            match cursor {
                Cursor::Policy(revision) => {
                    let (next, event) = self.handle.next(revision).await;
                    turn.permit().await;
                    send(stream, &Reply::new(id, event)).await?;
                    cursor = Cursor::Policy(next);
                }
                Cursor::Desktop(revision) => {
                    self.handle.desktop_changed(revision).await;
                    turn.permit().await;
                    // Fetch only after admission to this turn, so lag never
                    // queues a stale model or needs a separate resync.
                    let reply = Reply::new(id, self.handle.desktop_outcome(None));
                    self.write(stream, &reply).await?;
                    let Some(next) = Cursor::new(&reply.result) else {
                        return Ok(());
                    };
                    cursor = next;
                }
            }
        }
    }

    async fn write_answer(&self, stream: &UnixStream, id: u64, answer: Answer) -> io::Result<()> {
        let (reply, lease) = match answer {
            Answer::Ready(reply) => return self.write(stream, &reply).await,
            Answer::Protected(reply, lease) => (reply, lease),
        };
        let Some(remaining) = lease.remaining() else {
            return self
                .write(stream, &Reply::error(id, Failure::Cancelled))
                .await;
        };
        let pick = matches!(reply.result, Outcome::PickedWindow { .. });
        let mut write = pin!(
            self.handle
                .while_visible(stream, &reply, send(stream, &reply))
        );
        // Keep the lease through publication. If the original deadline or
        // revocation wins, drop the guarded write without appending a reply.
        let deliver = poll_fn(|cx| {
            if lease.remaining().is_none() || pick && !connected(stream) {
                return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
            }
            write.as_mut().poll(cx)
        });
        timeout(remaining, deliver)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
    }

    async fn write(&self, stream: &UnixStream, reply: &Reply) -> io::Result<()> {
        let write = self
            .handle
            .while_visible(stream, reply, send(stream, reply));
        timeout(DEADLINE, write)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
    }
}

enum Cursor {
    Policy(u64),
    Desktop(u64),
}

impl Cursor {
    fn new(outcome: &Outcome) -> Option<Self> {
        match outcome {
            Outcome::Snapshot(state) => Some(Self::Policy(state.revision)),
            Outcome::Desktop(snapshot) => Some(Self::Desktop(snapshot.revision)),
            _ => None,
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
