//! Front to back, shared by pixel composition and cursor targeting. A commit
//! does not replace these bounds until its presentation is confirmed.

use std::mem;

use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::{PopupManager, Space, Window};
use smithay::input::pointer::CursorImageStatus;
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
    pub(super) window: Window,
    input: Option<RegionAttributes>,
    callbacks: usize,
}

// Pending layers participate in destruction, but never in hit testing. The
// callback prefixes remain in Smithay until a real flip: a discarded frame
// leaves them available to the replacement, including after a hotplug.
#[derive(Default)]
pub(super) struct Queued {
    pub layers: Vec<Layer>,
    pub key: Option<(u64, u64)>,
    overlays: Vec<(WlSurface, usize)>,
}

impl Queued {
    pub fn discard(&mut self) {
        self.layers.clear();
        self.overlays.clear();
        self.key = None;
    }

    fn overlay(&mut self, root: &WlSurface, drawn: &super::render::DrawnOverlays) {
        overlay_callbacks(root, |surface, count| {
            if drawn.contains(surface) {
                self.overlays.push((surface.clone(), count));
            }
        });
    }
}

fn overlay_callbacks(root: &WlSurface, mut pending: impl FnMut(&WlSurface, usize)) {
    with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, data, _| {
            let count = data
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .len();
            if count != 0 {
                pending(surface, count);
            }
        },
        |_, _, _| true,
    );
}

fn complete(surface: &WlSurface, count: usize, time: u32) {
    if count == 0 || !surface.is_alive() {
        return;
    }
    with_states(surface, |data| {
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let callbacks = &mut attrs.current().frame_callbacks;
        for callback in callbacks.drain(..count) {
            callback.done(time);
        }
    });
}

fn bounds(data: &SurfaceData, origin: &Location) -> Option<Rectangle<i32, Logical>> {
    if !super::subsurface::visible(data) {
        return None;
    }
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
                let mut attrs = data.cached_state.get::<SurfaceAttributes>();
                let current = attrs.current();
                layers.push(Layer {
                    surface: surface.clone(),
                    bounds,
                    window: window.clone(),
                    input: current.input_region.clone(),
                    callbacks: current.frame_callbacks.len(),
                });
            }
        },
        |_, _, _| true,
    );
}

struct PopupOrder(u64);

impl State {
    pub(super) fn has_callbacks(&self) -> bool {
        let pending = |data: &SurfaceData| {
            !data
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .is_empty()
        };
        if self
            .layers
            .iter()
            .any(|layer| with_states(&layer.surface, pending))
        {
            return true;
        }
        let CursorImageStatus::Surface(cursor) = self.visible_cursor() else {
            return false;
        };
        // Cursor surfaces are drawn separately from the window layers. The
        // frame grant covers their entire tree, not just the cursor root.
        let mut found = false;
        with_surface_tree_downward(
            cursor,
            (),
            |_, data, _| {
                if pending(data) {
                    found = true;
                    TraversalAction::Break
                } else {
                    TraversalAction::DoChildren(())
                }
            },
            |_, _, _| {},
            |_, _, _| true,
        );
        found
    }

    pub(super) fn track_order(&mut self, surface: &WlSurface) {
        self.popup_order += 1;
        with_states(surface, |data| {
            data.data_map
                .insert_if_missing(|| PopupOrder(self.popup_order))
        });
    }

    pub(super) fn icon_callbacks(&self) -> bool {
        let mut found = false;
        if let Some(icon) = self.drag_icon() {
            overlay_callbacks(icon, |_, _| found = true);
        }
        found
    }

    fn collect_layers(space: &Space<Window>, layers: &mut Vec<Layer>) {
        layers.clear();
        for window in space.elements().rev() {
            let root = window.toplevel().unwrap().wl_surface();
            let origin = space.element_location(window).unwrap();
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
                    layers,
                    window,
                    popup.wl_surface(),
                    origin + location - popup.geometry().loc,
                );
            }
            tree(layers, window, root, origin - window.geometry().loc);
        }
    }

    pub(super) fn publish(&mut self) {
        Self::collect_layers(&self.space, &mut self.layers);
        self.refocus();
    }

    pub(super) fn stage(&mut self, bounds: Rectangle<i32, Logical>) {
        Self::collect_layers(&self.space, &mut self.queued.layers);
        self.queued
            .layers
            .retain(|layer| layer.bounds.overlaps(bounds));
    }

    pub(super) fn stage_overlays(&mut self, drawn: &super::render::DrawnOverlays) {
        if let CursorImageStatus::Surface(cursor) = self.visible_cursor() {
            let cursor = cursor.clone();
            self.queued.overlay(&cursor, drawn);
        }
        if let Some(icon) = self.drag_icon().cloned() {
            self.queued.overlay(&icon, drawn);
        }
    }

    pub(super) fn flipped(&mut self, generation: u64, frame: u64) -> bool {
        if self.queued.key != Some((generation, frame)) {
            return false;
        }
        let time = self.time();
        mem::swap(&mut self.layers, &mut self.queued.layers);
        for layer in &self.layers {
            complete(&layer.surface, layer.callbacks, time);
        }
        for (surface, count) in &self.queued.overlays {
            complete(surface, *count, time);
        }
        self.queued.discard();
        self.refocus();
        true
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
        self.queued.layers.retain(|layer| layer.window != *window);
    }

    pub(super) fn retire_tree(&mut self, root: &WlSurface) {
        self.retire_press(root);
        // Protocol destruction unmaps the whole tree immediately, even while
        // the last image is still awaiting replacement on the next vblank.
        with_surface_tree_downward(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, _, _| {
                self.layers.retain(|layer| layer.surface != *surface);
                self.queued.layers.retain(|layer| layer.surface != *surface);
                self.queued.overlays.retain(|(root, _)| root != surface);
            },
            |_, _, _| true,
        );
    }
}
