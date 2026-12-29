use std::io::{Read, pipe};
use std::os::fd::AsFd;
use std::path::Path;
use std::time::Instant;

use rustix::fs::{OFlags, fcntl_setfl};
use wayland_client::EventQueue;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1;
use yambaru::TestInput::{Button, Key, Motion};

use self::wire::{MIME, Notices, Offer, Wire};
use super::common::{BTN_LEFT, TIMEOUT};
use super::{Client, Event, Server};

mod control;
mod wire;

struct Peer {
    app: Client,
    queue: EventQueue<Wire>,
    wire: Wire,
    clipboard: WlDataDevice,
    primary: ZwpPrimarySelectionDeviceV1,
}

impl Peer {
    fn new(runtime: &Path, name: &'static str) -> Self {
        let mut app = Client::configured(runtime, name, 320, 480);
        let connection = app.client.connection();
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        connection.display().get_registry(&qh, ());
        app.sync();
        let mut wire = Wire::default();
        queue.dispatch_pending(&mut wire).unwrap();
        let seat = app.client.seat().unwrap();
        let clipboard = wire
            .clipboard
            .as_ref()
            .unwrap()
            .get_data_device(seat, &qh, ());
        let primary = wire.primary.as_ref().unwrap().get_device(seat, &qh, ());
        Self {
            app,
            queue,
            wire,
            clipboard,
            primary,
        }
    }

    fn map(&mut self) -> u32 {
        self.app.present(320, 480);
        self.app.expect(Event::KeyboardFocus(true));
        self.app.output()
    }

    // One bounded display sync on the shared connection also fences every
    // earlier selection request. Only dispatch the extension queue afterwards.
    fn sync(&mut self) -> Notices {
        self.app.sync();
        self.queue.dispatch_pending(&mut self.wire).unwrap();
        std::mem::take(&mut self.wire.notices)
    }

    fn serial(&mut self, server: &Server, time: u32) -> u32 {
        server.input(Key(30, true, time));
        server.input(Key(30, false, time + 1));
        let Event::Key { serial, .. } = self.app.take("key press", |e| matches!(e, Event::Key { key: 30, pressed: true, time: stamp, .. } if *stamp == time)) else {
            unreachable!()
        };
        serial
    }

    fn copy(&mut self, server: &Server, time: u32, text: &'static str) {
        let serial = self.serial(server, time);
        let source = self
            .wire
            .clipboard
            .as_ref()
            .unwrap()
            .create_data_source(&self.queue.handle(), text);
        source.offer(MIME.into());
        self.clipboard.set_selection(Some(&source), serial);
        assert!(self.sync().cancelled.is_empty());
    }

    fn select(&mut self, server: &Server, time: u32, text: &'static str) {
        let serial = self.serial(server, time);
        let source = self
            .wire
            .primary
            .as_ref()
            .unwrap()
            .create_source(&self.queue.handle(), text);
        source.offer(MIME.into());
        self.primary.set_selection(Some(&source), serial);
        assert!(self.sync().cancelled.is_empty());
    }
}

fn focus(server: &Server, from: &mut Peer, to: &mut Peer, x: f64, time: u32) {
    server.input(Motion(x, 200., time));
    for (down, stamp) in [(true, time + 1), (false, time + 2)] {
        server.input(Button(BTN_LEFT, down, stamp));
        to.app.left_button(down, stamp);
    }
    from.app.expect(Event::KeyboardFocus(false));
    to.app.expect(Event::KeyboardFocus(true));
}

