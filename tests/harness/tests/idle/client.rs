use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::{
    Event, ExtIdleNotificationV1 as Notification,
};
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notifier_v1::ExtIdleNotifierV1 as Notifier;
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1 as Manager;
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1 as Inhibitor;

use super::common::{Client, TIMEOUT};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Edge {
    Idle(u32),
    Resumed(u32),
}

#[derive(Default)]
struct Wire {
    seat: Option<wl_seat::WlSeat>,
    notifier: Option<Notifier>,
    manager: Option<Manager>,
    events: Vec<Edge>,
}

pub(super) struct Probe {
    queue: EventQueue<Wire>,
    wire: Wire,
}

impl Probe {
    pub(super) fn bind(app: &mut Client) -> Self {
        let connection = app.client.connection();
        let mut queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        app.sync();
        let mut wire = Wire::default();
        queue.dispatch_pending(&mut wire).unwrap();
        Self { queue, wire }
    }

    pub(super) fn watch(&self, timeout: u32) -> Notification {
        self.wire.notifier.as_ref().unwrap().get_idle_notification(
            timeout,
            self.wire.seat.as_ref().unwrap(),
            &self.queue.handle(),
            timeout,
        )
    }

    pub(super) fn inhibit(&self, app: &Client) -> Inhibitor {
        self.wire.manager.as_ref().unwrap().create_inhibitor(
            app.client.surface(),
            &self.queue.handle(),
            (),
        )
    }

    pub(super) fn destroy_managers(&self) {
        self.wire.manager.as_ref().unwrap().destroy();
        self.wire.notifier.as_ref().unwrap().destroy();
    }

    // The server answers sync during protocol dispatch, then checks idle at
    // the end of that turn. A second barrier includes any resulting events.
    pub(super) fn expect(&mut self, app: &mut Client, expected: &[Edge]) {
        app.sync();
        app.sync();
        self.queue.dispatch_pending(&mut self.wire).unwrap();
        assert_eq!(self.wire.events, expected);
        self.wire.events.clear();
    }

    // Do not send another sync: a quiet seat must wake on its own timer.
    pub(super) fn wait(&mut self, expected: &[Edge]) {
        self.queue.flush().unwrap();
        let until = Instant::now() + TIMEOUT;
        loop {
            self.queue.dispatch_pending(&mut self.wire).unwrap();
            if self.wire.events.len() >= expected.len() {
                assert_eq!(self.wire.events, expected);
                self.wire.events.clear();
                return;
            }
            let remaining = until
                .checked_duration_since(Instant::now())
                .expect("idle event timeout");
            let Some(read) = self.queue.prepare_read() else {
                continue;
            };
            let mut fds = [PollFd::from_borrowed_fd(
                read.connection_fd(),
                PollFlags::IN,
            )];
            match poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())) {
                Err(rustix::io::Errno::INTR) => continue,
                result => assert_eq!(result.unwrap(), 1, "waiting for {expected:?}"),
            }
            read.read().unwrap();
        }
    }
}

delegate_noop!(Wire: ignore wl_seat::WlSeat);
delegate_noop!(Wire: Notifier);
delegate_noop!(Wire: Manager);
delegate_noop!(Wire: Inhibitor);

impl Dispatch<wl_registry::WlRegistry, ()> for Wire {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_seat" => state.seat = Some(registry.bind(name, 1, qh, ())),
            "ext_idle_notifier_v1" => {
                assert_eq!(version, 1);
                state.notifier = Some(registry.bind(name, version, qh, ()));
            }
            "zwp_idle_inhibit_manager_v1" => {
                assert_eq!(version, 1);
                state.manager = Some(registry.bind(name, version, qh, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<Notification, u32> for Wire {
    fn event(
        state: &mut Self,
        _: &Notification,
        event: Event,
        timeout: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(match event {
            Event::Idled => Edge::Idle(*timeout),
            Event::Resumed => Edge::Resumed(*timeout),
            _ => unreachable!("version 1 notifications"),
        });
    }
}
