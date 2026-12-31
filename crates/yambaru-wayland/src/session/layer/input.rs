//! Shell input is a property of a displayed tree, not a client. In particular
//! a toolkit can own unrelated panels and ordinary windows on one connection.

use std::rc::Rc;

use smithay::desktop::Window;
use smithay::input::pointer::{ClickGrab, PointerHandle};
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};
use smithay::wayland::shell::xdg::PopupSurface;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::Lifetime;

use super::{Band, State, Surface};

type Position = Point<f64, Logical>;
type Saved = Option<(Window, Lifetime, u64)>;

#[derive(Default)]
pub(super) struct Input {
    retired: bool,
    press: Option<Press>,
    demand: Option<WlSurface>,
    focus: Option<WlSurface>,
    saved: Saved,
    menu: Option<Menu>,
}

// A ClickGrab keeps the opening serial until the last button goes up,
// even when the opening button is released first.
struct Press {
    target: Rc<Surface>,
    serial: Option<Serial>,
}

impl Press {
    fn matches(&self, pointer: &PointerHandle<State>, serial: Serial) -> bool {
        pointer.with_grab(|active, grab| {
            active == serial
                && grab.is::<ClickGrab<State>>()
                && grab
                    .start_data()
                    .focus
                    .as_ref()
                    .is_some_and(|(surface, _)| *surface == self.target.surface)
        }) == Some(true)
    }
}

// Smithay's default popup grabs admit an entire client and immediately focus
// the uncommitted child. Keep the explicit grab on this tree instead; pending
// children never receive keys or pointer events before their presentation.
struct Menu {
    root: WlSurface,
    stack: Vec<PopupSurface>,
    shown: usize,
}

impl State {
    pub(in crate::session) fn displayed_layer(&self, surface: &WlSurface) -> Option<&Rc<Surface>> {
        self.visible_layers(Band::Above)
            .chain(self.visible_layers(Band::Below))
            .find(|item| item.surface == *surface && item.current(self))
    }

    fn exclusive_layer(&self) -> Option<&WlSurface> {
        // Across heads an Overlay on a later output still beats a Top.
        for layer in [Layer::Overlay, Layer::Top] {
            if let Some(item) = self.visible_layers(Band::Above).find(|item| {
                item.layer == layer
                    && item.exclusive()
                    && item.surface == item.root
                    && item.current(self)
            }) {
                return Some(&item.root);
            }
        }
        None
    }

    pub(in crate::session) fn layer_focused(&self) -> bool {
        self.layer.input.focus.is_some()
    }

    pub(in crate::session) fn layer_exclusive(&self) -> bool {
        self.layer_focused() && self.layer.input.demand.is_none()
    }

    pub(in crate::session) fn layer_grabbed(&self) -> bool {
        self.layer.input.menu.is_some()
    }

    pub(in crate::session) fn layer_at_point(
        &self,
        band: Band,
        point: Position,
    ) -> Option<&Rc<Surface>> {
        if self.layer.roles.is_empty()
            || self.transfer.grab.is_some()
            || self.popup_grab.is_some()
            || self.transfer_active()
        {
            return None;
        }
        self.visible_layers(band).find(|item| item.contains(point))
    }

    pub(in crate::session) fn layer_hit(
        &self,
        band: Band,
        point: Position,
    ) -> Option<(WlSurface, Position)> {
        let item = self.layer_at_point(band, point)?;
        Some((item.surface.clone(), point - item.local(point)))
    }

    // Menus own outside clicks too. Otherwise only the presented surface
    // above the cards that actually received pointer focus can take a press.
    pub(in crate::session) fn layer_over_navigation(&self) -> bool {
        self.layer_grabbed()
            || (self.pointer_inside
                && self
                    .layer_at_point(Band::Above, self.pointer.current_location())
                    .is_some_and(|item| {
                        self.pointer.current_focus().as_ref() == Some(&item.surface)
                    }))
    }

    pub(in crate::session) fn menu_target(&self, surface: &WlSurface) -> bool {
        self.layer.input.menu.as_ref().is_none_or(|menu| {
            self.displayed_layer(surface)
                .is_some_and(|item| item.root == menu.root)
        })
    }

    pub(in crate::session) fn pressed_layer(&self) -> Option<&Rc<Surface>> {
        self.layer.input.press.as_ref().map(|press| &press.target)
    }

    pub(in crate::session) fn arm_layer_click(&mut self, serial: Serial) {
        if let Some(press) = &mut self.layer.input.press
            && press.matches(&self.pointer, serial)
        {
            press.serial = Some(serial);
        }
    }

