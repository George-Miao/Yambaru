//! Keep stale protocol objects deliberately. Both the absence of a send
//! event and EOF on the supplied pipe are observable to the clients.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write, pipe};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use rustix::fs::{OFlags, fcntl_setfl};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    self as device, ExtDataControlDeviceV1 as Device,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1 as Manager;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::{
    self as offer, ExtDataControlOfferV1 as Offer,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{
    self as source, ExtDataControlSourceV1 as Source,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1 as LockManager;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self as lock, ExtSessionLockV1 as Lock,
};
use yambaru::TestInput;
use yambaru_wayland::Session;

use super::super::{DISPLAY, Server, isolated, server};
use super::Peer;
use super::wire::{MIME, Offer as AppOffer};

#[derive(Default, Debug, PartialEq)]
struct Changes {
    clipboard: Vec<Option<Offer>>,
    primary: Vec<Option<Offer>>,
    cancelled: Vec<&'static str>,
    sent: Vec<&'static str>,
}

impl Changes {
    fn both(&self) -> (Offer, Offer) {
        let ([Some(copy)], [Some(selected)]) = (self.clipboard.as_slice(), self.primary.as_slice())
        else {
            panic!("expected new offers on both channels: {self:?}");
        };
        (copy.clone(), selected.clone())
    }

    fn empty(&self) {
        assert_eq!(self.clipboard, [None]);
        assert_eq!(self.primary, [None]);
    }
}

#[derive(Default)]
struct Events {
    incoming: Option<Offer>,
    types: Vec<String>,
    changes: Changes,
    locked: bool,
}

delegate_noop!(Events: Manager);
delegate_noop!(Events: LockManager);
delegate_noop!(Events: ignore WlSeat);

impl Dispatch<WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<Device, ()> for Events {
    event_created_child!(Events, Device, [device::EVT_DATA_OFFER_OPCODE => (Offer, ())]);

    fn event(
        state: &mut Self,
        _: &Device,
        event: device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (channel, offer) = match event {
            device::Event::DataOffer { id } => {
                assert!(state.incoming.replace(id).is_none());
                return;
            }
            device::Event::Selection { id } => (&mut state.changes.clipboard, id),
            device::Event::PrimarySelection { id } => (&mut state.changes.primary, id),
            _ => panic!("unexpected data-control device event {event:?}"),
        };
        assert_eq!(state.incoming.take(), offer);
        if offer.is_some() {
            assert_eq!(std::mem::take(&mut state.types), [MIME]);
        }
        channel.push(offer);
    }
}

impl Dispatch<Offer, ()> for Events {
    fn event(
        state: &mut Self,
        offer: &Offer,
        event: offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert_eq!(state.incoming.as_ref(), Some(offer));
        if let offer::Event::Offer { mime_type } = event {
            state.types.push(mime_type);
        }
    }
}

impl Dispatch<Source, &'static str> for Events {
    fn event(
        state: &mut Self,
        _: &Source,
        event: source::Event,
        text: &&'static str,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            source::Event::Cancelled => state.changes.cancelled.push(text),
            source::Event::Send { mime_type, fd } => {
                assert_eq!(mime_type, MIME);
                File::from(fd).write_all(text.as_bytes()).unwrap();
                state.changes.sent.push(text);
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<Lock, ()> for Events {
    fn event(
        state: &mut Self,
        _: &Lock,
        event: lock::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, lock::Event::Locked));
        state.locked = true;
    }
}

fn private(
    server: &Server,
    admit: fn(&mut Session, UnixStream) -> io::Result<()>,
) -> (Connection, GlobalList, EventQueue<Events>) {
    let (socket, peer) = UnixStream::pair().unwrap();
    server.call(move |s| admit(s, socket)).unwrap();
    let connection = Connection::from_socket(peer).unwrap();
    let (globals, queue) = registry_queue_init(&connection).unwrap();
    (connection, globals, queue)
}

struct Controller {
    connection: Connection,
    queue: EventQueue<Events>,
    events: Events,
    manager: Manager,
    device: Device,
    seat: WlSeat,
}

