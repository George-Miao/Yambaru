//! Drive protocol dispatch separately from presentation to exercise races
//! without sleeps. The renderer tests share this private socketpair client.

mod mirror;
mod private;

use std::fs::File;
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

use smithay::wayland::shm::BufferData;
use wayland_client::protocol::{wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{self as handle, ExtForeignToplevelHandleV1 as Handle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{self as list, ExtForeignToplevelListV1 as List};
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1 as Windows;
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1 as Image;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 as Outputs;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1 as Capture};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1 as Manager, Options};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{self as stream, ExtImageCopyCaptureSessionV1 as Stream};
use wayland_server::ListeningSocket;

use super::{Session, Size};
use yambaru_core::layout::Mode;
use crate::session::{Target, tests as desktop};

#[derive(Default)]
struct Client {
    shm: Option<wl_shm::WlShm>,
    outputs: Vec<(String, wl_output::WlOutput)>,
    sources: Option<Outputs>,
    windows: Option<Windows>,
    entries: Vec<(Handle, String)>,
    manager: Option<Manager>,
    size: Option<(u32, u32)>,
    ready: bool,
    failed: bool,
    presented: Option<Duration>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        client: &mut Self,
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
                "wl_shm" => client.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_output" => {
                    registry.bind::<wl_output::WlOutput, _, _>(name, 4, qh, ());
                }
                "ext_output_image_capture_source_manager_v1" => {
                    client.sources = Some(registry.bind(name, 1, qh, ()))
                }
                "ext_foreign_toplevel_list_v1" => {
                    registry.bind::<List, _, _>(name, 1, qh, ());
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    client.windows = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    client.manager = Some(registry.bind(name, 1, qh, ()))
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<List, ()> for Client {
    event_created_child!(Client, List, [list::EVT_TOPLEVEL_OPCODE => (Handle, ())]);

    fn event(
        _: &mut Self,
        _: &List,
        _: list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<Handle, ()> for Client {
    fn event(
        client: &mut Self,
        handle: &Handle,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            handle::Event::Title { title } => client.entries.push((handle.clone(), title)),
            handle::Event::Closed => {
                client.entries.retain(|(entry, _)| entry != handle);
                handle.destroy();
            }
            _ => {}
        }
    }
}

delegate_noop!(Client: ignore Windows);

impl Dispatch<wl_output::WlOutput, ()> for Client {
    fn event(
        client: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            client.outputs.push((name, output.clone()));
        }
    }
}

impl Dispatch<Stream, ()> for Client {
    fn event(
        client: &mut Self,
        _: &Stream,
        event: stream::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let stream::Event::BufferSize { width, height } = event {
            client.size = Some((width, height));
        }
    }
}

impl Dispatch<Capture, ()> for Client {
    fn event(
        client: &mut Self,
        _: &Capture,
        event: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            frame::Event::Ready => client.ready = true,
            frame::Event::Failed { .. } => client.failed = true,
            frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                let seconds = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                client.presented = Some(Duration::new(seconds, tv_nsec));
            }
            _ => {}
        }
    }
}

delegate_noop!(Client: ignore wl_callback::WlCallback);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore Outputs);
delegate_noop!(Client: ignore Image);
delegate_noop!(Client: ignore Manager);

pub(in crate::session) struct Portal {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    stream: Option<Stream>,
    frame: Option<(Capture, wl_buffer::WlBuffer)>,
    file: File,
}

impl Portal {
    pub(in crate::session) fn new(session: &mut Session) -> Self {
        let (server, peer) = UnixStream::pair().unwrap();
        session.admit_portal(server).unwrap();
        let conn = Connection::from_socket(peer).unwrap();
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        let mut portal = Self {
            conn,
            queue,
            client: Client::default(),
            stream: None,
            frame: None,
            file: tempfile::tempfile().unwrap(),
        };
        portal.read(session);
        portal.read(session);
        portal
    }

    pub(in crate::session) fn read(&mut self, session: &mut Session) -> bool {
        self.conn.display().sync(&self.queue.handle(), ());
        self.conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        session.state.sync_cast();
        session.server.flush(&mut session.state).unwrap();
        self.queue.prepare_read().unwrap().read().unwrap();
        self.queue.dispatch_pending(&mut self.client).unwrap();
        self.client.ready
    }

