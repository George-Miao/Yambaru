//! The wl_subsurface role has two independent clocks: a direct parent commit
//! latches placement; effective sync determines when child contents are
//! applied.

use std::cell::{Cell, RefCell};
use std::mem;

use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_subsurface::{self, WlSubsurface};
use smithay::reexports::wayland_server::protocol::wl_surface::{self, WlSurface};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, Weak,
};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{
    Cacheable, CompositorState, SubsurfaceCachedState, SubsurfaceUserData, SurfaceAttributes,
    SurfaceData, TraversalAction, get_children, get_parent, is_sync_subsurface, with_states,
    with_surface_tree_downward,
};
use smithay::wayland::presentation::PresentationFeedbackCachedState;
use smithay::wayland::viewporter::ViewportCachedState;

use super::State;
use super::buffer::{Publication, Root};

struct Restack {
    role: Weak<WlSubsurface>,
    sibling: Weak<WlSurface>,
    above: bool,
}

#[derive(Default)]
struct Restacks {
    pending: Vec<Restack>,
    latched: Vec<Restack>,
}

#[derive(Default)]
struct Child {
    role: Cell<u64>,
    presented: Cell<Point<i32, Logical>>,
    introduced: Cell<bool>,
    visible: Cell<bool>,
    location: Cell<Point<i32, Logical>>,
    queued: Cell<bool>,
    content: RefCell<SurfaceAttributes>,
    feedback: RefCell<PresentationFeedbackCachedState>,
    viewport: Cell<ViewportCachedState>,
}

pub(super) fn new_child(surface: &WlSurface) {
    with_states(surface, |data| {
        let child = data.data_map.get_or_insert(Child::default);
        child.role.set(child.role.get() + 1);
        child.presented.set(Point::default());
        child.introduced.set(false);
        child.visible.set(false);
        child.location.set(Point::default());
    });
}

pub(super) fn visible(data: &SurfaceData) -> bool {
    data.data_map
        .get::<Child>()
        .is_none_or(|child| child.visible.get())
}

pub(super) fn role(data: &SurfaceData) -> Option<u64> {
    let child = data.data_map.get::<Child>()?;
    child.visible.get().then(|| child.role.get())
}

pub(super) fn position(data: &SurfaceData) -> Point<i32, Logical> {
    data.data_map
        .get::<Child>()
        .map(|child| child.presented.get())
        .unwrap_or_default()
}

pub(super) fn set_position(data: &SurfaceData, position: Point<i32, Logical>) {
    data.data_map
        .get::<Child>()
        .unwrap()
        .presented
        .set(position);
}

fn latch(parent: &WlSurface) {
    for child in get_children(parent) {
        with_states(&child, |data| {
            if let Some(child) = data.data_map.get::<Child>() {
                child.introduced.set(true);
                child.location.set(
                    data.cached_state
                        .get::<SubsurfaceCachedState>()
                        .pending()
                        .location,
                );
            }
        });
    }
    with_states(parent, |data| {
        if let Some(requests) = data.data_map.get::<RefCell<Restacks>>() {
            let Restacks { pending, latched } = &mut *requests.borrow_mut();
            latched.append(pending);
        }
    });
}

fn apply_stack(
    state: &mut State,
    client: &Client,
    parent: &WlSurface,
    display: &DisplayHandle,
    init: &mut DataInit<'_, State>,
) {
    let requests = with_states(parent, |data| {
        data.data_map
            .get::<RefCell<Restacks>>()
            .map(|requests| mem::take(&mut requests.borrow_mut().latched))
    });
    let Some(requests) = requests else {
        return;
    };
    for request in requests {
        let (Ok(role), Ok(sibling)) = (request.role.upgrade(), request.sibling.upgrade()) else {
            continue;
        };
        if sibling != *parent && get_parent(&sibling).as_ref() != Some(parent) {
            continue;
        }
        let request = if request.above {
            wl_subsurface::Request::PlaceAbove { sibling }
        } else {
            wl_subsurface::Request::PlaceBelow { sibling }
        };
        CompositorState::request(
            state,
            client,
            &role,
            request,
            role.data().unwrap(),
            display,
            init,
        );
    }
}

pub(super) fn apply_offsets(surface: &WlSurface) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, data, _| {
            if let Some(child) = data.data_map.get::<Child>() {
                child.visible.set(child.introduced.get());
                data.cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location = child.location.get();
            }
        },
        |_, _, _| true,
    );
}

