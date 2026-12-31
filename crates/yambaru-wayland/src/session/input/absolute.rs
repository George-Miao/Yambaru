//! Presented surface geometry shared by touchscreen contacts and tablet tools.
//! Only a deliberate press may dismiss a grab or promote a preview.

use std::rc::Rc;

use smithay::utils::{Physical, Point, Size, Transform};
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::{Lifetime, Role, Transfer};
use yambaru_core::geometry::Magnification;

use super::{Band, Position, State, Surface};
use crate::session::Head;
use crate::session::scene::Layer;

#[derive(Clone)]
pub(super) enum Target {
    Window(WlSurface, Option<Lifetime>),
    Panel(Rc<Surface>),
}

pub(super) enum View<'a> {
    Window(&'a Layer),
    Panel(&'a Surface),
}

impl View<'_> {
    pub(super) fn local(&self, position: Position) -> Position {
        match self {
            Self::Window(layer) => layer.local(position),
            Self::Panel(item) => item.local(position),
        }
    }
}

impl Target {
    pub(super) fn surface(&self) -> &WlSurface {
        match self {
            Self::Window(surface, _) => surface,
            Self::Panel(item) => &item.surface,
        }
    }

    pub(super) fn view<'a>(&self, state: &'a State, head: &'a Head) -> Option<View<'a>> {
        if !self.surface().is_alive() || !state.absolute_allowed(self.surface()) {
            return None;
        }
        match self {
            Self::Window(surface, lifetime) => {
                let layer = state.layers.iter().find(|layer| {
                    layer.surface == *surface
                        && layer.output.is_none_or(|id| id == head.id)
                        && layer.lifetime == *lifetime
                        && layer.permits_input(state)
                        && layer.current(state)
                        && state.modal_allows(&layer.window)
                })?;
                if let Some(view) = layer.projection
                    && state.control()?.role(view.target) != Some(Role::Owner)
                {
                    return None;
                }
                Some(View::Window(layer))
            }
            Self::Panel(original) => {
                if !original.current(state) {
                    return None;
                }
                let item = head
                    .shell
                    .iter()
                    .find(|item| item.surface == original.surface)?;
                Some(View::Panel(item))
            }
        }
    }
}

// Map from raw panel pixels to the upright display, then through the
// camera of the last flip. Do not stretch the input over the rounded-up
// logical size of a fractional-scale output.
pub(super) struct Panel {
    size: Size<f64, Physical>,
    pub transform: Transform,
    scale: f64,
    origin: Position,
    pub(super) view: Magnification,
}

impl Panel {
    fn logical(&self, pixel: [f64; 2]) -> Position {
        let [x, y] = self.view.unproject(pixel);
        self.origin + Position::from((x / self.scale, y / self.scale))
    }

    pub(super) fn bounds(&self) -> (Position, Position) {
        let size = self.transform.transform_size(self.size);
        (self.logical([0., 0.]), self.logical([size.w, size.h]))
    }

    pub(super) fn point(&self, (x, y): (f64, f64)) -> Option<Position> {
        if !(0.0..=1.).contains(&x) || !(0.0..=1.).contains(&y) {
            return None;
        }
        let raw = Point::from((x * self.size.w, y * self.size.h));
        let pixel = self.transform.transform_point_in(raw, &self.size);
        let point = self.logical([pixel.x, pixel.y]);
        let (start, end) = self.bounds();
        Some(
            (
                point.x.clamp(start.x, end.x.next_down()),
                point.y.clamp(start.y, end.y.next_down()),
            )
                .into(),
        )
    }
}

impl State {
    pub(in crate::session) fn sync_absolute(&mut self) {
        self.sync_touches();
        self.sync_tablets();
    }

    pub(in crate::session) fn absolute_output_lost(&mut self, head: usize) {
        self.touch_output_lost(head);
        self.dirty |= self
            .tablets
            .interrupt(&mut self.trigger, |tool| tool.head() == head);
    }

    pub(in crate::session) fn revoke_absolute(&mut self, revoked: impl Fn(&WlSurface) -> bool) {
        self.revoke_touches(&revoked);
        self.dirty |= self.tablets.revoke_surfaces(&mut self.trigger, revoked);
    }