    pub(in crate::session) fn start(&mut self, session: &mut Session, head: usize, cursor: bool) {
        let name = session.state.head(head).output.name();
        let (_, output) = self
            .client
            .outputs
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap();
        let qh = self.queue.handle();
        let source = self
            .client
            .sources
            .as_ref()
            .unwrap()
            .create_source(output, &qh, ());
        self.open(session, source, cursor);
    }

    pub(in crate::session) fn start_window(
        &mut self,
        session: &mut Session,
        window: yambaru_core::WindowId,
    ) {
        let name = format!("Window {}", u64::from(window.slot()) + 1);
        let (handle, _) = self
            .client
            .entries
            .iter()
            .find(|(_, title)| *title == name)
            .unwrap();
        let source =
            self.client
                .windows
                .as_ref()
                .unwrap()
                .create_source(handle, &self.queue.handle(), ());
        self.open(session, source, false);
    }

    fn open(&mut self, session: &mut Session, source: Image, cursor: bool) {
        let qh = self.queue.handle();
        self.client.size = None;
        let options = if cursor {
            Options::PaintCursors
        } else {
            Options::empty()
        };
        self.stream = Some(self.client.manager.as_ref().unwrap().create_session(
            &source,
            options,
            &qh,
            (),
        ));
        source.destroy();
        self.read(session);
        let (width, height) = self.client.size.unwrap();
        self.file.set_len(0).unwrap();
        self.file.set_len(u64::from(width * height * 4)).unwrap();
    }

    pub(in crate::session) fn capture(&mut self, session: &mut Session) {
        if let Some((frame, buffer)) = self.frame.take() {
            frame.destroy();
            buffer.destroy();
        }
        self.client.failed = false;
        self.client.ready = false;
        self.client.presented = None;
        let (width, height) = self.client.size.unwrap();
        let (w, h) = (width as i32, height as i32);
        let qh = self.queue.handle();
        let pool =
            self.client
                .shm
                .as_ref()
                .unwrap()
                .create_pool(self.file.as_fd(), w * h * 4, &qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        pool.destroy();
        let frame = self.stream.as_ref().unwrap().create_frame(&qh, ());
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, w, h);
        frame.capture();
        self.frame = Some((frame, buffer));
        self.read(session);
    }

    pub(in crate::session) fn close(&mut self, session: &mut Session) {
        self.stream.take().unwrap().destroy();
        self.read(session);
    }

    pub(in crate::session) fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let (width, height) = self.client.size.unwrap();
        assert!(x < width && y < height);
        let mut pixel = [0; 4];
        self.file
            .read_exact_at(&mut pixel, u64::from((y * width + x) * 4))
            .unwrap();
        pixel
    }

    #[cfg(feature = "test-input")]
    pub(in crate::session) fn read_pixels(&self, bgra: &mut [u8]) {
        let (width, height) = self.client.size.unwrap();
        assert_eq!(bgra.len(), (width * height * 4) as usize);
        self.file.read_exact_at(bgra, 0).unwrap();
    }

    pub(in crate::session) fn presented(&self) -> Option<Duration> {
        self.client.presented
    }

    pub(in crate::session) fn failed(&self) -> bool {
        self.client.failed
    }
}

fn exercise(test: impl FnOnce(&mut Session, Portal)) {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("cast")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 128,
            height: 96,
        },
        || {},
    )
    .unwrap();
    session.state.enable_desktop().unwrap();
    let output = &session.outputs[0].head;
    session
        .state
        .connect_workspace(0, output, &output.name())
        .unwrap();
    session.dispatch().unwrap();
    let mut portal = Portal::new(&mut session);
    portal.start(&mut session, 0, false);
    test(&mut session, portal);
}

