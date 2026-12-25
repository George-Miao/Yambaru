use std::io;
use std::path::{Path, PathBuf};

use compio::net::UnixStream;

use crate::endpoint::peer;
use crate::protocol::{receive, send};
use crate::{Command, Outcome, Reply, Request, Snapshot, VERSION};

/// Replies to a single request. A subscription owns a dedicated connection.
#[derive(Debug)]
pub struct Client {
    path: PathBuf,
    request: Request,
    phase: Phase,
}

#[derive(Debug)]
enum Phase {
    First(UnixStream),
    Live(UnixStream, Snapshot),
    Done,
}

impl Client {
    /// Connect to the same user and issue a request. Requires a Compio runtime.
    pub async fn send(path: impl Into<PathBuf>, request: Request) -> io::Result<Self> {
        let path = path.into();
        let stream = connect(&path, request).await?;
        Ok(Self {
            path,
            request,
            phase: Phase::First(stream),
        })
    }

    /// Read the reply or next event. A delta gap discards the old stream and
    /// requests a fresh snapshot of the same session, never a replay of an action.
    /// Dropping a pending read retires this client to avoid reusing a partial frame.
    pub async fn next(&mut self) -> io::Result<Option<Reply>> {
        loop {
            let (stream, cursor) = match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::First(stream) => (stream, None),
                Phase::Live(stream, last) => (stream, Some(last)),
                Phase::Done => return Ok(None),
            };
            let Some(reply) = receive::<Reply>(&stream).await? else {
                if cursor.is_some() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "missing IPC reply",
                ));
            };
            if reply.version != VERSION || reply.id != self.request.id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "mismatched IPC reply",
                ));
            }
            match (cursor, self.request.command, &reply.result) {
                (_, _, Outcome::Error { .. })
                | (None, Command::Version, Outcome::Version { .. })
                | (None, Command::Snapshot, Outcome::Snapshot(_))
                | (None, Command::TestAction, Outcome::Applied(_)) => {}
                (last, Command::Subscribe, Outcome::Snapshot(state))
                    if self.request.epoch.is_none_or(|epoch| state.epoch == epoch)
                        && last.is_none_or(|s| {
                            s.epoch == state.epoch && s.revision <= state.revision
                        }) =>
                {
                    self.phase = Phase::Live(stream, *state);
                }
                (Some(last), Command::Subscribe, Outcome::Delta(change)) => {
                    let state = change.state;
                    if state.epoch != last.epoch
                        || last.revision.checked_add(1) != Some(state.revision)
                    {
                        self.request.epoch = Some(last.epoch);
                        self.request.expected_revision = None;
                        drop(stream);
                        self.phase = Phase::First(connect(&self.path, self.request).await?);
                        continue;
                    }
                    self.phase = Phase::Live(stream, state);
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected IPC reply type",
                    ));
                }
            }
            return Ok(Some(reply));
        }
    }
}

async fn connect(path: &Path, request: Request) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(path).await?;
    peer(&stream)?;
    send(&stream, &request).await?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use compio::runtime::Runtime;
    use compio::time::timeout;
    use futures_channel::oneshot;
    use futures_util::future::join;

    use super::*;
    use crate::Server;

    #[test]
    fn missing_wire_delta_resubscribes_without_replaying_an_action() {
        Runtime::new().unwrap().block_on(async {
            let dir = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = dir.path().join("session");
            let server = Server::bind_at(&path).unwrap();
            let handle = server.handle();
            let (stop, shutdown) = oneshot::channel();
            let run = server.run(async { shutdown.await.unwrap() });
            let check = async {
                let mut request = Request::new(5, Command::Subscribe);
                request.expected_revision = Some(0);
                let mut events = Client::send(&path, request).await.unwrap();
                let first = events.next().await.unwrap().unwrap();
                assert_eq!(first.result, Outcome::Snapshot(handle.snapshot()));

                // Consume one genuine event off the wire without applying it to
                // the cursor. Returning the following delta would expose a gap.
                handle.binding();
                let Phase::Live(stream, _) = &events.phase else {
                    panic!("expected an active subscription");
                };
                let missed = receive::<Reply>(stream).await.unwrap().unwrap();
                assert!(matches!(missed.result, Outcome::Delta(c) if c.state.revision == 1));
                handle.binding();
                let reset = events.next().await.unwrap().unwrap();
                assert!(matches!(reset.result, Outcome::Snapshot(s) if s.revision == 2));
                handle.binding();
                let next = events.next().await.unwrap().unwrap();
                assert!(matches!(next.result, Outcome::Delta(c) if c.state.revision == 3));
                stop.send(()).unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
                .await
                .unwrap();
            result.unwrap();
            assert_eq!(handle.snapshot().counter, 3);
        });
    }
}