    fn absolute_allowed(&self, surface: &WlSurface) -> bool {
        self.menu_target(surface)
            && (!self.layer_exclusive() || self.layer_key(surface).is_some())
            && self.popup_grab.as_ref().is_none_or(|grab| {
                grab.current_grab()
                    .is_some_and(|popup| surface.id().same_client_as(&popup.id()))
            })
    }

    pub(super) fn accepts_absolute(&self) -> bool {
        self.absolute_available() && (self.popup_grab.is_some() || !self.grabbed())
    }

    pub(super) fn absolute_available(&self) -> bool {
        self.keyboard_active
            && !self.locked()
            && !self.navigation_blocked()
            && !self.drag_active()
            && !self.transfer_active()
            && (self.popup_grab.is_some() || !self.keyboard.is_grabbed())
    }

    pub(super) fn mapped_panel(&self, head: &Head) -> Option<Panel> {
        let output = &head.output;
        Some(Panel {
            size: output.current_mode()?.size.to_f64(),
            transform: output.current_transform(),
            scale: output.current_scale().fractional_scale(),
            origin: output.current_location().to_f64(),
            view: self.presented_magnification(head.id)?,
        })
    }

    pub(in crate::session) fn panel_point(
        &self,
        id: usize,
        position: (f64, f64),
    ) -> Option<Position> {
        let head = self.heads.iter().find(|head| head.id == id)?;
        self.mapped_panel(head)?.point(position)
    }

    pub(super) fn absolute_head(&self, connector: Option<&str>) -> Option<&Head> {
        let mut matches = self
            .heads
            .iter()
            .filter(|head| connector.is_none_or(|name| head.output.name() == name));
        let head = matches.next()?;
        // Resolve the physical device independently of presentation.
        // A delayed head still counts for ambiguity and held contacts.
        matches.next().is_none().then_some(head)
    }

    pub(super) fn absolute_target(&mut self, location: Position, first: bool) -> Option<Target> {
        // A withdrawn tile can still cover the background. It has no
        // target, but it is still outside a grabbed menu or popup.
        let mut retired = false;
        let panel = self.layer_at_point(Band::Above, location).or_else(|| {
            if self.front(location).is_some() {
                return None;
            }
            retired = self.retired_tile_at(location, None);
            if retired {
                None
            } else {
                self.layer_at_point(Band::Below, location)
            }
        });
        if self.layer_grabbed() && !panel.is_some_and(|item| self.menu_target(&item.surface)) {
            if first {
                self.dismiss_menu();
            }
            return None;
        }
        if let Some(item) = panel.cloned() {
            if !self.absolute_allowed(&item.surface) {
                return None;
            }
            if first {
                self.focus_layer_hit(Some(&item));
            }
            return Some(Target::Panel(item));
        }
        if self.layer_exclusive() {
            return None;
        }
        if self.popup_grab.is_some() {
            let hit = self
                .layer_at(location)
                .filter(|layer| self.absolute_allowed(&layer.surface));
            if let Some(layer) = hit {
                return Some(Target::Window(layer.surface.clone(), layer.lifetime));
            }
            if first && !self.dismiss_blocked_popup(None) {
                self.dismiss_popup();
            }
            return None;
        }
        if retired || self.blocked_hit(location) {
            return None;
        }
        if first {
            self.focus_layer_hit(None);
        }
        if let Some(target) = self.workspace_target_at(location) {
            let control = self.control_mut()?;
            if control.grab().is_some() || control.has_consumed() {
                return None;
            }
            if control.role(target) == Some(Role::Preview) {
                // Like a pointer click, promotion consumes the entire contact.
                if first {
                    self.take_control(target);
                }
                return None;
            }
            if first && control.keyboard(target) == Transfer::Applied {
                self.press_workspace(target, location);
            }
        } else if first && self.workspaces.is_none() {
            let window = self.window_at(location);
            self.focus(window.as_ref());
        }
        let layer = self.layer_at(location)?;
        Some(Target::Window(layer.surface.clone(), layer.lifetime))
    }
}