impl Controller {
    fn new(server: &Server) -> Self {
        let (connection, globals, queue) = private(server, Session::admit_clipboard_manager);
        let qh = queue.handle();
        let seat = globals.contents().with_list(|entries| {
            for entry in entries {
                assert!(!matches!(
                    entry.interface.as_str(),
                    "zwlr_layer_shell_v1"
                        | "ext_session_lock_manager_v1"
                        | "ext_workspace_manager_v1"
                        | "ext_image_copy_capture_manager_v1"
                        | "zwlr_data_control_manager_v1"
                ));
            }
            entries
                .iter()
                .find(|g| g.interface == "wl_seat")
                .unwrap()
                .name
        });
        let seat = globals.registry().bind(seat, 1, &qh, ());
        let manager: Manager = globals.bind(&qh, 1..=1, ()).unwrap();
        let device = manager.get_data_device(&seat, &qh, ());
        Self {
            connection,
            queue,
            events: Events::default(),
            manager,
            device,
            seat,
        }
    }

    fn sync(&mut self) -> Changes {
        self.queue.roundtrip(&mut self.events).unwrap();
        std::mem::take(&mut self.events.changes)
    }

    fn source(&self, text: &'static str) -> Source {
        let source = self.manager.create_data_source(&self.queue.handle(), text);
        source.offer(MIME.to_owned());
        source
    }

    fn read(&mut self, offer: &Offer, from: &mut Peer, mime: &str, expected: Option<&str>) {
        payload(expected, |fd| {
            offer.receive(mime.to_owned(), fd.as_fd());
            assert_eq!(self.sync(), Changes::default());
            assert_eq!(from.sync().sent, expected.as_slice());
        });
    }

    fn paste(&mut self, offer: &AppOffer, to: &mut Peer, expected: Option<&str>) {
        payload(expected, |fd| {
            match offer {
                AppOffer::Clipboard(offer) => offer.receive(MIME.to_owned(), fd.as_fd()),
                AppOffer::Primary(offer) => offer.receive(MIME.to_owned(), fd.as_fd()),
            }
            assert!(to.sync().sent.is_empty());
            assert_eq!(self.sync().sent, expected.as_slice());
        });
    }
}

fn payload(expected: Option<&str>, request: impl FnOnce(&std::io::PipeWriter)) {
    let (mut reader, writer) = pipe().unwrap();
    fcntl_setfl(&reader, OFlags::NONBLOCK).unwrap();
    fcntl_setfl(&writer, OFlags::NONBLOCK).unwrap();
    request(&writer);
    drop(writer);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, expected.unwrap_or_default().as_bytes());
}

fn run(name: &str, check: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                check(runtime, server)
            });
        },
    );
}

fn original(runtime: &Path, server: &Server) -> Peer {
    let mut a = Peer::new(runtime, "A");
    a.map();
    a.sync();
    a.copy(server, 1, "original");
    a.select(server, 3, "selected");
    a
}

#[test]
#[ignore = "requires the private desktop fixture"]
fn background_access_follows_ownership_not_focus() {
    run(
        "selection::control::background_access_follows_ownership_not_focus",
        |runtime, server| {
            let mut a = original(runtime, server);
            let named = UnixStream::connect(runtime.join(DISPLAY)).unwrap();
            assert_eq!(
                server
                    .call(move |s| s.admit_clipboard_manager(named))
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidInput
            );
            let mut manager = Controller::new(server);
            let (socket, _peer) = UnixStream::pair().unwrap();
            assert_eq!(
                server
                    .call(move |s| s.admit_clipboard_manager(socket))
                    .unwrap_err()
                    .kind(),
                ErrorKind::AlreadyExists
            );
            let (copy, primary) = manager.sync().both();
            let mut b = Peer::new(runtime, "B");
            b.map();
            b.sync();
            a.sync();
            manager.read(&copy, &mut a, MIME, Some("original"));
            manager.read(&copy, &mut a, "image/png", None);
            manager.read(&primary, &mut a, MIME, Some("selected"));

            b.copy(server, 5, "new");
            let changed = manager.sync();
            assert!(changed.primary.is_empty());
            let [Some(new)] = changed.clipboard.as_slice() else {
                panic!("missing copy")
            };
            manager.read(&copy, &mut a, MIME, None);
            manager.read(new, &mut b, MIME, Some("new"));
            manager.read(&primary, &mut a, MIME, Some("selected"));
            manager.device.destroy();
            manager.read(new, &mut b, MIME, None);
            manager.device =
                manager
                    .manager
                    .get_data_device(&manager.seat, &manager.queue.handle(), ());
            let (late, _) = manager.sync().both();
            manager.read(&late, &mut b, MIME, Some("new"));
            let clip = manager.source("manager copy");
            let selection = manager.source("manager selection");
            manager.device.set_selection(Some(&clip));
            manager.device.set_primary_selection(Some(&selection));
            manager.sync().both();
            let changed = b.sync();
            assert_eq!(changed.cancelled, ["new"]);
            assert_eq!(a.sync().cancelled, ["selected"]);
            let old = changed.clipboard();
            manager.paste(&old, &mut b, Some("manager copy"));
            manager.paste(&changed.primary(), &mut b, Some("manager selection"));
            manager.device.set_primary_selection(None);
            assert_eq!(manager.sync().cancelled, ["manager selection"]);
            assert_eq!(b.sync().primary, [None]);
            manager.paste(&changed.primary(), &mut b, None);
            manager.paste(&old, &mut b, Some("manager copy"));
            server.call(Session::clipboard_manager_exited);
            assert_eq!(b.sync().clipboard, [None]);
            assert!(manager.queue.roundtrip(&mut manager.events).is_err());
            b.copy(server, 7, "restored");
        },
    );
}

