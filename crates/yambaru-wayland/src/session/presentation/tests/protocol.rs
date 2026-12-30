use std::cell::Cell;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use smithay::reexports::wayland_server::ListeningSocket;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{SurfaceAttributes, add_pre_commit_hook, with_states};
use wayland_client::protocol::{wl_callback, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};

use super::super::{Feedback, install};
use crate::session::{Session, State, Target, server};

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Discarded(u32),
    Presented(u32, u64, u32, u32, u64),
    Paced(u32),
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    version: u32,
    presentation: Option<wp_presentation::WpPresentation>,
    flags: Option<wp_presentation_feedback::Kind>,
    events: Vec<Event>,
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wp_presentation::WpPresentation);
delegate_noop!(Client: ignore wl_callback::WlCallback);

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wp_presentation" => {
                    state.presentation = Some(registry.bind(name, state.version, qh, ()))
                }
                _ => (),
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u32> for Client {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        key: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(Event::Paced(*key));
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u32> for Client {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        key: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_presentation_feedback::Event::*;
        match event {
            Discarded => state.events.push(Event::Discarded(*key)),
            Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => {
                state.flags = Some(flags.into_result().expect("known presentation flags"));
                state.events.push(Event::Presented(
                    *key,
                    (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo),
                    tv_nsec,
                    refresh,
                    (u64::from(seq_hi) << 32) | u64::from(seq_lo),
                ));
            }
            _ => (),
        }
    }
}

pub(super) struct Peer {
    pub session: Session,
    connection: Connection,
    events: EventQueue<Client>,
    client: Client,
    surface: wl_surface::WlSurface,
    server: WlSurface,
    _dir: tempfile::TempDir,
}

impl Peer {
    pub fn new() -> Self {
        Self::with_version(2)
    }

    pub fn with_version(version: u32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = ListeningSocket::bind_absolute(dir.path().join("test")).unwrap();
        let mut session = Session::new(socket, Target::Headless, || {}).unwrap();
        let mut handle = session.server.display.handle();
        install(&handle);
        let (remote, local) = UnixStream::pair().unwrap();
        let peer = handle
            .insert_client(local, Arc::new(server::Client::default()))
            .unwrap();
        let connection = Connection::from_socket(remote).unwrap();
        let mut events = connection.new_event_queue();
        let mut client = Client {
            version,
            ..Client::default()
        };
        connection.display().get_registry(&events.handle(), ());
        connection.flush().unwrap();
        session.dispatch().unwrap();
        events.prepare_read().unwrap().read().unwrap();
        events.dispatch_pending(&mut client).unwrap();
        let surface = client
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&events.handle(), ());
        connection.flush().unwrap();
        session.dispatch().unwrap();
        let server = peer
            .object_from_protocol_id(&handle, surface.id().protocol_id())
            .unwrap();
        // Take exactly this commit's requests before any backend-specific
        // buffer handling. This roleless test surface has no buffer to import.
        add_pre_commit_hook::<State, _>(&server, |_, _, surface| {
            with_states(surface, |data| {
                data.data_map
                    .get_or_insert(Cell::default)
                    .set(Feedback::capture(data));
            });
        });
        Self {
            session,
            connection,
            events,
            client,
            surface,
            server,
            _dir: dir,
        }
    }

    pub fn request(&mut self, key: u32) -> Feedback {
        let qh = self.events.handle();
        self.client
            .presentation
            .as_ref()
            .unwrap()
            .feedback(&self.surface, &qh, key);
        self.surface.frame(&qh, key);
        self.surface.commit();
        self.connection.flush().unwrap();
        self.session.dispatch().unwrap();
        with_states(&self.server, |data| {
            data.data_map
                .get::<Cell<Option<Feedback>>>()
                .unwrap()
                .take()
                .unwrap()
        })
    }

    pub fn flags(&self) -> wp_presentation_feedback::Kind {
        self.client.flags.expect("no presentation yet")
    }

    pub fn pace(&self) {
        with_states(&self.server, |data| {
            for callback in data
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(5);
            }
        });
    }

    pub fn destroy(&self) {
        self.surface.destroy();
    }

    pub fn events(&mut self) -> Vec<Event> {
        self.connection.display().sync(&self.events.handle(), ());
        self.connection.flush().unwrap();
        self.session.dispatch().unwrap();
        self.events.prepare_read().unwrap().read().unwrap();
        self.events.dispatch_pending(&mut self.client).unwrap();
        std::mem::take(&mut self.client.events)
    }
}
