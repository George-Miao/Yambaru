use std::cell::Cell;

use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{
    ResizeEdge, State as XdgState,
};
use smithay::utils::{Logical, Point, Rectangle, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{SurfaceCachedState, XdgToplevelSurfaceData};

use super::State;

type Location = Point<i32, Logical>;

pub(super) struct Operation {
    pub window: Window,
    pub bounds: Rectangle<i32, Logical>,
    pub edge: Option<ResizeEdge>,
}

#[derive(Clone, Copy)]
struct Anchor {
    edge: ResizeEdge,
    opposite: Location,
    final_serial: Option<Serial>,
}

fn has(edge: ResizeEdge, side: ResizeEdge) -> bool {
    edge as u32 & side as u32 != 0
}

fn extent(start: i32, delta: i32, min: i32, max: i32) -> i32 {
    let min = min.max(1);
    start
        .saturating_add(delta)
        .clamp(min, if max == 0 { i32::MAX } else { max.max(min) })
}

impl Operation {
    pub fn update(&self, state: &mut State, delta: Point<f64, Logical>) {
        let delta = delta.to_i32_round();
        let Some(edge) = self.edge else {
            if let Some(old) = state.space.element_location(&self.window) {
                let location = self.bounds.loc + delta;
                if location != old
                    && let Some((_, origin)) = state
                        .windows
                        .iter_mut()
                        .find(|(window, _)| window == &self.window)
                {
                    *origin += location - old;
                    state
                        .space
                        .map_element(self.window.clone(), location, false);
                    state.dirty = true;
                }
            }
            return;
        };
        let top = self.window.toplevel().expect("Wayland window");
        let (min, max) = with_states(top.wl_surface(), |data| {
            let mut cache = data.cached_state.get::<SurfaceCachedState>();
            let current = cache.current();
            (current.min_size, current.max_size)
        });
        let mut size = self.bounds.size;
        if has(edge, ResizeEdge::Left) || has(edge, ResizeEdge::Right) {
            size.w = extent(
                size.w,
                if has(edge, ResizeEdge::Left) {
                    -delta.x
                } else {
                    delta.x
                },
                min.w,
                max.w,
            );
        }
        if has(edge, ResizeEdge::Top) || has(edge, ResizeEdge::Bottom) {
            size.h = extent(
                size.h,
                if has(edge, ResizeEdge::Top) {
                    -delta.y
                } else {
                    delta.y
                },
                min.h,
                max.h,
            );
        }
        if has(edge, ResizeEdge::Left) || has(edge, ResizeEdge::Top) {
            self.window
                .user_data()
                .get_or_insert(Cell::<Option<Anchor>>::default)
                .set(Some(Anchor {
                    edge,
                    opposite: self.bounds.loc + self.bounds.size.to_point(),
                    final_serial: None,
                }));
        }
        top.with_pending_state(|pending| {
            pending.states.set(XdgState::Resizing);
            pending.size = Some(size);
        });
        top.send_pending_configure();
    }

    pub fn finish(&self, state: &mut State) {
        state.dirty = true;
        if self.edge.is_some()
            && let Some(top) = self.window.toplevel().filter(|top| top.alive())
        {
            top.with_pending_state(|pending| pending.states.unset(XdgState::Resizing));
            let serial = top.send_configure();
            if let Some(cell) = self.window.user_data().get::<Cell<Option<Anchor>>>()
                && let Some(mut anchor) = cell.get()
            {
                anchor.final_serial = Some(serial);
                cell.set(Some(anchor));
            }
        }
    }
}

impl State {
    pub(in super::super) fn clear_resize(&self, window: &Window) {
        if let Some(anchor) = window.user_data().get::<Cell<Option<Anchor>>>() {
            anchor.set(None);
        }
    }

    // A configure is a suggestion. Anchor the opposite edge using the actual
    // geometry latched by this commit, even after the button has been released.
    pub(in super::super) fn resized_location(
        &self,
        window: &Window,
        mut location: Location,
    ) -> Location {
        let Some(cell) = window.user_data().get::<Cell<Option<Anchor>>>() else {
            return location;
        };
        let Some(anchor) = cell.get() else {
            return location;
        };
        let top = window.toplevel().expect("Wayland window");
        let serial = with_states(top.wl_surface(), |data| {
            data.data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .current_serial
        });
        if let (Some(current), Some(last)) = (serial, anchor.final_serial)
            && current >= last
        {
            cell.set(None);
        }
        let size = super::super::buffer::geometry(window).size;
        if has(anchor.edge, ResizeEdge::Left) {
            location.x = anchor.opposite.x - size.w;
        }
        if has(anchor.edge, ResizeEdge::Top) {
            location.y = anchor.opposite.y - size.h;
        }
        location
    }
}
