//! Select the same displayed owner, transform and input mask for pointer
//! motion, constraint activation and confinement. Window grabs may retain a
//! surface when a new popup overlaps its bounds.

use smithay::input::pointer::ClickGrab;
use smithay::utils::{Logical, Rectangle};
use wayland_server::protocol::wl_surface::WlSurface;

use super::{Hit, Position, Regions, State};
use crate::session::layer::{Band, Surface};
use crate::session::scene::Layer;

#[derive(Clone, Copy)]
pub(super) enum Plane<'a> {
    Window(&'a Layer),
    Panel(&'a Surface),
}

impl<'a> Plane<'a> {
    pub(super) fn surface(self) -> &'a WlSurface {
        match self {
            Self::Window(w) => &w.surface,
            Self::Panel(p) => &p.surface,
        }
    }

    pub(super) fn regions(self) -> &'a Regions {
        match self {
            Self::Window(w) => &w.regions,
            Self::Panel(p) => &p.regions,
        }
    }

    pub(super) fn local(self, point: Position) -> Position {
        match self {
            Self::Window(w) => w.local(point),
            Self::Panel(p) => p.local(point),
        }
    }

    // Projection::hit admits half-open global edges before inverting the
    // fit. Use that same local cell for a real enter and for a clip start.
    // A captured button can still legitimately be outside the surface.
    pub(super) fn entered(self, point: Position) -> Position {
        match self {
            Self::Window(w) => w.body(point).unwrap_or_else(|| w.local(point)),
            Self::Panel(p) => p.local(point),
        }
    }

    pub(super) fn inside_contour(self, local: Position) -> bool {
        if let Self::Window(window) = self
            && let Some(view) = window.projection
            && !view.popup
            && view.fit.radius() > 0.
        {
            let global = window.global(local);
            return view.fit.contains(global.x, global.y);
        }
        true
    }

    pub(super) fn global(self, local: Position) -> Position {
        match self {
            Self::Window(w) => {
                let global = w.global(local);
                if w.projection.is_none() {
                    return global;
                }
                // A fractional fit can round the inverse of an exact edge
                // down into the neighboring cell. Bias only that component,
                // by less than half a wire unit, into the proven cell.
                let back = w.local(global);
                let adjust = |value: f64, decoded: f64| {
                    if decoded.floor() < value.floor() {
                        value.floor() + 1.0 / 1024.0
                    } else if decoded.floor() > value.floor() {
                        value.ceil() - 1.0 / 256.0
                    } else {
                        value
                    }
                };
                let safe = Position::from((adjust(local.x, back.x), adjust(local.y, back.y)));
                if safe == local {
                    global
                } else {
                    w.global(safe)
                }
            }
            Self::Panel(p) => p.bounds.loc.to_f64() + local,
        }
    }

    pub(super) fn bounds(
        self,
        mut visible: Rectangle<f64, Logical>,
    ) -> Option<Rectangle<f64, Logical>> {
        let bounds = match self {
            Self::Window(w) => {
                if let Some(view) = w.projection {
                    let (start, end) = view.visible_bounds(w.bounds);
                    if start.x >= end.x || start.y >= end.y {
                        return None;
                    }
                    visible = visible.intersection(Rectangle::from_extremities(start, end))?;
                }
                w.bounds
            }
            Self::Panel(p) => {
                visible = visible.intersection(p.clip.to_f64())?;
                p.bounds
            }
        };
        Rectangle::from_size(bounds.size.to_f64()).intersection(Rectangle::from_extremities(
            self.local(visible.loc),
            self.local(visible.loc + visible.size.to_point()),
        ))
    }
}

#[test]
fn confined_popup_motion_stops_at_its_presented_page_not_the_unclipped_menu() {
    use wayland_server::ListeningSocket;
    use yambaru_core::geometry::{Point, Rect, Scale, Size};
    use yambaru_core::presented::{Fit, Translation};

    use crate::session::projected::tests::pair;
    use crate::session::tests::attach;
    use crate::session::{Session, Target};

    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("popup")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(64 * 64 * 4).unwrap();
    let _client = attach(&mut session, &file);
    let layer = &mut session.state.layers[0];
    let (control, mut view, _) = pair();
    let area = Rect {
        origin: Point::default(),
        size: Size::new(640, 480).unwrap(),
    };
    let slot = Rect {
        origin: Point::default(),
        size: Size::new(64, 64).unwrap(),
    };
    view.fit = Fit::new(slot, slot, area).unwrap().translated(Translation {
        area,
        scale: Scale::new(204).unwrap(),
        size: Size::new(1088, 816).unwrap(),
        pixels: Point { x: 340, y: 0 },
    });
    view.page = Some(area);
    view.popup = true;
    layer.bounds.loc = (-16, 0).into();
    layer.projection = Some(view);
    let plane = Plane::Window(layer);
    let bounds = plane
        .bounds(Rectangle::from_size((640., 480.).into()))
        .unwrap();
    let start = (207., 12.).into();
    let outside = (193., 12.).into();
    assert_eq!(
        plane.local(outside).x,
        9.,
        "a grab keeps unbounded coordinates"
    );
    let stopped = super::confine::clip(
        plane.entered(start),
        plane.local(outside),
        bounds,
        None,
        None,
        |p| plane.inside_contour(p),
    )
    .unwrap();
    let global = plane.global(stopped);
    assert!((200. ..200.01).contains(&global.x));
    assert!(view.hit(layer.bounds, global, &control).is_some());
}

impl State {
    pub(super) fn pointer_plane(&self, location: Position) -> Option<Plane<'_>> {
        if self.drag_active() || self.picker_blocks() {
            return None;
        }
        self.layer_at_point(Band::Above, location)
            .map(|p| Plane::Panel(p))
            .or_else(|| self.pointer_layer(location).map(Plane::Window))
            .or_else(|| {
                self.layer_at_point(Band::Below, location)
                    .filter(|_| {
                        self.front(location).is_none() && !self.retired_tile_at(location, None)
                    })
                    .map(|p| Plane::Panel(p))
            })
            .filter(|plane| self.menu_target(plane.surface()))
    }

    // Smithay holds the original surface throughout a plain ClickGrab.
    // The new hit is only the focus to adopt after the button goes up.
    pub(super) fn constraint_plane(
        &self,
        owner: &WlSurface,
        location: Position,
    ) -> Option<Plane<'_>> {
        if self
            .pointer
            .with_grab(|_, grab| grab.is::<ClickGrab<Self>>())
            == Some(true)
        {
            if let Some(panel) = self.displayed_layer(owner) {
                return Some(Plane::Panel(panel));
            }
            return self
                .layers
                .iter()
                .find(|w| w.surface == *owner && w.current(self))
                .map(Plane::Window);
        }
        self.pointer_plane(location)
            .filter(|p| p.surface() == owner)
    }

    pub(super) fn pointer_hit(&self, location: Position) -> Option<Hit> {
        let plane = self.pointer_plane(location)?;
        let origin = match plane {
            Plane::Window(w) if w.projection.is_none() => w.bounds.loc.to_f64(),
            _ => location - plane.entered(location),
        };
        Some((plane.surface().clone(), origin))
    }
}
