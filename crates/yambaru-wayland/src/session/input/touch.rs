//! Touch points keep the surface and output from down, not the coordinates of
//! that frame. A new confirmed fit can move a child under an active finger.

use std::rc::Rc;

use smithay::output::Output;
use smithay::utils::Point;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::{Lifetime, Role, Transfer};

use super::{Band, Position, State, Surface, Trigger};
use crate::native::Touch;
use crate::session::Head;
use crate::session::scene::Layer;

mod delivery;

pub(in crate::session) use delivery::Contacts;

#[derive(Clone)]
enum Target {
    Window(WlSurface, Option<Lifetime>),
    Panel(Rc<Surface>),
}

enum View<'a> {
    Window(&'a Layer),
    Panel(&'a Surface),
}

impl View<'_> {
    fn local(&self, position: Position) -> Position {
        match self {
            Self::Window(layer) => layer.local(position),
            Self::Panel(item) => item.local(position),
        }
    }
}

impl Target {
    fn surface(&self) -> &WlSurface {
        match self {
            Self::Window(surface, _) => surface,
            Self::Panel(item) => &item.surface,
        }
    }

    fn view<'a>(&self, state: &'a State, head: &'a Head) -> Option<View<'a>> {
        if !self.surface().is_alive() || !state.touch_allowed(self.surface()) {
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
// that rounded width would stretch every touch, not just the far edge.
fn point(output: &Output, (x, y): (f64, f64)) -> Option<Position> {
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
    pub(in crate::session) fn touch_capability(&mut self, present: bool) {
        if present == self.touch.is_some() {
            return;
        }
        if present {
            self.touch = Some(Contacts::new(self.seat.add_touch()));
        } else {
            self.cancel_touches();
            self.touch = None;
            self.seat.remove_touch();
        }
    }

    pub(in crate::session) fn cancel_touches(&mut self) {
        self.cancel_overview_touch(None);
        if let Some(touch) = &mut self.touch {
            touch.clear(&mut self.trigger);
        }
    }

    pub(in crate::session) fn touch_lost(&mut self, device: u64) {
        self.cancel_overview_touch(Some(device));
        if let Some(touch) = &mut self.touch {
            touch.device_lost(&mut self.trigger, device);
        }
    }

    pub(in crate::session) fn touch_output_lost(&mut self, head: usize) {
        if let Some(touch) = &mut self.touch {
            touch.cancel(&mut self.trigger, |finger| finger.head == head);
        }
    }

    pub(in crate::session) fn revoke_touches(&mut self, revoked: impl Fn(&WlSurface) -> bool) {
        if let Some(touch) = &mut self.touch {
            touch.cancel(&mut self.trigger, |finger| revoked(finger.target.surface()));
        }
    }

    fn touch_allowed(&self, surface: &WlSurface) -> bool {
        self.menu_target(surface)
            && (!self.layer_exclusive() || self.layer_key(surface).is_some())
            && self.popup_grab.as_ref().is_none_or(|grab| {
                grab.current_grab()
                    .is_some_and(|popup| surface.id().same_client_as(&popup.id()))
            })
    }

    fn accepts_touch(&self) -> bool {
        self.keyboard_active
            && !self.locked()
            && !self.navigation_blocked()
            && !self.drag_active()
            && !self.transfer_active()
            && (self.popup_grab.is_some() || (!self.grabbed() && !self.keyboard.is_grabbed()))
    }

    pub(super) fn touch_active(&self) -> bool {
        self.touch.as_ref().is_some_and(|touch| !touch.idle())
    }

    pub(in crate::session) fn sync_touches(&mut self) {
        if !self.touch_active() {
            return;
        }
        let mut touch = self.touch.take().unwrap();
        if self.accepts_touch() {
            touch.reconcile(self);
        } else {
            touch.interrupt(&mut self.trigger);
        }
        self.touch = Some(touch);
    }

    pub(in crate::session) fn panel_point(
        &self,
        id: usize,
        position: (f64, f64),
    ) -> Option<Position> {
        let head = self.heads.iter().find(|head| head.id == id)?;
        point(&head.output, position)
    }

    fn touch_head(&self, connector: Option<&str>) -> Option<&Head> {
        let mut matches = self
            .heads
            .iter()
            .filter(|head| connector.is_none_or(|name| head.output.name() == name));
        let head = matches.next()?;
        // Filter only after resolving the physical device. A delayed head
        // does not make an otherwise ambiguous touchscreen single-output.
        (matches.next().is_none() && !self.awaiting_group_frame(head.id)).then_some(head)
    }

    fn touch_target(&mut self, location: Position, first: bool) -> Option<Target> {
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
            if !self.touch_allowed(&item.surface) {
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
                .filter(|layer| self.touch_allowed(&layer.surface));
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

    pub(in crate::session) fn touch_input(
        &mut self,
        device: u64,
        output: Option<&str>,
        phase: Touch,
    ) {
        let Some(mut touch) = self.touch.take() else {
            return;
        };
        touch.event(self, device, output, phase);
        self.touch = Some(touch);
    }
}
