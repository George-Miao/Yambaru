//! Presented surface geometry shared by touchscreen contacts and tablet tools.
//! Only a deliberate press may dismiss a grab or promote a preview.

use std::rc::Rc;

use smithay::output::Output;
use smithay::utils::Point;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::{Lifetime, Role, Transfer};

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

// Transform in panel pixels, before fractional scaling. The logical desktop
// rounds widths up to leave space for the last partial pixel. Multiplying by
// that rounded width would stretch every contact, not just the far edge.
pub(super) fn point(output: &Output, (x, y): (f64, f64)) -> Option<Position> {
    if !(0.0..=1.).contains(&x) || !(0.0..=1.).contains(&y) {
        return None;
    }
    let size = output.current_mode()?.size.to_f64();
    let transform = output.current_transform();
    let raw = Point::from((x * size.w, y * size.h));
    let scale = output.current_scale().fractional_scale();
    let extent = transform.transform_size(size).to_logical(scale);
    let local = transform.transform_point_in(raw, &size).to_logical(scale);
    let start = output.current_location().to_f64();
    let end = start + extent.to_point();
    Some(
        (
            (start.x + local.x).clamp(start.x, end.x.next_down()),
            (start.y + local.y).clamp(start.y, end.y.next_down()),
        )
            .into(),
    )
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

    pub(in crate::session) fn panel_point(
        &self,
        id: usize,
        position: (f64, f64),
    ) -> Option<Position> {
        let head = self.heads.iter().find(|head| head.id == id)?;
        point(&head.output, position)
    }

    pub(super) fn absolute_head(&self, connector: Option<&str>) -> Option<&Head> {
        let mut matches = self
            .heads
            .iter()
            .filter(|head| connector.is_none_or(|name| head.output.name() == name));
        let head = matches.next()?;
        // Filter only after resolving the physical device. A delayed head
        // does not make an otherwise ambiguous device single-output.
        (matches.next().is_none() && !self.awaiting_group_frame(head.id)).then_some(head)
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
