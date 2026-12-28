use smithay::wayland::compositor::with_states;
use wayland_protocols::wp::color_representation::v1::server::wp_color_representation_manager_v1 as manager;
use wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::{
    AlphaMode, Coefficients, Error, Range, Request,
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use yambaru_color::Alpha;

use super::{Representation, Represented, State, pending};

const MODES: [(AlphaMode, Alpha); 3] = [
    (AlphaMode::PremultipliedElectrical, Alpha::Encoded),
    (AlphaMode::PremultipliedOptical, Alpha::Linear),
    (AlphaMode::Straight, Alpha::Straight),
];

impl GlobalDispatch<Representation, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Representation>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        for (mode, _) in MODES {
            manager.supported_alpha_mode(mode);
        }
        manager.supported_coefficients_and_ranges(Coefficients::Identity, Range::Full);
        manager.done();
    }
}

impl Dispatch<Representation, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        manager: &Representation,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetSurface { id, surface } = request {
            let extension = init.init(id, surface.downgrade());
            with_states(&surface, |data| {
                let mut pending = pending(data).borrow_mut();
                if pending.represented.is_some() {
                    manager.post_error(
                        manager::Error::SurfaceExists,
                        "color representation already bound",
                    );
                } else {
                    pending.represented = Some(extension.downgrade());
                }
            });
        }
    }
}

impl Dispatch<Represented, Weak<WlSurface>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        extension: &Represented,
        request: Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Ok(surface) = surface.upgrade() else {
            if !matches!(request, Request::Destroy) {
                extension.post_error(Error::Inert, "surface was destroyed");
            }
            return;
        };
        with_states(&surface, |data| {
            let mut pending = pending(data).borrow_mut();
            match request {
                Request::Destroy => {
                    pending.represented = None;
                    pending.chroma = false;
                    pending.source.alpha = Alpha::Encoded;
                }
                Request::SetAlphaMode { alpha_mode } => {
                    if let Some((_, alpha)) = MODES
                        .iter()
                        .find(|(mode, _)| alpha_mode == WEnum::Value(*mode))
                    {
                        pending.source.alpha = *alpha;
                    } else {
                        extension.post_error(Error::AlphaMode, "unsupported alpha mode");
                    }
                }
                Request::SetCoefficientsAndRange {
                    coefficients,
                    range,
                } => {
                    // All admitted formats are full-range RGB, including
                    // those committed without explicit matrix coefficients.
                    if coefficients != WEnum::Value(Coefficients::Identity)
                        || range != WEnum::Value(Range::Full)
                    {
                        extension.post_error(Error::Coefficients, "expected full-range RGB");
                    }
                }
                Request::SetChromaLocation { chroma_location } => {
                    if matches!(chroma_location, WEnum::Unknown(_)) {
                        extension.post_error(Error::ChromaLocation, "invalid chroma location");
                    } else {
                        pending.chroma = true;
                    }
                }
                _ => unreachable!(),
            }
        });
    }
}

pub(super) fn incompatible(extension: &Weak<Represented>) {
    if let Ok(extension) = extension.upgrade() {
        extension.post_error(Error::PixelFormat, "RGB has no subsampled chroma");
    }
}
