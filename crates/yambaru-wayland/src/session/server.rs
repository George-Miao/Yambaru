use std::env;
use std::fs;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::task::{Context, Poll};

use compio::runtime::fd::PollFd;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::{Display, ListeningSocket};
use smithay::wayland::compositor::CompositorClientState;

use super::State;

const ACCEPT_LIMIT: usize = 16;

pub(super) fn bind(name: &str) -> io::Result<ListeningSocket> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Wayland socket name",
        ));
    }
    let dir = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    let meta = fs::metadata(&dir)?;
    if !dir.is_absolute()
        || !meta.is_dir()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o777 != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "XDG_RUNTIME_DIR must be a private, user-owned directory",
        ));
    }
    let path = dir.join(name);
    // ListeningSocket removes pre-existing socket paths and truncates lock files.
    // Never let it claim an unrelated endpoint, including a dangling symlink.
    for candidate in [&path, &path.with_extension("lock")] {
        match candidate.symlink_metadata() {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    candidate.display().to_string(),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    ListeningSocket::bind_absolute(path).map_err(io::Error::other)
}

#[derive(Default)]
pub(super) struct Client {
    pub compositor: CompositorClientState,
    pub key: Option<u64>,
}

impl ClientData for Client {}

struct Peer {
    id: ClientId,
    socket: PollFd<UnixStream>,
    blocked: bool,
}

pub(super) struct Server {
    // PollFd can hold a submitted PollOnce beyond cancellation of ready(). Keep
    // ownership of the lock file and display lifetime independent of those waits.
    listening: PollFd<OwnedFd>,
    requests: PollFd<OwnedFd>,
    peers: Vec<Peer>,
    listener: ListeningSocket,
    pub display: Display<State>,
}

impl Server {
    pub fn new(listener: ListeningSocket) -> io::Result<Self> {
        let display = Display::new().map_err(io::Error::other)?;
        Ok(Self {
            listening: PollFd::new(listener.as_fd().try_clone_to_owned()?)?,
            requests: PollFd::new(display.as_fd().try_clone_to_owned()?)?,
            peers: Vec::new(),
            listener,
            display,
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Poll::Ready(result) = self.listening.poll_accept_ready(cx) {
            return Poll::Ready(result);
        }
        if let Poll::Ready(result) = self.requests.poll_read_ready(cx) {
            return Poll::Ready(result);
        }
        for peer in &self.peers {
            if peer.blocked
                && let Poll::Ready(result) = peer.socket.poll_write_ready(cx)
            {
                return Poll::Ready(result);
            }
        }
        Poll::Pending
    }

    pub fn connect(&mut self, key: Option<u64>, stream: UnixStream) -> io::Result<()> {
        let socket = PollFd::new(stream.try_clone()?)?;
        let client = self.display.handle().insert_client(
            stream,
            Arc::new(Client {
                key,
                ..Client::default()
            }),
        )?;
        self.peers.push(Peer {
            id: client.id(),
            socket,
            blocked: false,
        });
        Ok(())
    }

    pub fn dispatch(&mut self, state: &mut State) -> io::Result<()> {
        for _ in 0..ACCEPT_LIMIT {
            let Some(stream) = self.listener.accept()? else {
                break;
            };
            self.connect(None, stream)?;
        }
        self.display.dispatch_clients(state)?;
        Ok(())
    }

    pub fn flush(&mut self) {
        // The Rust backend's bulk flush discards WouldBlock. A quiet client
        // that just resumed reading would otherwise wait forever for a reply.
        let mut backend = self.display.handle().backend_handle();
        self.peers.retain_mut(|peer| {
            if backend.get_client_data(peer.id.clone()).is_err() {
                return false;
            }
            peer.blocked = match backend.flush(Some(peer.id.clone())) {
                Ok(()) => false,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => true,
                Err(_) => {
                    backend.kill_client(peer.id.clone(), DisconnectReason::ConnectionClosed);
                    return false;
                }
            };
            true
        });
    }
}