#[test]
#[ignore = "requires the private desktop fixture"]
fn locked_and_inactive_desktops_retire_both_grants() {
    run(
        "selection::control::locked_and_inactive_desktops_retire_both_grants",
        |runtime, server| {
            let mut a = original(runtime, server);
            let mut manager = Controller::new(server);
            let prepared = manager.source("late");
            let (copy, primary) = manager.sync().both();
            let (conn, globals, mut queue) = private(server, Session::admit_locker);
            let qh = queue.handle();
            assert!(globals.bind::<Manager, _, _>(&qh, 1..=1, ()).is_err());
            let locker: LockManager = globals.bind(&qh, 1..=1, ()).unwrap();
            let lock = locker.lock(&qh, ());
            let mut events = Events::default();
            while !events.locked {
                queue.blocking_dispatch(&mut events).unwrap();
            }
            manager.sync().empty();
            manager.read(&copy, &mut a, MIME, None);
            manager.read(&primary, &mut a, MIME, None);
            manager.device.set_selection(None);
            let denied = manager.source("denied");
            manager.device.set_primary_selection(Some(&denied));
            assert_eq!(manager.sync().cancelled, ["denied"]);
            let while_locked =
                manager
                    .manager
                    .get_data_device(&manager.seat, &manager.queue.handle(), ());
            manager.sync().empty();
            while_locked.destroy();
            manager.sync();
            server.frames(
                move |_| {
                    lock.unlock_and_destroy();
                    conn.flush().unwrap();
                },
                |s| !s.locked(),
            );
            let (restored, selection) = manager.sync().both();
            manager.device.set_selection(Some(&prepared));
            assert_eq!(manager.sync().cancelled, ["late"]);
            manager.read(&copy, &mut a, MIME, None);
            manager.read(&primary, &mut a, MIME, None);
            manager.read(&restored, &mut a, MIME, Some("original"));
            manager.read(&selection, &mut a, MIME, Some("selected"));
            for id in [0, 1] {
                server.input(TestInput::RemoveOutput(id));
            }
            manager.sync().empty();
            manager.read(&restored, &mut a, MIME, None);
            manager.read(&selection, &mut a, MIME, None);
            manager
                .device
                .set_selection(Some(&manager.source("inactive")));
            assert_eq!(manager.sync().cancelled, ["inactive"]);
            server.refresh(|s| {
                s.workspace_replug(0).unwrap();
            });
            let (fresh, _) = manager.sync().both();
            manager.read(&restored, &mut a, MIME, None);
            manager.read(&fresh, &mut a, MIME, Some("original"));
        },
    );
}

#[test]
#[ignore = "requires the private desktop fixture"]
fn sources_are_single_use_and_mime_types_are_sealed() {
    run(
        "selection::control::sources_are_single_use_and_mime_types_are_sealed",
        |runtime, server| {
            let mut a = original(runtime, server);
            for reuse in [false, true] {
                let mut manager = Controller::new(server);
                let source = manager.source("sealed");
                manager.device.set_selection(Some(&source));
                manager.sync();
                if reuse {
                    manager.device.set_primary_selection(Some(&source));
                } else {
                    source.offer("image/png".into());
                }
                assert!(manager.queue.roundtrip(&mut manager.events).is_err());
                let error = manager.connection.protocol_error().unwrap();
                if reuse {
                    assert_eq!(error.object_interface, "ext_data_control_device_v1");
                    assert_eq!(error.code, device::Error::UsedSource as u32);
                } else {
                    assert_eq!(error.object_interface, "ext_data_control_source_v1");
                    assert_eq!(error.code, source::Error::InvalidOffer as u32);
                }
                server.call(Session::clipboard_manager_exited);
                assert_eq!(a.sync().clipboard.last(), Some(&None));
            }
        },
    );
}
