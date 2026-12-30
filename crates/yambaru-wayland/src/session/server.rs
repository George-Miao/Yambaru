use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::{env, fs, io};

use compio::runtime::fd::PollFd;
use smithay::wayland::compositor::CompositorClientState;
use wayland_server::backend::ClientData;
use wayland_server::{Display, ListeningSocket};

use super::{Session, State, cast};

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
    // ListeningSocket removes pre-existing socket paths and truncates lock
    // files. Never let it claim an unrelated endpoint, including a dangling
    // symlink.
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
    authority: Authority,
}

#[derive(Default)]
enum Authority {
    #[default]
    Ordinary,

    InputMethod,
    Shell,
    Clipboard,
    Portal,
    PortalChooser,
    Locker(AtomicBool),
}

impl ClientData for Client {}

impl Client {
    pub(super) fn shell() -> Self {
        Self {
            authority: Authority::Shell,
            ..Self::default()
        }
    }

    pub(super) fn clipboard() -> Self {
        Self {
            authority: Authority::Clipboard,
            ..Self::default()
        }
    }

    pub(super) fn portal() -> Self {
        Self {
            authority: Authority::Portal,
            ..Self::default()
        }
    }

    pub(super) fn locker() -> Self {
        Self {
            authority: Authority::Locker(AtomicBool::new(true)),
            ..Self::default()
        }
    }
}

pub(super) fn is_ordinary(client: &wayland_server::Client) -> bool {
    client
        .get_data::<Client>()
        .is_some_and(|data| matches!(data.authority, Authority::Ordinary))
}

pub(super) fn is_clipboard(client: &wayland_server::Client) -> bool {
    client
        .get_data::<Client>()
        .is_some_and(|data| matches!(data.authority, Authority::Clipboard))
}

pub(super) fn is_portal(client: &wayland_server::Client) -> bool {
    client
        .get_data::<Client>()
        .is_some_and(|data| matches!(data.authority, Authority::Portal))
}

pub(super) fn is_portal_chooser(client: &wayland_server::Client) -> bool {
    client
        .get_data::<Client>()
        .is_some_and(|data| matches!(data.authority, Authority::PortalChooser))
}

pub(super) fn is_input_method(client: &wayland_server::Client) -> bool {
    client
        .get_data::<Client>()
        .is_some_and(|data| matches!(data.authority, Authority::InputMethod))
}

pub(super) fn is_shell(client: &wayland_server::Client) -> bool {
    client
        .get_data::<Client>()
        .is_some_and(|data| matches!(data.authority, Authority::Shell))
}

fn locker(client: &wayland_server::Client) -> Option<&AtomicBool> {
    match &client.get_data::<Client>()?.authority {
        Authority::Locker(active) => Some(active),
        _ => None,
    }
}

pub(super) fn is_locker(client: &wayland_server::Client) -> bool {
    locker(client).is_some_and(|active| active.load(Ordering::Relaxed))
}

pub(super) fn revoke_locker(client: &wayland_server::Client) {
    if let Some(active) = locker(client) {
        active.store(false, Ordering::Relaxed);
    }
}

impl Session {
    /// Admit the trusted launcher's private socketpair peer as the sole input
    /// method. Disconnect revokes access; it never reopens admission on this
    /// session.
    pub fn admit_input_method(&mut self, provider: UnixStream) -> io::Result<()> {
        let ime = self.state.ime.as_mut().ok_or(io::ErrorKind::Unsupported)?;
        if ime.admitted {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !provider.local_addr()?.is_unnamed() || !provider.peer_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a private input method socketpair",
            ));
        }
        self.server.display.handle().insert_client(
            provider,
            Arc::new(Client {
                authority: Authority::InputMethod,
                ..Client::default()
            }),
        )?;
        ime.admitted = true;
        Ok(())
    }

    /// Admit the current broker's chooser on the desktop display. The
    /// launcher must supply the server end of that launch's socketpair.
    /// Its surfaces are private, but it has no capture authority.
    pub fn admit_portal_chooser(&mut self, stream: UnixStream) -> io::Result<()> {
        self.state.sync_cast();
        if !self.portal_ready() || !self.portal_attached() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a private portal chooser socketpair",
            ));
        }
        let chooser = self.server.display.handle().insert_client(
            stream,
            Arc::new(Client {
                authority: Authority::PortalChooser,
                ..Client::default()
            }),
        )?;
        self.state.replace_chooser(Some(chooser.id()));
        Ok(())
    }
}

pub(super) struct Server {
    // PollFd can hold a submitted PollOnce beyond cancellation of ready(). Keep
    // ownership of the lock file and display lifetime independent of those
    // waits.
    listening: PollFd<OwnedFd>,
    requests: PollFd<OwnedFd>,
    listener: ListeningSocket,
    pub display: Display<State>,
    pub portal: Option<cast::Portal>,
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
            portal: None,
            #[cfg(feature = "test-input")]
            next_key: None,
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        super::any_ready([
            self.listening.poll_accept_ready(cx),
            self.requests.poll_read_ready(cx),
            match &self.portal {
                Some(portal) if portal.ready(cx) => Poll::Ready(Ok(())),
                _ => Poll::Pending,
            },
        ])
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
        if let Some(portal) = &mut self.portal {
            portal.dispatch(state);
        }
        Ok(())
    }

    pub fn flush(&mut self, state: &mut State) -> io::Result<()> {
        if let Some(portal) = &mut self.portal
            && !portal.flush(state)
        {
            self.portal = None;
        }
        self.display.flush_clients()
    }
}
