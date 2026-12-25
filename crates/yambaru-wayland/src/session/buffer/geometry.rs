use std::rc::Rc;

use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, SurfaceView};
use smithay::desktop::Window;
use smithay::utils::{Buffer, Logical, Point, Rectangle, Size, Transform};
use smithay::wayland::compositor::{
    SubsurfaceCachedState, SurfaceAttributes, SurfaceData, TraversalAction, with_states,
};
use smithay::wayland::shell::xdg::SurfaceCachedState;
use smithay::wayland::viewporter::{ViewportCachedState, ensure_viewport_valid};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_render::lease::Commit;

use super::super::subsurface;
use super::{Content, Feedback, Local, Sample};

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

pub(super) fn build(
    data: &SurfaceData,
    content: Rc<Content>,
    commit: Commit,
    feedback: Option<Feedback>,
) -> Option<Sample> {
    let (scale, transform, input, opaque) = {
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let attrs = attrs.current();
        attrs.damage.clear();
        (
            attrs.buffer_scale,
            Transform::from(attrs.buffer_transform),
            attrs.input_region.clone(),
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
        commit,
        feedback,
        content,
        view,
        scale,
        transform,
        input,
        opaque,
        geometry: data
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry,
    })
}

pub(in crate::session) fn view(data: &SurfaceData) -> Option<SurfaceView> {
    if let Some(slot) = data.data_map.get::<Local>() {
        slot.borrow().current.as_ref().map(|sample| sample.view)
    } else {
        data.data_map
            .get::<RendererSurfaceStateUserData>()?
            .lock()
            .unwrap()
            .view()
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
    let bounds = bbox(window);
    explicit_geometry(window)
        .and_then(|rect| rect.intersection(bounds))
        .unwrap_or(bounds)
}
