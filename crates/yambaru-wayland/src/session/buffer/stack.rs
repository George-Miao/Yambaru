//! Smithay immediately reorders the protocol tree on a parent commit. The
//! drawable tree must keep the previous order, membership and positions until
//! that parent's transaction publishes, independently of desynchronized pixels.

use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{
    SurfaceData, TraversalAction, with_states, with_surface_tree_downward,
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Resource, Weak};

use super::super::subsurface;
use super::Local;

struct Member {
    surface: Weak<WlSurface>,
    role: u64,
    offset: Point<i32, Logical>,
}

impl Member {
    fn surface(&self) -> Option<WlSurface> {
        let surface = self.surface.upgrade().ok()?;
        with_states(&surface, |data| subsurface::role(data) == Some(self.role)).then_some(surface)
    }
}

#[derive(Default)]
pub(super) struct Stack {
    children: Vec<Member>,
    above: usize,
}

impl Stack {
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    pub fn capture(parent: &WlSurface) -> Self {
        let mut stack = Self::default();
        with_surface_tree_downward(
            parent,
            (),
            |surface, _, _| {
                if surface == parent {
                    TraversalAction::DoChildren(())
                } else {
                    TraversalAction::SkipChildren
                }
            },
            |surface, data, _| {
                if surface == parent {
                    stack.above = stack.children.len();
                } else if let Some(role) = subsurface::role(data) {
                    stack.children.push(Member {
                        surface: surface.downgrade(),
                        role,
                        offset: super::geometry::offset(data),
                    });
                }
            },
            |_, _, _| true,
        );
        stack
    }

    pub fn publish(&self) {
        for child in &self.children {
            if let Some(surface) = child.surface() {
                with_states(&surface, |data| {
                    subsurface::set_position(data, child.offset);
                    if let Some(slot) = data.data_map.get::<Local>() {
                        let mut slot = slot.borrow_mut();
                        if let Some(sample) = &mut slot.current {
                            sample.view.offset = child.offset;
                        }
                        if let Some(pending) = &mut slot.pending
                            && let Some(sample) = &mut pending.sample
                        {
                            sample.view.offset = child.offset;
                        }
                    }
                });
            }
        }
    }
}

/// Traverse front to back with Smithay's filter/processor/post-filter contract.
/// Use only for drawable state. Protocol commits and teardown need the live
/// tree.
pub(in crate::session) fn with_tree<T>(
    root: &WlSurface,
    initial: T,
    mut filter: impl FnMut(&WlSurface, &SurfaceData, &T) -> TraversalAction<T>,
    mut process: impl FnMut(&WlSurface, &SurfaceData, &T),
    mut post: impl FnMut(&WlSurface, &SurfaceData, &T) -> bool,
) {
    if !with_states(root, |data| data.data_map.get::<Local>().is_some()) {
        with_surface_tree_downward(root, initial, filter, process, post);
        return;
    }
    visit(root, &initial, &mut filter, &mut process, &mut post);
}

fn visit<T>(
    surface: &WlSurface,
    value: &T,
    filter: &mut impl FnMut(&WlSurface, &SurfaceData, &T) -> TraversalAction<T>,
    process: &mut impl FnMut(&WlSurface, &SurfaceData, &T),
    post: &mut impl FnMut(&WlSurface, &SurfaceData, &T) -> bool,
) -> bool {
    with_states(surface, |data| {
        let children = match filter(surface, data, value) {
            TraversalAction::Break => return false,
            TraversalAction::SkipChildren => {
                process(surface, data, value);
                return true;
            }
            TraversalAction::DoChildren(children) => children,
        };
        if let Some(slot) = data.data_map.get::<Local>() {
            let slot = slot.borrow();
            let (above, below) = slot.stack.children.split_at(slot.stack.above);
            for child in above.iter().filter_map(Member::surface) {
                if !visit(&child, &children, filter, process, post) {
                    return false;
                }
            }
            process(surface, data, value);
            for child in below.iter().filter_map(Member::surface) {
                if !visit(&child, &children, filter, process, post) {
                    return false;
                }
            }
        } else {
            process(surface, data, value);
        }
        post(surface, data, value)
    })
}
