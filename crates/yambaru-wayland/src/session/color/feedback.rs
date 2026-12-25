use std::cell::RefCell;
use std::collections::HashSet;

use smithay::output::{Output, WeakOutput};
use smithay::wayland::compositor::with_states;
use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1::{self as head, WpColorManagementOutputV1 as Head},
    wp_color_management_surface_feedback_v1::{
        self as feedback, WpColorManagementSurfaceFeedbackV1 as Feedback,
    },
    wp_image_description_v1::Cause,
};
use wayland_server::backend::ClientId;
use wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, New, Resource, Weak};
use yambaru_color::Target;

use super::State;
use super::description::{Description, Image};

struct Signal {
    current: Option<Description>,
    observers: HashSet<Weak<Head>>,
    surfaces: HashSet<Weak<WlSurface>>,
}

fn signal(output: &Output) -> &RefCell<Signal> {
    output.user_data().get_or_insert(|| {
        RefCell::new(Signal {
            current: Some(Description::SDR),
            observers: HashSet::new(),
            surfaces: HashSet::new(),
        })
    })
}

#[derive(Default)]
struct Link {
    primary: Option<WeakOutput>,
    observers: HashSet<Weak<Feedback>>,
}

impl Link {
    fn description(&self) -> Description {
        self.primary
            .as_ref()
            .and_then(WeakOutput::upgrade)
            .and_then(|output| signal(&output).borrow().current)
            .unwrap_or(Description::SDR)
    }

    fn notify(&self, description: Description) {
        for observer in &self.observers {
            if let Ok(observer) = observer.upgrade() {
                observer.preferred_changed(description.identity());
            }
        }
    }
}

/// A head is published in SDR. Change the signal only after a confirmed
/// transition. Withdrawing this wl_output global permanently retires it.
pub(in crate::session) fn output(output: &Output, target: Option<Target>) {
    let mut signal = signal(output).borrow_mut();
    let next = target.map(Description::output);
    let Some(previous) = signal.current else {
        return;
    };
    if Some(previous) == next {
        return;
    }
    signal.current = next;
    if next.is_some() {
        let mut clients = Vec::new();
        for observer in &signal.observers {
            if let Ok(observer) = observer.upgrade() {
                observer.image_description_changed();
                if let Some(client) = observer.client()
                    && !clients.contains(&client)
                {
                    clients.push(client);
                }
            }
        }
        for client in clients {
            for resource in output.client_outputs(&client) {
                if resource.version() >= 2 {
                    resource.done();
                }
            }
        }
    }
    let preferred = next.unwrap_or(Description::SDR);
    if preferred != previous {
        for surface in &signal.surfaces {
            if let Ok(surface) = surface.upgrade() {
                with_states(&surface, |data| {
                    data.data_map
                        .get::<RefCell<Link>>()
                        .unwrap()
                        .borrow()
                        .notify(preferred);
                });
            }
        }
    }
}

/// The client can ask for a preference after the first successful flip.
/// Remember the association even if it has no observers yet.
pub(in crate::session) fn preferred(surface: &WlSurface, output: Option<&Output>) {
    with_states(surface, |data| {
        let mut link = data
            .data_map
            .get_or_insert(RefCell::<Link>::default)
            .borrow_mut();
        let primary = output.map(Output::downgrade);
        if link.primary == primary {
            return;
        }
        let previous = link.description();
        if let Some(old) = link.primary.take().and_then(|old| old.upgrade()) {
            signal(&old)
                .borrow_mut()
                .surfaces
                .remove(&surface.downgrade());
        }
        if let Some(output) = output {
            signal(output)
                .borrow_mut()
                .surfaces
                .insert(surface.downgrade());
        }
        link.primary = primary;
        let next = link.description();
        if next != previous {
            link.notify(next);
        }
    });
}

pub(in crate::session) fn forget(surface: &WlSurface) {
    with_states(surface, |data| {
        if let Some(link) = data.data_map.get::<RefCell<Link>>()
            && let Some(output) = link
                .borrow_mut()
                .primary
                .take()
                .and_then(|output| output.upgrade())
        {
            signal(&output)
                .borrow_mut()
                .surfaces
                .remove(&surface.downgrade());
        }
    });
}

pub(super) fn watch_output(init: &mut DataInit<'_, State>, id: New<Head>, resource: WlOutput) {
    let output = Output::from_resource(&resource);
    let observer = init.init(id, output.as_ref().map(Output::downgrade));
    if let Some(output) = output {
        signal(&output)
            .borrow_mut()
            .observers
            .insert(observer.downgrade());
    }
}

impl Dispatch<Head, Option<WeakOutput>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Head,
        request: head::Request,
        output: &Option<WeakOutput>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let head::Request::GetImageDescription { image_description } = request {
            let current = output
                .as_ref()
                .and_then(WeakOutput::upgrade)
                .and_then(|output| signal(&output).borrow().current);
            Image::create(
                init,
                image_description,
                current.ok_or(Cause::NoOutput),
                true,
            );
        }
    }

    fn destroyed(_: &mut Self, _: ClientId, observer: &Head, output: &Option<WeakOutput>) {
        if let Some(output) = output.as_ref().and_then(WeakOutput::upgrade) {
            signal(&output)
                .borrow_mut()
                .observers
                .remove(&observer.downgrade());
        }
    }
}

pub(super) fn watch_surface(init: &mut DataInit<'_, State>, id: New<Feedback>, surface: WlSurface) {
    let feedback = init.init(id, surface.downgrade());
    with_states(&surface, |data| {
        data.data_map
            .get_or_insert(RefCell::<Link>::default)
            .borrow_mut()
            .observers
            .insert(feedback.downgrade());
    });
}

impl Dispatch<Feedback, Weak<WlSurface>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        feedback: &Feedback,
        request: feedback::Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        use feedback::Request;
        let image = match request {
            Request::GetPreferred { image_description }
            | Request::GetPreferredParametric { image_description } => image_description,
            _ => return,
        };
        let Ok(surface) = surface.upgrade() else {
            init.init(image, Image::default());
            feedback.post_error(feedback::Error::Inert, "surface was destroyed");
            return;
        };
        let preferred = with_states(&surface, |data| {
            data.data_map
                .get::<RefCell<Link>>()
                .unwrap()
                .borrow()
                .description()
        });
        Image::create(init, image, Ok(preferred), true);
    }

    fn destroyed(_: &mut Self, _: ClientId, feedback: &Feedback, surface: &Weak<WlSurface>) {
        if let Ok(surface) = surface.upgrade() {
            with_states(&surface, |data| {
                data.data_map
                    .get::<RefCell<Link>>()
                    .unwrap()
                    .borrow_mut()
                    .observers
                    .remove(&feedback.downgrade());
            });
        }
    }
}
