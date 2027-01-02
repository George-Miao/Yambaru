//! Resolve the destination on proximity-in. Recompute only the geometry of
//! that same confirmed placement as its content moves or changes size.

use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::geometry::Magnification;

use super::super::absolute::{Panel, Target};
use super::super::plane::Plane;
use super::{Position, State};
use crate::native::TabletTarget;
use crate::session::Head;
use crate::session::scene::Layer;

pub(super) struct Mapping {
    pub head: usize,
    destination: Destination,
}

enum Destination {
    Display,
    Window(Target),
}

pub(super) struct Area<'a> {
    pub head: &'a Head,
    panel: Panel,
    window: Option<&'a Layer>,
}

impl Mapping {
    pub(super) fn new(state: &State, target: Option<&TabletTarget>) -> Option<Self> {
        let (head, destination) = match target {
            None => (state.absolute_head(None)?.id, Destination::Display),
            Some(TabletTarget::Output(name)) => {
                (state.absolute_head(Some(name))?.id, Destination::Display)
            }
            Some(TabletTarget::ActiveOutput) => (state.keyboard_display()?, Destination::Display),
            Some(TabletTarget::FocusedWindow) => {
                let head = state.keyboard_display()?;
                let window = state.focused()?;
                let surface = window.toplevel()?.wl_surface();
                let root = state.layers.iter().find(|layer| {
                    layer.surface == *surface
                        && layer.output.is_none_or(|id| id == head)
                        && layer.current(state)
                        && layer.permits_input(state)
                })?;
                (
                    head,
                    Destination::Window(Target::Window(surface.clone(), root.lifetime)),
                )
            }
        };
        Some(Self { head, destination })
    }

    pub(super) fn area<'a>(&self, state: &'a State) -> Option<Area<'a>> {
        if state.awaiting_group_frame(self.head)
            || (state.workspaces.is_some() && state.workspace_status(self.head).is_none())
        {
            return None;
        }
        let head = state.heads.iter().find(|h| h.id == self.head)?;
        let window = match &self.destination {
            Destination::Display => None,
            Destination::Window(root) => {
                let Plane::Window(layer) = root.view(state, head)? else {
                    return None;
                };
                if state.keyboard_display() != Some(self.head)
                    || state.focused() != Some(&layer.window)
                    || state.keyboard.current_focus().as_ref() != Some(root.surface())
                {
                    return None;
                }
                Some(layer)
            }
        };
        Some(Area {
            head,
            panel: state.mapped_panel(head)?,
            window,
        })
    }

    pub(super) fn permits(&self, state: &State, target: &Target) -> bool {
        let Destination::Window(root) = &self.destination else {
            return true;
        };
        // Do not focus an unrelated occluder, layer or popup on a window map.
        let Target::Window(surface, _) = target else {
            return false;
        };
        surface == root.surface()
            || state.layers.iter().any(|l| {
                l.surface == *surface
                    && l.output.is_none_or(|id| id == self.head)
                    && l.projection.is_none_or(|p| !p.popup)
                    && l.window
                        .toplevel()
                        .is_some_and(|top| top.wl_surface() == root.surface())
            })
    }

    pub(super) fn root(&self) -> Option<&WlSurface> {
        match &self.destination {
            Destination::Window(target) => Some(target.surface()),
            _ => None,
        }
    }
}

impl State {
    fn keyboard_display(&self) -> Option<usize> {
        if self.workspace_keyboard_blocked() {
            return None;
        }
        match &self.workspaces {
            Some(lab) => lab.keyboard_display(),
            None => Some(self.absolute_head(None)?.id),
        }
    }
}

impl Area<'_> {
    pub(super) fn project(
        mut self,
        view: Magnification,
        coordinates: (f64, f64),
    ) -> Option<Position> {
        self.panel.view = view;
        self.position(coordinates)
    }

    pub(super) fn position(&self, coordinates: (f64, f64)) -> Option<Position> {
        let Some(layer) = self.window else {
            return self.panel.point(coordinates);
        };
        let (x, y) = coordinates;
        let (a, b) = match layer.projection {
            Some(view) => view.visible_bounds(layer.bounds),
            None => (
                layer.bounds.loc.to_f64(),
                layer.bounds.to_f64().loc + layer.bounds.size.to_f64().to_point(),
            ),
        };
        // Fit the rotated unit coordinates to the visible part only,
        // not to window padding or pixels beyond the displayed crop.
        let rotated = self
            .panel
            .transform
            .transform_point_in(Position::from((x, y)), &(1., 1.).into());
        let (start, end) = self.panel.bounds();
        let axis = |t: f64, a: f64, b: f64| (a < b).then(|| (a + t * (b - a)).min(b.next_down()));
        Some(
            (
                axis(rotated.x, a.x.max(start.x), b.x.min(end.x))?,
                axis(rotated.y, a.y.max(start.y), b.y.min(end.y))?,
            )
                .into(),
        )
    }
}