    // The pointer may have moved since the down. Match the original grab
    // and its recipient, never a new hit under the cursor.
    pub(in crate::session) fn holding_above_layer(&self) -> bool {
        let Some(click) = &self.layer.input.press else {
            return false;
        };
        let press = &click.target;
        if self.transfer.grab.is_some()
            || self.dragging()
            || press.band() != Band::Above
            || !press.current(self)
            || press.surface.client().is_none()
            || self.pointer.current_focus().as_ref() != Some(&press.surface)
            || !self
                .visible_layers(Band::Above)
                .any(|item| item.surface == press.surface)
        {
            return false;
        }
        click
            .serial
            .is_some_and(|serial| click.matches(&self.pointer, serial))
            && self
                .transfer
                .presses
                .iter()
                .any(|(_, delivered)| delivered.is_some())
    }

    pub(in crate::session) fn release_layer(&mut self) {
        self.layer.input.press = None;
    }

    pub(in crate::session) fn layer_key(&self, surface: &WlSurface) -> Option<Rc<Surface>> {
        let root = self.layer.input.focus.as_ref()?;
        self.displayed_layer(surface)
            .filter(|item| item.root == *root)
            .cloned()
    }

    // Runs before workspace hit testing or granting a serial. Releasing a
    // consumed outside click must not act on whatever the popup hid.
    pub(in crate::session) fn layer_press(&mut self, code: u32) -> bool {
        if self.layer.roles.is_empty()
            || self.grabbed()
            || self.keyboard.is_grabbed()
            || self.drag_active()
        {
            return false;
        }
        if self.control().is_some_and(|control| control.consumed(code)) {
            return true;
        }
        let hit = self
            .pointer
            .current_focus()
            .and_then(|s| self.displayed_layer(&s))
            .cloned();
        if self.layer_grabbed() && hit.is_none() {
            self.control_mut().expect("workspace menu").consume(code);
            self.dismiss_menu();
            return true;
        }
        if hit.is_none()
            && self.layer.input.demand.is_some()
            && self.pointer_inside
            && self.front(self.pointer.current_location()).is_none()
            && self.withdrawn_tile_hit()
        {
            self.control_mut().expect("workspace tile").consume(code);
            self.trigger = None;
            return true;
        }
        self.focus_layer_hit(hit.as_deref());
        self.layer.input.press = hit.map(|target| Press {
            target,
            serial: None,
        });
        false
    }

    pub(in crate::session) fn focus_layer_hit(&mut self, hit: Option<&Surface>) {
        if let Some(item) = hit {
            if self.keyboard_active
                && item.keyboard == KeyboardInteractivity::OnDemand
                && self.exclusive_layer().is_none()
            {
                self.layer.input.demand = Some(item.root.clone());
                self.sync_layer_input();
            }
        } else if self.layer.input.demand.take().is_some() {
            // The real desktop click below chooses its own destination.
            self.layer.input.saved = None;
            self.sync_layer_input();
        }
    }

    pub(in crate::session) fn grab_layer_popup(
        &mut self,
        root: &WlSurface,
        popup: &PopupSurface,
        serial: Serial,
    ) -> bool {
        if !self.layer.roles.iter().any(|role| role.root == *root) {
            return false;
        }
        let parent = self
            .layer
            .input
            .menu
            .as_ref()
            .and_then(|menu| menu.stack.last())
            .map_or(root, PopupSurface::wl_surface);
        if self.locked()
            || !self.keyboard_active
            || self.popup_grab.is_some()
            || self
                .layer
                .input
                .menu
                .as_ref()
                .is_some_and(|menu| menu.root != *root)
            || popup.get_parent_surface().as_ref() != Some(parent)
            || self.displayed_layer(parent).is_none_or(|s| s.root != *root)
            || self
                .trigger
                .as_ref()
                .is_none_or(|t| !t.permits_layer(self, root, serial))
        {
            self.deny_layer_popup(popup);
            return true;
        }
        self.trigger = None;
        self.suppress_shortcuts();
        self.layer
            .input
            .menu
            .get_or_insert_with(|| Menu {
                root: root.clone(),
                stack: Vec::new(),
                shown: 0,
            })
            .stack
            .push(popup.clone());
        self.refocus();
        true
    }

    pub(in crate::session) fn dismiss_menu(&mut self) {
        if let Some(menu) = self.layer.input.menu.take() {
            self.trigger = None;
            self.dismiss_layer_popups(&menu.root);
            self.sync_layer_input();
        }
    }

    pub(in crate::session) fn layer_popup_destroyed(&mut self, popup: &PopupSurface) -> bool {
        if self.locked() {
            return true;
        }
        let Some(menu) = &mut self.layer.input.menu else {
            return self.layer_focused();
        };
        let Some(index) = menu
            .stack
            .iter()
            .position(|p| p.wl_surface() == popup.wl_surface())
        else {
            return self.layer_focused();
        };
        menu.stack.truncate(index);
        menu.shown = menu.shown.min(index);
        if menu.stack.is_empty() {
            self.layer.input.menu = None;
        }
        self.trigger = None;
        self.sync_layer_input();
        true
    }