// Smithay commits pending state again when it flushes a synchronized subtree.
// Temporarily expose only the persistent part of the last explicit commit;
// requests made since then must remain pending, including attaches and damage.
fn exchange(data: &SurfaceData) {
    if let Some(child) = data.data_map.get::<Child>() {
        mem::swap(
            data.cached_state.get::<SurfaceAttributes>().pending(),
            &mut child.content.borrow_mut(),
        );
        if data.cached_state.has::<PresentationFeedbackCachedState>() {
            mem::swap(
                data.cached_state
                    .get::<PresentationFeedbackCachedState>()
                    .pending(),
                &mut child.feedback.borrow_mut(),
            );
        }
        if data.cached_state.has::<ViewportCachedState>() {
            let mut viewport = data.cached_state.get::<ViewportCachedState>();
            *viewport.pending() = child.viewport.replace(*viewport.pending());
        }
        child.queued.set(false);
    }
}

fn exchange_tree(surface: &WlSurface) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, data, _| exchange(data),
        |_, _, _| true,
    );
}

pub(super) fn commit(
    state: &mut State,
    client: &Client,
    surface: &WlSurface,
    display: &DisplayHandle,
    init: &mut DataInit<'_, State>,
    explicit: bool,
) {
    if explicit {
        if !state.buffers.stage(surface) {
            return;
        }
        latch(surface);
    }
    let sync = is_sync_subsurface(surface);
    let mut children = if sync {
        Vec::new()
    } else {
        apply_stack(state, client, surface, display, init);
        get_children(surface)
    };
    children.retain(is_sync_subsurface);
    for child in &children {
        apply_nested(state, client, child, display, init);
    }
    for child in &children {
        exchange_tree(child);
    }
    if !explicit {
        with_states(surface, exchange);
    }
    CompositorState::request(
        state,
        client,
        surface,
        wl_surface::Request::Commit,
        surface.data().unwrap(),
        display,
        init,
    );
    if !explicit {
        with_states(surface, exchange);
    }
    for child in &children {
        exchange_tree(child);
    }
    if explicit && get_parent(surface).is_some() {
        with_states(surface, |data| {
            let child = data.data_map.get::<Child>().unwrap();
            child.queued.set(sync);
            child.content.replace(
                data.cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .commit(display),
            );
            if data.cached_state.has::<ViewportCachedState>() {
                child
                    .viewport
                    .set(*data.cached_state.get::<ViewportCachedState>().pending());
            }
        });
    }
}

fn apply_nested(
    state: &mut State,
    client: &Client,
    surface: &WlSurface,
    display: &DisplayHandle,
    init: &mut DataInit<'_, State>,
) {
    apply_stack(state, client, surface, display, init);
    for child in get_children(surface) {
        apply_nested(state, client, &child, display, init);
    }
}

fn flush_desynchronized(
    state: &mut State,
    client: &Client,
    surface: &WlSurface,
    display: &DisplayHandle,
    init: &mut DataInit<'_, State>,
) {
    if is_sync_subsurface(surface) {
        return;
    }
    if with_states(surface, |data| {
        data.data_map
            .get::<Child>()
            .is_some_and(|child| child.queued.get())
    }) {
        commit(state, client, surface, display, init, false);
    }
    for child in get_children(surface) {
        flush_desynchronized(state, client, &child, display, init);
    }
}

impl Dispatch<WlSubsurface, SubsurfaceUserData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        role: &WlSubsurface,
        request: wl_subsurface::Request,
        data: &SubsurfaceUserData,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let surface = data.surface();
        match &request {
            wl_subsurface::Request::PlaceAbove { sibling }
            | wl_subsurface::Request::PlaceBelow { sibling } => {
                let Some(parent) = get_parent(surface) else {
                    return;
                };
                if sibling == surface
                    || (*sibling != parent && get_parent(sibling).as_ref() != Some(&parent))
                {
                    role.post_error(wl_subsurface::Error::BadSurface, "not a sibling or parent");
                    return;
                }
                with_states(&parent, |data| {
                    data.data_map
                        .get_or_insert(RefCell::<Restacks>::default)
                        .borrow_mut()
                        .pending
                        .push(Restack {
                            role: role.downgrade(),
                            sibling: sibling.downgrade(),
                            above: matches!(request, wl_subsurface::Request::PlaceAbove { .. }),
                        });
                });
            }
            _ => {
                let desync = matches!(request, wl_subsurface::Request::SetDesync)
                    && is_sync_subsurface(surface);
                CompositorState::request(state, client, role, request, data, display, init);
                if desync {
                    flush_desynchronized(state, client, surface, display, init);
                }
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        role: &WlSubsurface,
        data: &SubsurfaceUserData,
    ) {
        let parent = get_parent(data.surface());
        if parent.is_some() {
            with_states(data.surface(), |data| {
                let child = data.data_map.get::<Child>().unwrap();
                child.visible.set(false);
                child.introduced.set(false);
            });
            state.buffers.unparented(data.surface());
        }
        CompositorState::destroyed(state, client, role, data);
        if let Some(parent) = parent {
            state.retire_tree(data.surface());
            state.layer_tree_changed();
            state.refocus();
            state.surface_changed(&parent, Publication::Role(Root::Retained));
        }
    }
}
