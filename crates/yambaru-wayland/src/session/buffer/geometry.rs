use std::rc::Rc;

use smithay::backend::renderer::buffer_dimensions;
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, SurfaceView};
use smithay::desktop::Window;
use smithay::utils::{Buffer, Logical, Point, Rectangle, Size, Transform};
use smithay::wayland::compositor::{
    BufferAssignment, SubsurfaceCachedState, SurfaceAttributes, SurfaceData, TraversalAction,
    is_sync_subsurface, with_states, with_surface_tree_upward,
};
use smithay::wayland::shell::xdg::SurfaceCachedState;
use smithay::wayland::viewporter::{ViewportCachedState, ensure_viewport_valid};
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::{Error as SurfaceError, WlSurface};

use super::super::subsurface;
use super::{Local, Regions, Sample, Update};

pub(super) fn offset(data: &SurfaceData) -> Point<i32, Logical> {
    if data.role == Some("subsurface") {
        data.cached_state
            .get::<SubsurfaceCachedState>()
            .current()
            .location
    } else {
        Point::default()
    }
}

pub(super) fn build(data: &SurfaceData, update: Update) -> Option<Sample> {
    let content = update.content?;
    let (scale, transform, opaque) = {
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let attrs = attrs.current();
        (
            attrs.buffer_scale,
            Transform::from(attrs.buffer_transform),
            attrs.opaque_region.clone(),
        )
    };
    let [w, h] = content.layout.size;
    let physical: Size<i32, Buffer> = (w as i32, h as i32).into();
    let size = physical.to_logical(scale, transform);
    if !ensure_viewport_valid(data, size) {
        return None;
    }
    let mut viewport = data.cached_state.get::<ViewportCachedState>();
    let viewport = viewport.current();
    let view = SurfaceView {
        src: viewport
            .src
            .unwrap_or_else(|| Rectangle::from_size(size.to_f64())),
        dst: viewport.size().unwrap_or(size),
        offset: subsurface::position(data),
    };
    Some(Sample {
        commit: update.commit,
        damage_base: None,
        tearing: update.tearing,
        feedback: update.feedback,
        color: update.color,
        damage: Rc::new(update.damage),
        content,
        view,
        scale,
        transform,
        regions: Regions::current(data),
        opaque,
        geometry: data
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry,
    })
}

/// Smithay refreshes buffer scale and transform only when importing an
/// attachment. On a metadata-only commit, re-import the *same* retained
/// resource before Smithay validates the viewport against its logical size.
/// Identity is unchanged, so Smithay keeps the existing buffer release guard.
/// The strong SHM resource retains its data even after the client destroys
/// the protocol object. Never resolve this from a weak handle or object ID.
pub(in crate::session) fn prepare_projection(surface: &WlSurface) -> bool {
    if is_sync_subsurface(surface) {
        return true;
    }
    let mut valid = true;
    with_surface_tree_upward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, data, _| {
            let mut attrs = data.cached_state.get::<SurfaceAttributes>();
            let attrs = attrs.current();
            if attrs.buffer.is_none()
                && let Some(renderer) = data.data_map.get::<RendererSurfaceStateUserData>()
            {
                let renderer = renderer.lock().unwrap();
                if (renderer.buffer_scale() != attrs.buffer_scale
                    || renderer.buffer_transform() != Transform::from(attrs.buffer_transform))
                    && let Some(buffer) = renderer.buffer()
                {
                    attrs.buffer = Some(BufferAssignment::NewBuffer((**buffer).clone()));
                }
            }
            let scale = attrs.buffer_scale;
            if scale > 1
                && let Some(BufferAssignment::NewBuffer(buffer)) = &attrs.buffer
                && let Some(size) = buffer_dimensions(buffer)
                && (size.w % scale != 0 || size.h % scale != 0)
            {
                surface.post_error(
                    SurfaceError::InvalidSize,
                    "buffer size is not a multiple of its scale",
                );
                valid = false;
            }
        },
        |_, _, _| true,
    );
    valid
}

/// The applied Pixman view, including viewport source and destination,
/// subsurface offsets and the transformed logical size of the attachment.
pub(in crate::session) fn projected_view(data: &SurfaceData) -> Option<SurfaceView> {
    data.data_map
        .get::<RendererSurfaceStateUserData>()?
        .lock()
        .unwrap()
        .view()
}

pub(in crate::session) fn view(data: &SurfaceData) -> Option<SurfaceView> {
    if let Some(slot) = data.data_map.get::<Local>() {
        slot.borrow().current.as_ref().map(|sample| sample.view)
    } else {
        projected_view(data)
    }
}

pub(in crate::session) fn mapped(surface: &WlSurface) -> bool {
    with_states(surface, |data| view(data).is_some())
}

pub(in crate::session) fn bbox(window: &Window) -> Rectangle<i32, Logical> {
    let root = window.toplevel().unwrap().wl_surface();
    if !with_states(root, |data| data.data_map.get::<Local>().is_some()) {
        return window.bbox();
    }
    tree_bounds(root)
}

// Use the same applied sample that made the surface mapped. The GPU path
// owns Local samples and never populates Smithay's Pixman import cache.
fn tree_bounds(root: &WlSurface) -> Rectangle<i32, Logical> {
    let mut bounds = None;
    super::with_tree(
        root,
        Point::default(),
        |_, data, origin| {
            if let Some(view) = view(data)
                && subsurface::visible(data)
            {
                let rect = Rectangle::new(*origin + view.offset, view.dst);
                bounds = Some(bounds.map_or(rect, |old: Rectangle<i32, Logical>| old.merge(rect)));
                TraversalAction::DoChildren(rect.loc)
            } else {
                TraversalAction::SkipChildren
            }
        },
        |_, _, _| {},
        |_, _, _| true,
    );
    bounds.unwrap_or_default()
}

fn explicit_geometry(window: &Window) -> Option<Rectangle<i32, Logical>> {
    with_states(window.toplevel().unwrap().wl_surface(), |data| {
        if let Some(slot) = data.data_map.get::<Local>() {
            slot.borrow().current.as_ref()?.geometry
        } else {
            data.cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
        }
    })
}

pub(in crate::session) fn has_explicit_geometry(window: &Window) -> bool {
    explicit_geometry(window).is_some()
}

pub(in crate::session) fn geometry(window: &Window) -> Rectangle<i32, Logical> {
    effective_geometry(window, bbox(window))
}

pub(in crate::session) fn projected_geometry(window: &Window) -> Rectangle<i32, Logical> {
    let root = window.toplevel().unwrap().wl_surface();
    effective_geometry(window, tree_bounds(root))
}

fn effective_geometry(window: &Window, bounds: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    explicit_geometry(window)
        .and_then(|rect| rect.intersection(bounds))
        .unwrap_or(bounds)
}