impl Offer {
    fn transfer(&self, to: &mut Peer, from: &mut Peer, expected: Option<&str>) {
        let (mut reader, writer) = pipe().unwrap();
        fcntl_setfl(&reader, OFlags::NONBLOCK).unwrap();
        fcntl_setfl(&writer, OFlags::NONBLOCK).unwrap();
        match self {
            Self::Clipboard(offer) => offer.receive(MIME.into(), writer.as_fd()),
            Self::Primary(offer) => offer.receive(MIME.into(), writer.as_fd()),
        }
        drop(writer);
        assert_eq!(to.sync(), Notices::default());
        let events = from.sync();
        assert_eq!(events.sent, expected.as_slice());
        // Both peers have now dispatched through the transfer. Require EOF
        // even for denied reads: a leaked writer reports WouldBlock instead.
        let mut bytes = [0; 64];
        let expected = expected.unwrap_or_default().as_bytes();
        let payload = &mut bytes[..expected.len()];
        reader.read_exact(payload).unwrap();
        assert_eq!(payload, expected);
        assert_eq!(reader.read(&mut bytes).unwrap(), 0);
    }
}

pub(super) fn exchange(runtime: &Path, server: &Server) {
    const FIRST: &str = "clipboard from A";
    const PRIMARY: &str = "selection from B";
    const SECOND: &str = "second copy from A";
    const LAST: &str = "replacement from B";

    server.call(|s| s.workspace_open_on(0).unwrap());
    let mut a = Peer::new(runtime, "A");
    let output = a.map();
    a.sync();
    server.call(|s| s.workspace_open_on(0).unwrap());
    let mut b = Peer::new(runtime, "B");
    b.sync();
    a.copy(server, 1, FIRST);
    assert_eq!(b.sync(), Notices::default());
    assert_eq!(b.map(), output);
    a.app.expect(Event::KeyboardFocus(false));
    a.sync();
    let old_copy = b.sync().clipboard();
    old_copy.transfer(&mut b, &mut a, Some(FIRST));

    b.select(server, 3, PRIMARY);
    assert_eq!(a.sync(), Notices::default());
    focus(server, &mut b, &mut a, 140., 5);
    assert_eq!(b.sync().primary, [None]);
    let old_primary = a.sync().primary();
    old_copy.transfer(&mut b, &mut a, None);
    old_primary.transfer(&mut a, &mut b, Some(PRIMARY));

    let serial = a.serial(server, 8);
    a.clipboard.set_selection(None, serial);
    let clear = a.sync();
    assert_eq!(clear.clipboard, [None]);
    assert_eq!(clear.cancelled, [FIRST]);
    assert!(clear.primary.is_empty());
    old_primary.transfer(&mut a, &mut b, Some(PRIMARY));
    a.copy(server, 10, SECOND);
    assert_eq!(b.sync(), Notices::default());

    focus(server, &mut a, &mut b, 490., 12);
    assert_eq!(a.sync().primary, [None]);
    let fresh = b.sync().clipboard();
    old_primary.transfer(&mut a, &mut b, None);
    old_copy.transfer(&mut b, &mut a, None);
    fresh.transfer(&mut b, &mut a, Some(SECOND));
    b.copy(server, 15, LAST);
    let replaced = a.sync();
    assert_eq!(replaced.cancelled, [SECOND]);
    assert!(replaced.clipboard.is_empty());
    fresh.transfer(&mut b, &mut a, None);

    focus(server, &mut b, &mut a, 140., 17);
    assert_eq!(b.sync().primary, [None]);
    let offers = a.sync();
    old_primary.transfer(&mut a, &mut b, None);
    offers.clipboard().transfer(&mut a, &mut b, Some(LAST));
    offers.primary().transfer(&mut a, &mut b, Some(PRIMARY));

    // Disconnect without clearing either source. A sync on A cannot order
    // B's disconnect, so fence until both null selections arrive.
    drop((old_copy, fresh, b));
    let deadline = Instant::now() + TIMEOUT;
    let mut gone = a.sync();
    while gone.clipboard.is_empty() || gone.primary.is_empty() {
        assert!(
            Instant::now() < deadline,
            "source still advertised: {gone:?}"
        );
        let notices = a.sync();
        gone.clipboard.extend(notices.clipboard);
        gone.primary.extend(notices.primary);
    }
    assert_eq!(gone.clipboard, [None]);
    assert_eq!(gone.primary, [None]);
    a.app.client.close().unwrap();
}