#[test]
fn portal_chooser_covers_a_monocle_resident_only_until_the_broker_is_revoked() {
    exercise(|session, mut portal| {
        let output = session.workspace_output(0).unwrap();
        let active = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        session.workspace_layout(active, Mode::Monocle).unwrap();
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[94; 16384], 0).unwrap();
        let _resident = desktop::attach(session, &file);
        session.present_workspaces().unwrap();
        let hit = |session: &Session| session.state.window_at((56., 40.).into()).unwrap();
        let resident = hit(session);
        let (server, peer) = UnixStream::pair().unwrap();
        session.admit_portal_chooser(server).unwrap();
        let conn = Connection::from_socket(peer).unwrap();
        let mut queue = conn.new_event_queue();
        let mut client = desktop::Client::default();
        conn.display().get_registry(&queue.handle(), ());
        conn.flush().unwrap();
        session.dispatch().unwrap();
        desktop::receive(&mut queue, &mut client);

        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[185; 16384], 0).unwrap();
        let root = desktop::configure_window(session, &conn, &mut queue, &mut client);
        root.set_buffer_scale(2);
        client.attach_buffer(&queue.handle(), &root, &file);
        conn.flush().unwrap();
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        session.present_workspaces().unwrap();
        let chooser = hit(session);
        assert_ne!(resident, chooser);
        assert_eq!(session.state.focused(), Some(&chooser));

        portal.capture(session);
        session.dispatch_cast().unwrap();
        session.present_workspaces().unwrap();
        session.dispatch_cast().unwrap();
        assert!(portal.read(session));
        assert_eq!(portal.client.entries.len(), 1);
        // The 32x32 protected overlay masks even the pixels beneath it.
        // The resident still contributes on the uncovered side.
        assert_eq!(
            session.state.window_at((40., 40.).into()).as_ref(),
            Some(&resident)
        );
        assert_eq!(portal.pixel(40, 40), [94, 94, 94, 255]);
        assert_eq!(portal.pixel(56, 40), super::paint::BACKGROUND.to_ne_bytes());

        // Keep the dialog's socket open. Broker revocation must retire the
        // protected overlay without waiting for its process to cooperate.
        session.portal_exited();
        session.dispatch().unwrap();
        session.present_workspaces().unwrap();
        assert_eq!(hit(session), resident);
        assert_ne!(session.state.focused(), Some(&chooser));
    });
}

#[test]
fn portal_chooser_rejects_named_sockets_and_late_handoffs() {
    exercise(|session, _portal| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("named");
        let listener = UnixListener::bind(&path).unwrap();
        let client = UnixStream::connect(path).unwrap();
        let (server, _) = listener.accept().unwrap();
        for stream in [server, client] {
            let error = session.admit_portal_chooser(stream).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
        }

        let (server, _peer) = UnixStream::pair().unwrap();
        session.state.stop_sharing();
        let error = session.admit_portal_chooser(server).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    });
}

#[test]
fn a_previous_indicator_cannot_release_a_replacement_stream() {
    exercise(|session, mut portal| {
        let old = session.state.cast_frame(0).unwrap();
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        portal.close(session);

        portal.start(session, 0, true);
        portal.capture(session);
        session.state.cast_presented(old);
        assert!(session.state.next_cast().is_none());
        assert!(!portal.read(session));
        assert_eq!(portal.presented(), None);
        assert_eq!(portal.pixel(0, 0), [0; 4]);
        session.present_workspaces().unwrap();
        let ticket = session.state.next_cast().unwrap();
        assert!(ticket.cursor());
        assert!(session.state.cast_current(&ticket));
    });
}

#[test]
fn a_late_resolve_cannot_complete_a_different_request_on_the_same_stream() {
    exercise(|session, mut portal| {
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        portal.capture(session);
        let ticket = session.state.next_cast().unwrap();
        assert!(session.state.cast_current(&ticket));
        portal.capture(session);
        assert!(!session.state.cast_current(&ticket));
        session
            .state
            .publish_cast(ticket, &[42; 128 * 96 * 4], Duration::from_secs(1));
        assert!(!portal.read(session));
        assert_eq!(portal.pixel(0, 0), [0; 4]);
        portal.close(session);
        assert!(portal.failed());
        assert_eq!(portal.pixel(127, 95), [0, 0, 0, 255]);
    });
}

#[test]
fn refresh_discard_spares_only_a_confirmed_share_on_another_head() {
    for (head, refresh_only) in [(0, true), (1, false)] {
        exercise(|session, mut portal| {
            session.next_frame = Instant::now();
            session.dispatch().unwrap();
            portal.capture(session);
            let ticket = session.state.next_cast().unwrap();
            let epoch = session.portal_epoch();
            session.state.discard_capture(1, true);
            assert!(session.state.cast_current(&ticket));
            assert_eq!(session.portal_epoch(), epoch);
            session.state.discard_capture(head, refresh_only);
            assert!(!session.state.cast_current(&ticket));
            assert!(!session.portal_attached());
            assert_eq!(portal.pixel(127, 95), [0, 0, 0, 255]);
        });
    }
    exercise(|session, mut portal| {
        portal.capture(session);
        session.state.discard_capture(1, true);
        assert!(
            !session.portal_attached(),
            "a pending choice can still select the unverified monitor"
        );
        assert_eq!(portal.pixel(0, 0), [0, 0, 0, 255]);
    });
}

