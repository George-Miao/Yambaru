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
use smithay::wayland::compositor::CompositorClientState;
use wayland_server::backend::ClientData;
use wayland_server::{Display, ListeningSocket};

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

pub(super) struct Server {
    // PollFd can hold a submitted PollOnce beyond cancellation of ready(). Keep
    // ownership of the lock file and display lifetime independent of those waits.
    listening: PollFd<OwnedFd>,
    requests: PollFd<OwnedFd>,
    listener: ListeningSocket,
    pub display: Display<State>,
    #[cfg(feature = "test-input")]
    pub next_key: Option<u64>,
}

impl Server {
    pub fn new(listener: ListeningSocket) -> io::Result<Self> {
        let display = Display::new().map_err(io::Error::other)?;
        Ok(Self {
            listening: PollFd::new(listener.as_fd().try_clone_to_owned()?)?,
            requests: PollFd::new(display.as_fd().try_clone_to_owned()?)?,
            listener,
            display,
            #[cfg(feature = "test-input")]
            next_key: None,
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Poll::Ready(result) = self.listening.poll_accept_ready(cx) {
            return Poll::Ready(result);
        }
        self.requests.poll_read_ready(cx)
    }

    pub fn connect(&mut self, key: Option<u64>, stream: UnixStream) -> io::Result<()> {
        self.display.handle().insert_client(
            stream,
            Arc::new(Client {
                key,
                ..Client::default()
            }),
        )?;
        Ok(())
    }

    pub fn dispatch(&mut self, state: &mut State) -> io::Result<()> {
        for _ in 0..ACCEPT_LIMIT {
            let Some(stream) = self.listener.accept()? else {
                break;
            };
            #[cfg(feature = "test-input")]
            let key = self.next_key.as_mut().map(|next| {
                *next += 1;
                *next
            });
            #[cfg(not(feature = "test-input"))]
            let key = None;
            self.connect(key, stream)?;
        }
        // The system backend takes one nonblocking event-loop turn. Bytes
        // still in a client's socket keep the display fd readable, and
        // libwayland adds write interest when flushing would block.
        self.display.dispatch_clients(state)?;
        Ok(())
    }
}
