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
    Resync(UnixStream, Cursor),
    Live(UnixStream, Cursor),
    Done,
}

#[derive(Clone, Copy, Debug)]
struct Cursor {
    epoch: u64,
    revision: u64,
}

impl From<Snapshot> for Cursor {
    fn from(state: Snapshot) -> Self {
        Self {
            epoch: state.epoch,
            revision: state.revision,
        }
    }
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
    /// requests a fresh snapshot of the same session, never a replay of an
    /// action. Dropping a pending read retires this client to avoid reusing a
    /// partial frame. Desktop events are complete replacements, even across
    /// a revision gap. EOF or an error retires the desktop epoch; discard the
    /// displayed state before reconnecting.
    pub async fn next(&mut self) -> io::Result<Option<Reply>> {
        loop {
            let (stream, floor, live) = match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::First(stream) => (stream, None, false),
                Phase::Resync(stream, last) => (stream, Some(last), false),
                Phase::Live(stream, last) => (stream, Some(last), true),
                Phase::Done => return Ok(None),
            };
            let Some(reply) = receive(&stream).await? else {
                if live {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "missing IPC reply",
                ));
            };
            if reply.version != VERSION
                || reply.id != self.request.id
                || reply.native.as_ref().is_some_and(|report| {
                    self.request.command != Command::Snapshot
                        || !matches!(reply.result, Outcome::Snapshot(_))
                        || !report.fits()
                })
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "mismatched IPC reply",
                ));
            }
            match (floor, self.request.command, &reply.result) {
                (_, _, Outcome::Error { .. })
                | (None, Command::Version, Outcome::Version { .. })
                | (None, Command::Snapshot, Outcome::Snapshot(_))
                | (None, Command::TestAction, Outcome::Applied(_)) => {}
                (None, Command::Lock, Outcome::Locked { epoch })
                | (None, Command::Reload, Outcome::Reloaded { epoch })
                | (None, Command::PickColor, Outcome::PickedColor { epoch, .. })
                    if self
                        .request
                        .epoch
                        .is_none_or(|requested| *epoch == requested) => {}
                (
                    None,
                    Command::PickWindow,
                    Outcome::PickedWindow {
                        epoch,
                        output,
                        workspace,
                        window,
                    },
                ) if self
                    .request
                    .epoch
                    .is_none_or(|requested| *epoch == requested)
                    && output.generation != 0
                    && workspace.generation != 0
                    && window.generation != 0 => {}
                (last, Command::Desktop | Command::WatchDesktop, Outcome::Desktop(snapshot))
                    if self
                        .request
                        .epoch
                        .is_none_or(|epoch| snapshot.epoch == epoch)
                        && last.map_or_else(
                            || {
                                self.request
                                    .expected_revision
                                    .is_none_or(|revision| revision == snapshot.revision)
                            },
                            |cursor| {
                                cursor.epoch == snapshot.epoch
                                    && cursor.revision < snapshot.revision
                            },
                        )
                        && snapshot.state.fits() =>
                {
                    if self.request.command == Command::WatchDesktop {
                        self.phase = Phase::Live(
                            stream,
                            Cursor {
                                epoch: snapshot.epoch,
                                revision: snapshot.revision,
                            },
                        );
                    }
                }
                (last, Command::Subscribe, Outcome::Snapshot(state))
                    if self.request.epoch.is_none_or(|epoch| state.epoch == epoch)
                        && last.is_none_or(|s| {
                            s.epoch == state.epoch && s.revision <= state.revision
                        }) =>
                {
                    self.phase = Phase::Live(stream, (*state).into());
                }
                (Some(last), Command::Subscribe, Outcome::Delta(change)) if live => {
                    let state = change.state;
                    if state.epoch != last.epoch
                        || last.revision.checked_add(1) != Some(state.revision)
                    {
                        self.request.epoch = Some(last.epoch);
                        self.request.expected_revision = None;
                        drop(stream);
                        self.phase = Phase::Resync(connect(&self.path, self.request).await?, last);
                        continue;
                    }
                    self.phase = Phase::Live(stream, state.into());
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
    use serde_json::json;

    use super::*;
    use crate::desktop::Key;
    use crate::{Handle, Server};

    #[test]
    fn reload_receipts_match_the_connection_request_and_session() {
        Runtime::new().unwrap().block_on(async {
            let dir = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = dir.path().join("session");
            let endpoint = crate::endpoint::Endpoint::bind(&path).unwrap();
            let request = Request {
                epoch: Some(9),
                ..Request::new(3, Command::Reload)
            };
            let mut mixed = Reply::new(3, Outcome::Reloaded { epoch: 9 });
            mixed.native = Some(Box::new(crate::native::Report {
                active: true,
                lock: None,
                outputs: vec![],
                pads: vec![],
                seat: Default::default(),
                keyboard: None,
                switches: None,
                mice: None,
            }));
            for reply in [
                Reply::new(4, Outcome::Reloaded { epoch: 9 }),
                Reply::new(3, Outcome::Reloaded { epoch: 8 }),
                mixed,
            ] {
                let mut client = Client::send(&path, request).await.unwrap();
                let (stream, _) = endpoint.listener.accept().await.unwrap();
                crate::protocol::incoming(&stream).await.unwrap().unwrap();
                send(&stream, &reply).await.unwrap();
                let error = timeout(Duration::from_secs(1), client.next())
                    .await
                    .unwrap()
                    .unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(client.next().await.unwrap().is_none());
            }
        });
    }

    #[test]
    fn picks_reject_foreign_epochs_and_invalid_placement_keys() {
        Runtime::new().unwrap().block_on(async {
            let dir = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = dir.path().join("session");
            let endpoint = crate::endpoint::Endpoint::bind(&path).unwrap();
            let request = Request {
                epoch: Some(7),
                ..Request::new(3, Command::PickWindow)
            };
            let key = |slot, generation| Key { slot, generation };
            for (epoch, output, workspace, window) in
                [(8, 1, 1, 1), (7, 0, 1, 1), (7, 1, 0, 1), (7, 1, 1, 0)]
            {
                let mut client = Client::send(&path, request).await.unwrap();
                let (stream, _) = endpoint.listener.accept().await.unwrap();
                crate::protocol::incoming(&stream).await.unwrap().unwrap();
                let picked = Outcome::PickedWindow {
                    epoch,
                    output: key(0, output),
                    workspace: key(1, workspace),
                    window: key(2, window),
                };
                send(&stream, &Reply::new(3, picked)).await.unwrap();
                let error = timeout(Duration::from_secs(1), client.next())
                    .await
                    .unwrap()
                    .unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(client.next().await.unwrap().is_none());
            }
        });
    }

    #[test]
    fn color_picks_reject_unrelated_or_malformed_samples() {
        Runtime::new().unwrap().block_on(async {
            let dir = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = dir.path().join("session");
            let endpoint = crate::endpoint::Endpoint::bind(&path).unwrap();
            let sample = json!({
                "version": 1, "id": 3, "type": "picked-color",
                "epoch": 7, "space": "srgb", "rgb": [0, 128, 255],
            });
            for (command, field, value) in [
                (Command::PickWindow, "epoch", json!(7)),
                (Command::PickColor, "epoch", json!(8)),
                (Command::PickColor, "id", json!(4)),
                (Command::PickColor, "space", json!("display-p3")),
                (Command::PickColor, "rgb", json!([0, 128])),
                (Command::PickColor, "rgb", json!([0, 128, 256])),
                (Command::PickColor, "rgb", json!([0, 128, 255, 255])),
            ] {
                let request = Request {
                    epoch: Some(7),
                    ..Request::new(3, command)
                };
                let mut client = Client::send(&path, request).await.unwrap();
                let (stream, _) = endpoint.listener.accept().await.unwrap();
                crate::protocol::incoming(&stream).await.unwrap().unwrap();
                let mut reply = sample.clone();
                reply[field] = value;
                send(&stream, &reply).await.unwrap();
                let error = timeout(Duration::from_secs(1), client.next())
                    .await
                    .unwrap()
                    .unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(client.next().await.unwrap().is_none());
            }
        });
    }

    #[test]
    fn resubscription_rejects_an_older_snapshot_from_the_same_epoch() {
        Runtime::new().unwrap().block_on(async {
            let dir = tempfile::Builder::new()
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = dir.path().join("session");
            let old = Handle::new(7, 16);
            let server = Server::bind_session(&path, old.clone()).unwrap();
            for _ in 0..10 {
                old.binding();
            }
            let (stop, shutdown) = oneshot::channel();
            let run = server.run(async { shutdown.await.unwrap() });
            let check = async {
                let mut events = Client::send(&path, Request::new(2, Command::Subscribe))
                    .await
                    .unwrap();
                let first = events.next().await.unwrap().unwrap();
                assert!(matches!(first.result, Outcome::Snapshot(s) if s.revision == 10));
                old.binding();
                let Phase::Live(stream, _) = &events.phase else {
                    panic!("expected an active subscription");
                };
                let missed = receive(stream).await.unwrap().unwrap();
                assert!(matches!(missed.result, Outcome::Delta(c) if c.state.revision == 11));

                // Redirect only the reconnect to another real listener, whose
                // state in this epoch is older than the last delivered
                // snapshot.
                std::fs::remove_file(&path).unwrap();
                let behind = Handle::new(7, 16);
                for _ in 0..9 {
                    behind.binding();
                }
                let replacement = Server::bind_session(&path, behind).unwrap();
                old.binding();
                let (end, done) = oneshot::channel();
                let read = async {
                    let err = events.next().await.unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                    end.send(()).unwrap();
                };
                let (result, ()) = join(replacement.run(async { done.await.unwrap() }), read).await;
                result.unwrap();
                stop.send(()).unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
                .await
                .unwrap();
            result.unwrap();
        });
    }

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
                let missed = receive(stream).await.unwrap().unwrap();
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
