use std::cell::Cell;
use std::time::{Duration, Instant};

use smithay::wayland::compositor::with_states;
use wayland_protocols::ext::idle_notify::v1::server::ext_idle_notification_v1;
use wayland_protocols::ext::idle_notify::v1::server::ext_idle_notifier_v1::{
    self as notifier, ExtIdleNotifierV1 as Notifier,
};
use wayland_protocols::wp::idle_inhibit::zv1::server::zwp_idle_inhibit_manager_v1::{
    self as manager, ZwpIdleInhibitManagerV1 as Manager,
};
use wayland_protocols::wp::idle_inhibit::zv1::server::zwp_idle_inhibitor_v1::{
    self as inhibitor, ZwpIdleInhibitorV1 as Inhibitor,
};
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};

use super::{Notification, State, Timer};

pub(super) fn install(display: &DisplayHandle) {
    display.create_global::<State, Notifier, _>(1, ());
    display.create_global::<State, Manager, _>(1, ());
}

impl GlobalDispatch<Notifier, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Notifier>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Notifier, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Notifier,
        request: notifier::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let notifier::Request::GetIdleNotification { id, timeout, seat } = request {
            let notification = init.init(id, ());
            if state.seat.owns(&seat) {
                let delay = Duration::from_millis(u64::from(timeout));
                state
                    .idle
                    .watches
                    .insert(notification, Timer::new(Instant::now(), delay));
            }
        }
    }
}

impl Dispatch<Notification, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Notification,
        _: ext_idle_notification_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // The only request is the destructor. Disconnect takes the same path.
    }

    fn destroyed(state: &mut Self, _: ClientId, notification: &Notification, _: &()) {
        state.idle.watches.remove(notification);
    }
}

impl GlobalDispatch<Manager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

// Count on the actual surface, not its reusable protocol ID. The count
// survives unmapping but disappears with the surface even if a client keeps
// its inhibitors alive.
#[derive(Default)]
struct Inhibitors(Cell<usize>);

pub(super) fn inhibited(surface: &WlSurface) -> bool {
    with_states(surface, |data| {
        data.data_map
            .get::<Inhibitors>()
            .is_some_and(|count| count.0.get() != 0)
    })
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::CreateInhibitor { id, surface } = request {
            init.init(id, surface.downgrade());
            with_states(&surface, |data| {
                let count = data.data_map.get_or_insert(Inhibitors::default);
                count.0.set(count.0.get() + 1);
            });
            state.idle.inhibitors += 1;
        }
    }
}

impl Dispatch<Inhibitor, Weak<WlSurface>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Inhibitor,
        _: inhibitor::Request,
        _: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Keep every inhibitor independent, including on manager destruction.
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &Inhibitor, surface: &Weak<WlSurface>) {
        state.idle.inhibitors -= 1;
        if let Ok(surface) = surface.upgrade() {
            with_states(&surface, |data| {
                let count = data
                    .data_map
                    .get::<Inhibitors>()
                    .expect("registered idle inhibitor");
                count.0.set(count.0.get() - 1);
            });
        }
    }
}