#[test]
fn switching_stops_an_unfinished_copy_even_if_the_old_indicator_presents_again() {
    exercise(|session, mut portal| {
        session.state.switch_sharing();
        assert_eq!(session.take_sharing_switch(), None);
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        portal.capture(session);
        let ticket = session.state.next_cast().unwrap();
        let old = session.state.cast_frame(0).unwrap();
        let id = portal.stream.as_ref().unwrap().id().protocol_id();
        session.state.switch_sharing();
        assert!(!session.state.cast_current(&ticket));
        assert_eq!(session.take_sharing_switch(), Some(id));
        session.state.cast_presented(old);
        session.state.switch_sharing();
        assert_eq!(session.take_sharing_switch(), None);
        session
            .state
            .publish_cast(ticket, &[42; 128 * 96 * 4], Duration::from_secs(1));
        assert!(!portal.read(session));
        assert_eq!(portal.pixel(0, 0), [0; 4]);
        portal.close(session);
        assert!(portal.failed());
        assert_eq!(portal.pixel(127, 95), [0, 0, 0, 255]);
    });
}

#[test]
fn a_stalled_switch_revokes_an_idle_stream_without_an_outstanding_frame() {
    exercise(|session, _portal| {
        session.present_workspaces().unwrap();
        session.state.switch_sharing();
        let epoch = session.portal_epoch();
        let before = Instant::now();
        session.take_sharing_switch().unwrap();
        let deadline = session.state.cast_deadline().unwrap();
        assert!((before + super::TIMEOUT..=Instant::now() + super::TIMEOUT).contains(&deadline));
        session.state.cast.grant.as_mut().unwrap().phase = super::Phase::SwitchSent(before);
        session.dispatch().unwrap();
        assert!(!session.portal_attached());
        assert_ne!(session.portal_epoch(), epoch);
        assert!(session.state.cast_frame(0).is_none());
    });
}

#[test]
fn stopping_before_switch_dispatch_discards_the_request_with_its_grant() {
    exercise(|session, _portal| {
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        session.state.switch_sharing();
        session.state.stop_sharing();
        let mut fresh = Portal::new(session);
        fresh.start(session, 0, false);
        session.present_workspaces().unwrap();
        assert_eq!(session.take_sharing_switch(), None);
        fresh.capture(session);
        let ticket = session.state.next_cast().unwrap();
        assert!(session.state.cast_current(&ticket));
    });
}

#[test]
fn stop_invalidates_a_chooser_and_wipes_a_pending_frame_before_returning() {
    exercise(|session, mut portal| {
        portal.capture(session);
        session.state.stop_sharing();
        assert!(!session.portal_attached());
        assert_eq!(portal.pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(portal.pixel(127, 95), [0, 0, 0, 255]);
        let _new_peer = Portal::new(session);
        let epoch = session.portal_epoch();
        session.state.stop_sharing();
        assert_ne!(epoch, session.portal_epoch());
        assert!(!session.portal_attached());
    });
}

#[test]
fn peer_loss_blanks_even_a_pool_retained_outside_the_peer() {
    exercise(|session, mut portal| {
        portal.capture(session);
        let file = portal.file.try_clone().unwrap();
        drop(portal);
        session.dispatch().unwrap();
        assert!(!session.portal_attached());
        let mut pixel = [0; 4];
        file.read_exact_at(&mut pixel, 4).unwrap();
        assert_eq!(pixel, [0, 0, 0, 255]);
    });
}

#[test]
fn checked_offsets_include_the_last_pixel_but_not_row_padding() {
    let size = Size::new(3, 2).unwrap();
    let data = BufferData {
        width: 3,
        height: 2,
        format: wayland_server::protocol::wl_shm::Format::Xrgb8888,
        offset: 4,
        stride: 16,
    };
    assert!(size.layout(data, 32).is_some());
    assert!(size.layout(data, 31).is_none());
    for offset in [-4, 1, i32::MAX - 3] {
        assert!(size.layout(BufferData { offset, ..data }, 64).is_none());
    }
    for stride in [-4, 8, 13, i32::MAX - 3] {
        assert!(size.layout(BufferData { stride, ..data }, 64).is_none());
    }
    assert!(Size::new(i32::MAX, i32::MAX).is_none());
    assert!(Size::new(8192, 8192).is_none());
}
