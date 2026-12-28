//! Front to back, shared by pixel composition and cursor targeting. A commit
//! does not replace these bounds until its presentation is confirmed.

use smithay::desktop::{PopupManager, Space, Window};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{
    RegionAttributes, SurfaceAttributes, SurfaceData, TraversalAction, with_states,
    with_surface_tree_downward,
};

use super::{State, buffer};

type Location = Point<i32, Logical>;

pub(super) struct Layer {
    pub surface: WlSurface,
    pub bounds: Rectangle<i32, Logical>,
    pub(super) window: Window,
    input: Option<RegionAttributes>,
    pub output: Option<usize>,
}

// Pending layers participate in destruction, but never in hit testing. The
// callback prefixes remain in Smithay until a real flip: a discarded frame
// leaves them available to the replacement, including after a hotplug.
#[derive(Default)]
pub(super) struct Queued {
    pub layers: Vec<Layer>,
    pub key: Option<(u64, u64)>,
    pub rendering: Option<yambaru_render::Target>,
    withdrawn: bool,
    callbacks: Vec<(WlSurface, WlCallback)>,
}

impl Queued {
    pub fn discard(&mut self) {
        self.layers.clear();
        self.callbacks.clear();
        self.key = None;
        self.rendering = None;
        self.withdrawn = false;
    }

    // Once KMS accepts a buffer only a real flip or teardown can retire it.
    // Before that point, never submit pixels from a withdrawn role.
    pub fn revoked(&mut self) -> Option<yambaru_render::Target> {
        if !self.withdrawn {
            return None;
        }
        let target = self.rendering?;
        self.discard();
        Some(target)
    }

    pub fn pace(&mut self, surface: &WlSurface, data: &SurfaceData) {
        if let Some(last) = last_callback(data) {
            self.callbacks.push((surface.clone(), last));
        }
    }

    pub fn overlays(&mut self, state: &State, drawn: &super::render::DrawnOverlays) {
        let mut overlay = |root| {
            overlay_callbacks(root, |surface, last| {
                if drawn.contains(surface) {
                    self.callbacks.push((surface.clone(), last));
                }
            });
        };
        if let CursorImageStatus::Surface(cursor) = state.visible_cursor() {
            overlay(cursor);
        }
        if let Some(icon) = state.drag_icon() {
            overlay(icon);
        }
    }
}

fn last_callback(data: &SurfaceData) -> Option<WlCallback> {
    data.cached_state
        .get::<SurfaceAttributes>()
        .current()
        .frame_callbacks
        .last()
        .cloned()
}

fn overlay_callbacks(root: &WlSurface, mut pending: impl FnMut(&WlSurface, WlCallback)) {
    buffer::with_tree(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, data, _| {
            if let Some(last) = last_callback(data) {
                pending(surface, last);
            }
        },
        |_, _, _| true,
    );
}

fn complete(surface: &WlSurface, last: &WlCallback, time: u32) {
    if !surface.is_alive() || !last.is_alive() {
        return;
    }
    with_states(surface, |data| {
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let callbacks = &mut attrs.current().frame_callbacks;
        // Another head may already have drained any prefix, including all
        // of it. A count would then incorrectly grant a newer commit's frame.
        let Some(end) = callbacks.iter().position(|callback| callback == last) else {
            return;
        };
        for callback in callbacks.drain(..=end) {
            callback.done(time);
        }
    });
}

fn bounds(data: &SurfaceData, origin: &Location) -> Option<Rectangle<i32, Logical>> {
    if !super::subsurface::visible(data) {
        return None;
    }
    let view = buffer::view(data)?;
    Some(Rectangle::new(*origin + view.offset, view.dst))
}

fn tree(layers: &mut Vec<Layer>, window: &Window, root: &WlSurface, origin: Location) {
    buffer::with_tree(
        root,
        origin,
        |_, data, origin| match bounds(data, origin) {
            Some(rect) => TraversalAction::DoChildren(rect.loc),
            None => TraversalAction::SkipChildren,
        },
        |surface, data, origin| {
            if let Some(bounds) = bounds(data, origin) {
                let input = match buffer::sample(data) {
                    Some(sample) => sample.input,
                    None => data
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .input_region
                        .clone(),
                };
                layers.push(Layer {
                    surface: surface.clone(),
                    bounds,
                    window: window.clone(),
                    input,
                    output: None,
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
        buffer::with_tree(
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
                let offset = with_states(popup.wl_surface(), |data| {
                    buffer::sample(data).map(|sample| sample.geometry.unwrap_or_default().loc)
                })
                .unwrap_or_else(|| popup.geometry().loc);
                tree(
                    layers,
                    window,
                    popup.wl_surface(),
                    origin + location - offset,
                );
            }
            tree(layers, window, root, origin - buffer::geometry(window).loc);
        }
    }

    pub(super) fn publish(&mut self) {
        Self::collect_layers(&self.space, &mut self.layers);
        self.refocus();
    }

    pub(super) fn stage(&self, id: usize, bounds: Rectangle<i32, Logical>, queued: &mut Queued) {
        queued.discard();
        Self::collect_layers(&self.space, &mut queued.layers);
        queued.layers.retain_mut(|layer| {
            if !layer.bounds.overlaps(bounds) {
                return false;
            }
            layer.output = Some(id);
            if let Some(last) = with_states(&layer.surface, last_callback) {
                queued.callbacks.push((layer.surface.clone(), last));
            }
            true
        });
    }

    pub(super) fn flipped(&mut self, generation: u64, frame: u64, time: u32) -> bool {
        let Some(head) = self
            .heads
            .iter_mut()
            .find(|head| head.queued.key == Some((generation, frame)))
        else {
            return false;
        };
        self.layers.retain(|layer| {
            if layer.output.is_some_and(|id| id != head.id) {
                return true;
            }
            if !head
                .queued
                .layers
                .iter()
                .any(|next| next.surface == layer.surface)
            {
                head.output.leave(&layer.surface);
            }
            false
        });
        for layer in &head.queued.layers {
            head.output.enter(&layer.surface);
        }
        self.layers.append(&mut head.queued.layers);
        for (surface, last) in head.queued.callbacks.drain(..) {
            complete(&surface, &last, time);
        }
        head.queued.key = None;
        self.refocus();
        true
    }

    pub(super) fn layer_at(&self, location: Point<f64, Logical>) -> Option<&Layer> {
        let output = self.space.output_under(location).next()?;
        let head = self.heads.iter().find(|head| head.output == *output)?;
        self.layers.iter().find(|layer| {
            layer.output.is_none_or(|id| id == head.id)
                && layer.bounds.to_f64().contains(location)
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
        self.layers.retain(|layer| {
            if layer.window != *window {
                return true;
            }
            for head in &self.heads {
                head.output.leave(&layer.surface);
            }
            false
        });
        for head in &mut self.heads {
            let queued = &mut head.queued;
            queued.layers.retain(|layer| {
                if layer.window != *window {
                    return true;
                }
                queued.withdrawn = true;
                queued
                    .callbacks
                    .retain(|(surface, _)| surface != &layer.surface);
                false
            });
        }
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
                for head in &mut self.heads {
                    head.output.leave(surface);
                    let queued = &mut head.queued;
                    queued.layers.retain(|layer| {
                        queued.withdrawn |= layer.surface == *surface;
                        layer.surface != *surface
                    });
                    queued.callbacks.retain(|(root, _)| {
                        queued.withdrawn |= root == surface;
                        root != surface
                    });
                }
            },
            |_, _, _| true,
        );
    }
}