    // Fullscreen removes the tree from the presentation, not the mapping.
    // A grab or a popup serial must not survive that gap, even if the same
    // panel buffer returns. Use the confirmed shell, not the next layout.
    pub(in crate::session) fn retire_hidden_panels(&mut self, id: usize) {
        let hidden = |state: &Self, root: &WlSurface| {
            state
                .layer
                .roles
                .iter()
                .any(|role| role.root == *root && role.target.head() == Some(id))
                && !state
                    .heads
                    .iter()
                    .any(|head| head.shell.iter().any(|item| item.root == *root))
        };
        if self
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.layer_root())
            .is_some_and(|root| hidden(self, root))
        {
            self.trigger = None;
        }
        if let Some(press) = self.pressed_layer()
            && hidden(self, &press.root)
        {
            let surface = press.surface.clone();
            self.release_layer();
            self.retire_press(&surface);
        }
        if self
            .layer
            .input
            .menu
            .as_ref()
            .is_some_and(|menu| hidden(self, &menu.root))
        {
            self.dismiss_menu();
        }
    }

    pub(in crate::session) fn retire_layers(&mut self) {
        self.prune_layers();
        self.layer.input.retired = true;
        self.sync_layer_input();
    }

    // Only lock recovery may follow a disconnected output. A panel can
    // return or pass on focus only for the exact owner it suspended.
    fn take_layer_focus(&mut self) -> Saved {
        let saved = self.layer.input.saved.take()?;
        let control = self.control()?;
        let owner = control.owner(saved.1.target().placement.window)?;
        (control.lifetime(owner) == Some(saved.1)).then_some(saved)
    }

    pub(in crate::session) fn clear_layer_input(&mut self) -> Saved {
        let saved = self.take_layer_focus();
        self.layer.input = Input::default();
        saved
    }

    fn reconcile_menu(&mut self) {
        let Some(mut menu) = self.layer.input.menu.take() else {
            return;
        };
        if self.displayed_layer(&menu.root).is_none() {
            self.trigger = None;
            return;
        }
        // A previously displayed child disappearing (including a null
        // buffer) ends that level of the grab. Never adopt its remap.
        let shown = menu
            .stack
            .iter()
            .take_while(|p| {
                p.alive()
                    && self
                        .displayed_layer(p.wl_surface())
                        .is_some_and(|s| s.root == menu.root)
            })
            .count();
        if shown < menu.shown {
            self.trigger = None;
            menu.stack.truncate(shown);
        }
        menu.shown = shown;
        if !menu.stack.is_empty() {
            self.layer.input.menu = Some(menu);
        }
    }

    pub(in crate::session) fn sync_layer_input(&mut self) {
        if self.locked() || (self.layer.roles.is_empty() && !self.layer.input.retired) {
            return;
        }
        // A live resource temporarily lacking a client is mid-disconnect.
        // Reconcile after teardown rather than referencing it in a leave.
        if [self.keyboard.current_focus(), self.pointer.current_focus()]
            .iter()
            .flatten()
            .any(|s| s.is_alive() && s.client().is_none())
        {
            return;
        }
        if let Some(press) = self.pressed_layer()
            && !press.current(self)
        {
            let surface = press.surface.clone();
            self.release_layer();
            self.retire_press(&surface);
        }
        self.layer.input.retired = false;
        self.reconcile_menu();
        self.refocus();
        if !self.keyboard_active {
            return;
        }
        let root = if let Some(root) = self.exclusive_layer() {
            let root = root.clone();
            self.layer.input.demand = None;
            Some(root)
        } else {
            self.layer
                .input
                .demand
                .as_ref()
                .filter(|root| {
                    self.displayed_layer(root)
                        .is_some_and(|s| s.keyboard == KeyboardInteractivity::OnDemand)
                })
                .cloned()
        };
        let Some(root) = root else {
            self.layer.input.demand = None;
            if self.layer.input.focus.take().is_some() {
                self.clear_keyboard();
                let saved = self.take_layer_focus();
                self.resume_workspace_focus(saved);
                self.sync_seat();
                // Losing layer demand need not deliver keyboard.enter to
                // another client or change the mapped panel's content.
                self.zoom_focus_changed();
            }
            return;
        };
        let target = self
            .layer
            .input
            .menu
            .as_ref()
            .filter(|menu| menu.root == root)
            .and_then(|menu| menu.stack[..menu.shown].last())
            .map_or(&root, PopupSurface::wl_surface);
        if self.keyboard.current_focus().as_ref() == Some(target) {
            return;
        }
        let target = target.clone();
        if !self.layer_focused() {
            if self.keyboard.is_grabbed() || self.transfer_active() || self.drag_active() {
                return;
            }
            self.layer.input.saved = self.suspend_workspace_focus();
            for window in self.space.elements() {
                window.set_activated(false);
            }
        }
        self.clear_keyboard();
        self.layer.input.focus = Some(root);
        self.keyboard
            .clone()
            .set_focus(self, Some(target), SERIAL_COUNTER.next_serial());
        self.sync_seat();
        self.dirty = true;
    }
}
