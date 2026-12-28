//! Only the GPU compositor can interpret these source descriptions. Surface
//! requests mutate pending state; the buffer transaction copies it exactly
//! once, before Smithay can apply a synchronized ancestor's implicit commit.

mod description;
mod feedback;
mod representation;

use std::cell::RefCell;
use std::sync::Mutex;

use description::{Image, Parameters};
pub(super) use feedback::{forget, output, preferred};
use smithay::wayland::compositor::{SurfaceData, with_states};
use wayland_protocols::wp::color_management::v1::server::wp_color_management_surface_v1::{
    self as surface, WpColorManagementSurfaceV1 as Managed,
};
use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::{
    self as manager, RenderIntent, WpColorManagerV1 as Manager,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_icc_v1::{
    self as icc, WpImageDescriptionCreatorIccV1 as Icc,
};
use wayland_protocols::wp::color_representation::v1::server::wp_color_representation_manager_v1::WpColorRepresentationManagerV1 as Representation;
use wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::WpColorRepresentationSurfaceV1 as Represented;
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use yambaru_color::Color;

use super::State;

pub(super) fn register(display: &DisplayHandle) -> [GlobalId; 2] {
    [
        display.create_global::<State, Manager, _>(1, ()),
        display.create_global::<State, Representation, _>(1, ()),
    ]
}

#[derive(Default)]
struct Pending {
    managed: Option<Weak<Managed>>,
    represented: Option<Weak<Represented>>,
    source: Color,
    chroma: bool,
}

fn pending(data: &SurfaceData) -> &RefCell<Pending> {
    data.data_map.get_or_insert(RefCell::<Pending>::default)
}

pub(super) fn commit(data: &SurfaceData, attached: bool) -> Option<Color> {
    let Some(pending) = data.data_map.get::<RefCell<Pending>>() else {
        return Some(Color::SRGB);
    };
    let pending = pending.borrow();
    if pending.chroma && attached {
        representation::incompatible(pending.represented.as_ref().unwrap());
        return None;
    }
    Some(pending.source)
}

impl GlobalDispatch<Manager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        manager.supported_intent(RenderIntent::Perceptual);
        manager.supported_feature(manager::Feature::Parametric);
        for (primaries, transfer) in description::SUPPORTED {
            manager.supported_primaries_named(primaries);
            manager.supported_tf_named(transfer);
        }
        manager.done();
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        use manager::Request;
        match request {
            Request::GetSurface { id, surface } => {
                let managed = init.init(id, surface.downgrade());
                with_states(&surface, |data| {
                    let mut pending = pending(data).borrow_mut();
                    if pending.managed.is_some() {
                        manager.post_error(
                            manager::Error::SurfaceExists,
                            "color management already bound",
                        );
                    } else {
                        pending.managed = Some(managed.downgrade());
                    }
                });
            }
            Request::GetOutput { id, output } => feedback::watch_output(init, id, output),
            Request::GetSurfaceFeedback { id, surface } => {
                feedback::watch_surface(init, id, surface)
            }
            Request::CreateParametricCreator { obj } => {
                init.init(obj, Mutex::new(Parameters::default()));
            }
            Request::CreateIccCreator { obj } => {
                init.init(obj, ());
                manager.post_error(
                    manager::Error::UnsupportedFeature,
                    "ICC profiles not supported",
                );
            }
            Request::CreateWindowsScrgb { image_description } => {
                init.init(image_description, Image::default());
                manager.post_error(manager::Error::UnsupportedFeature, "scRGB not supported");
            }
            Request::Destroy => (),
            _ => unreachable!("only version 1 is advertised"),
        }
    }
}

impl Dispatch<Managed, Weak<WlSurface>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        managed: &Managed,
        request: surface::Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use surface::{Error, Request};
        let Ok(surface) = surface.upgrade() else {
            if !matches!(request, Request::Destroy) {
                managed.post_error(Error::Inert, "surface was destroyed");
            }
            return;
        };
        with_states(&surface, |data| {
            let mut pending = pending(data).borrow_mut();
            let source = match request {
                Request::Destroy => {
                    pending.managed = None;
                    Color::SRGB
                }
                Request::UnsetImageDescription => Color::SRGB,
                Request::SetImageDescription {
                    image_description,
                    render_intent,
                } => {
                    let Some(source) = image_description.data::<Image>().and_then(Image::source)
                    else {
                        managed.post_error(Error::ImageDescription, "description is not ready");
                        return;
                    };
                    if render_intent != WEnum::Value(RenderIntent::Perceptual) {
                        managed.post_error(Error::RenderIntent, "unsupported rendering intent");
                        return;
                    }
                    source
                }
                _ => unreachable!(),
            };
            pending.source = source.with_alpha(pending.source.alpha);
        });
    }
}

// Even a rejected constructor must initialize its new protocol ID before
// disconnecting the client. No ICC creator is ever successfully returned.
impl Dispatch<Icc, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Icc,
        _: icc::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        unreachable!("ICC creator requests fail at construction")
    }
}
