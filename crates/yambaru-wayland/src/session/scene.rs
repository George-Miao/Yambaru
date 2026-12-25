//! Front to back, shared by pixel composition and cursor targeting. A commit
//! does not replace these bounds until a presentation slot is available.

use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::{PopupManager, Window};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{
    RegionAttributes, SurfaceAttributes, SurfaceData, TraversalAction, with_states,
    with_surface_tree_downward,
};

use super::State;

type Location = Point<i32, Logical>;

pub(super) struct Layer {
    pub surface: WlSurface,
    pub bounds: Rectangle<i32, Logical>,
    window: Window,
    input: Option<RegionAttributes>,
}

fn bounds(data: &SurfaceData, origin: &Location) -> Option<Rectangle<i32, Logical>> {
    let view = data
        .data_map
        .get::<RendererSurfaceStateUserData>()?
        .lock()
        .unwrap()
        .view()?;
    Some(Rectangle::new(*origin + view.offset, view.dst))
}

fn tree(layers: &mut Vec<Layer>, window: &Window, root: &WlSurface, origin: Location) {
    with_surface_tree_downward(
        root,
        origin,
        |_, data, origin| match bounds(data, origin) {
            Some(rect) => TraversalAction::DoChildren(rect.loc),
            None => TraversalAction::SkipChildren,
        },
        |surface, data, origin| {
            if let Some(bounds) = bounds(data, origin) {
                layers.push(Layer {
                    surface: surface.clone(),
                    bounds,
                    window: window.clone(),
                    input: data
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .input_region
                        .clone(),
                });
            }
        },
        |_, _, _| true,
    );
}

struct PopupOrder(u64);

impl State {
    pub(super) fn track_order(&mut self, surface: &WlSurface) {
        self.popup_order += 1;
        with_states(surface, |data| {
            data.data_map
                .insert_if_missing(|| PopupOrder(self.popup_order))
        });
    }

    pub(super) fn publish(&mut self) {
        self.layers.clear();
        for window in self.space.elements().rev() {
            let root = window.toplevel().unwrap().wl_surface();
            let origin = self.space.element_location(window).unwrap();
            let mut popups: Vec<_> = PopupManager::popups_for_surface(root).collect();
            // A parent always predates its children. Smithay walks older
            // siblings first, but the newest popup must be above all of them.
            popups.sort_unstable_by_key(|(popup, _)| {
                with_states(popup.wl_surface(), |data| {
                    data.data_map.get::<PopupOrder>().unwrap().0
                })
            });
            for (popup, location) in popups.into_iter().rev() {
                tree(
                    &mut self.layers,
                    window,
                    popup.wl_surface(),
                    origin + location - popup.geometry().loc,
                );
            }
            tree(
                &mut self.layers,
                window,
                root,
                origin - window.geometry().loc,
            );
        }
        self.refocus();
    }

    pub(super) fn layer_at(&self, location: Point<f64, Logical>) -> Option<&Layer> {
        self.space.output_under(location).next()?;
        self.layers.iter().find(|layer| {
            layer.bounds.to_f64().contains(location)
                && layer.surface.is_alive()
                && layer.input.as_ref().is_none_or(|region| {
                    region.contains((location - layer.bounds.loc.to_f64()).to_i32_floor())
                })
        })
    }

    pub(super) fn window_at(&self, location: Point<f64, Logical>) -> Option<Window> {
        self.layer_at(location).map(|layer| layer.window.clone())
    }

    pub(super) fn retire_window(&mut self, window: &Window) {
        self.layers.retain(|layer| layer.window != *window);
    }

    pub(super) fn retire_surface(&mut self, surface: &WlSurface) {
        self.layers.retain(|layer| layer.surface != *surface);
    }
}
