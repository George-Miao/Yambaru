//! A broker gets a fresh registry on its socketpair, never the desktop
//! registry. The server drives both displays; only the desktop has a listener.

use std::cell::Cell;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::task::{Context, Poll};

use compio::runtime::fd::PollFd;
use smithay::output::{Output, WeakOutput};
use wayland_server::backend::DisconnectReason;
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_shm::WlShm;
use wayland_server::{Client, Display, DisplayHandle};

use super::{Manager, Outputs, State, server};

pub(in crate::session) struct Portal {
    requests: PollFd<OwnedFd>,
    display: Display<State>,
    failed: Cell<bool>,
}

// The policy must be able to revoke the peer synchronously, including from
// inside a desktop callback. Never resolve private IDs on the desktop handle.
pub(super) struct Peer {
    pub(super) client: Client,
    pub(super) display: DisplayHandle,
}

impl Peer {
    pub(super) fn owns(&self, client: &Client) -> bool {
        self.client == *client && server::is_portal(client)
    }

    pub(super) fn connected(&self) -> bool {
        self.display
            .backend_handle()
            .get_client_data(self.client.id())
            .is_ok()
    }

    pub(super) fn disconnect(self) {
        let mut backend = self.display.backend_handle();
        // A stalled peer cannot delay revocation. EOF is authoritative.
        let _ = backend.flush(Some(self.client.id()));
        backend.kill_client(self.client.id(), DisconnectReason::ConnectionClosed);
    }
}

impl Portal {
    pub(super) fn new(state: &mut State, stream: UnixStream) -> io::Result<Self> {
        let display = Display::<State>::new().map_err(io::Error::other)?;
        let requests = PollFd::new(display.as_fd().try_clone_to_owned()?)?;
        let mut handle = display.handle();
        handle.create_global::<State, WlShm, _>(1, ());
        handle.create_global::<State, Outputs, _>(1, ());
        handle.create_global::<State, Manager, _>(1, ());
        super::window::advertise(&handle);
        for head in &state.heads {
            // Output::create_global sets its backend handle. Register a
            // snapshot instead, so desktop surface enter/leave stays on the
            // public display. Any topology change disconnects this peer before
            // changing heads.
            let live = &head.output;
            let output = Output::new(live.name(), live.physical_properties());
            if let Some(mode) = live.preferred_mode() {
                output.set_preferred(mode);
            }
            output.change_current_state(
                live.current_mode(),
                Some(live.current_transform()),
                Some(live.current_scale()),
                Some(live.current_location()),
            );
            output.user_data().insert_if_missing(|| live.downgrade());
            output.create_global::<State>(&handle);
        }
        let client = handle.insert_client(stream, Arc::new(server::Client::portal()))?;
        state.cast.peer = Some(Peer {
            client,
            display: handle,
        });
        Ok(Self {
            requests,
            display,
            failed: Cell::new(false),
        })
    }

    pub(in crate::session) fn ready(&self, cx: &mut Context<'_>) -> bool {
        match self.requests.poll_read_ready(cx) {
            Poll::Pending => false,
            Poll::Ready(Ok(())) => true,
            Poll::Ready(Err(_)) => {
                // Retire just this broker on the next mutable turn.
                self.failed.set(true);
                true
            }
        }
    }

    pub(in crate::session) fn dispatch(&mut self, state: &mut State) {
        if state.cast.peer.is_some()
            && (self.failed.get() || self.display.dispatch_clients(state).is_err())
        {
            state.stop_sharing();
        }
    }

    /// Keep polling only while the peer is still attached. Flushing itself can
    /// detect a disconnect, even without another incoming request.
    pub(in crate::session) fn flush(&mut self, state: &mut State) -> bool {
        if state.cast.peer.is_some()
            && (self.display.flush_clients().is_err() || !state.portal_connected())
        {
            state.stop_sharing();
        }
        state.cast.peer.is_some()
    }
}

pub(super) fn monitor(resource: &WlOutput) -> Option<Output> {
    Output::from_resource(resource)?
        .user_data()
        .get::<WeakOutput>()?
        .upgrade()
}
