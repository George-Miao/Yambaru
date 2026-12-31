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
        let mut local = self.local(point);
        if let Self::Window(w) = self
            && w.projection.is_some()
        {
            let end = w.bounds.size.to_f64().to_point();
            if local.x < 0. || local.y < 0. {
                let first = w.global(Position::default());
                if point.x >= first.x {
                    local.x = local.x.max(0.);
                }
                if point.y >= first.y {
                    local.y = local.y.max(0.);
                }
            }
            if local.x >= end.x || local.y >= end.y {
                let limit = w.global(end);
                if point.x < limit.x {
                    local.x = local.x.min(end.x.next_down());
                }
                if point.y < limit.y {
                    local.y = local.y.min(end.y.next_down());
                }
            }
        }
        local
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
                if let Some(view) = w.projection
                    && !view.popup
                {
                    let [x, y, x2, y2] = view.fit.clip();
                    visible =
                        visible.intersection(Rectangle::from_extremities((x, y), (x2, y2)))?;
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
