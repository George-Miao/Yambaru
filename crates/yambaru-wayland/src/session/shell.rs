use std::cell::Cell;

use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
    find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::input::Seat;
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface,
    send_surface_state, with_states,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::{delegate_fractional_scale, delegate_output, delegate_shm, delegate_viewporter};

pub(super) use super::buffer::mapped;
use super::{State, buffer, configure, server, subsurface};

struct Identity {
    id: u64,
    placed: Cell<bool>,
}

fn identity(window: &Window) -> &Identity {
    window.user_data().get().expect("registered toplevel")
}

fn top(window: &Window) -> &ToplevelSurface {
    window.toplevel().expect("only Wayland windows are mapped")
}

// Smithay records set_parent directly on the role. Keep that authoritative
// link up to date for both future protocol requests and capture ancestry.
fn edit_parent<T>(surface: &WlSurface, edit: impl FnOnce(&mut Option<WlSurface>) -> T) -> T {
    with_states(surface, |data| {
        let mut role = data
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .unwrap()
            .lock()
            .unwrap();
        edit(&mut role.parent)
    })
}

impl State {
    pub(super) fn window_bounds(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        let origin = self.space.element_location(window)?;
        Some(Rectangle::new(origin, buffer::geometry(window).size))
    }

    fn focused(&self) -> Option<&Window> {
        let mut surface = self.keyboard.current_focus()?;
        if let Some(popup) = self.popups.find_popup(&surface) {
            surface = find_popup_root_surface(&popup).ok()?;
        }
        self.space
            .elements()
            .find(|window| top(window).wl_surface() == &surface)
    }

    pub(super) fn focus_id(&self) -> Option<u64> {
        self.focused().map(|window| identity(window).id)
    }

    pub(super) fn resize(&self, w: i32, h: i32) {
        if let Some(top) = self.focused().map(top) {
            top.with_pending_state(|state| state.size = Some((w, h).into()));
            top.send_pending_configure();
        }
    }

    pub(super) fn close(&self) {
        if let Some(top) = self.focused().map(top) {
            top.send_close();
        }
    }

    pub(super) fn position(&mut self, client: u64, surface: u32, position: Point<i32, Logical>) {
        let Some((window, origin)) = self.windows.iter_mut().find(|(window, _)| {
            let root = top(window).wl_surface();
            root.id().protocol_id() == surface
                && root.client().is_some_and(|owner| {
                    owner
                        .get_data::<server::Client>()
                        .is_some_and(|data| data.key == Some(client))
                })
        }) else {
            return;
        };
        *origin = position;
        if self.space.element_location(window).is_some() {
            self.space.map_element(window.clone(), position, false);
            self.dirty = true;
            self.refresh();
        }
    }

    fn unmap(&mut self, window: &Window) {
        // xdg_toplevel.set_parent promotes direct children on unmap and
        // role destruction. Remapping must not recreate the old hierarchy.
        let root = top(window).wl_surface();
        let parent = edit_parent(root, Option::take);
        for (child, _) in &self.windows {
            edit_parent(top(child).wl_surface(), |link| {
                if link.as_ref() == Some(root) {
                    link.clone_from(&parent);
                }
            });
        }
        let focused = self.focused() == Some(window);
        self.retire_press(top(window).wl_surface());
        self.clear_resize(window);
        self.space.unmap_elem(window);
        self.retire_window(window);
        buffer::discard_tree(top(window).wl_surface());
        // Send leave while the wl_surface still exists, before a following
        // destroy in the same client batch makes its object ID unusable.
        self.refocus();
        if focused {
            let next = self.space.elements().next_back().cloned();
            self.focus(next.as_ref());
        }
        self.dirty = true;
    }

    // Advance over the blocking rectangles rather than stepping through pixels.
    fn placement(&self, window: &Window, origin: Point<i32, Logical>) -> Point<i32, Logical> {
        let Some(bounds) = self
            .space
            .output_under(origin.to_f64())
            .next()
            .and_then(|output| self.space.output_geometry(output))
        else {
            return origin;
        };
        let mut candidate = Rectangle::new(bounds.loc, buffer::geometry(window).size);
        if candidate.is_empty() {
            return origin;
        }
        let end = bounds.loc + bounds.size.to_point();
        while candidate.loc.y <= end.y - candidate.size.h {
            let mut next_row = end.y;
            while candidate.loc.x <= end.x - candidate.size.w {
                let Some(blocker) = self
                    .space
                    .elements()
                    .filter_map(|other| self.window_bounds(other))
                    .find(|rect| candidate.overlaps(*rect))
                else {
                    return candidate.loc;
                };
                candidate.loc.x = blocker.loc.x + blocker.size.w;
                next_row = next_row.min(blocker.loc.y + blocker.size.h);
            }
            candidate.loc = (bounds.loc.x, next_row).into();
        }
        origin
    }

    fn commit_window(&mut self, window: &Window, origin: Point<i32, Logical>) {
        let top = top(window);
        let visible = self.space.element_location(window).is_some();
        if mapped(top.wl_surface()) {
            if !visible {
                self.dismiss_popup();
                self.space.map_element(window.clone(), origin, false);
                self.focus(Some(window));
            }
        } else if visible {
            self.unmap(window);
            top.reset_initial_configure_sent();
            configure::set_acknowledged(top.wl_surface(), false);
        } else if !top.is_initial_configure_sent() {
            if let Some(output) = self.space.output_under(origin.to_f64()).next() {
                let scale = output.current_scale();
                with_states(top.wl_surface(), |data| {
                    send_surface_state(
                        top.wl_surface(),
                        data,
                        scale.integer_scale(),
                        Transform::Normal,
                    );
                    with_fractional_scale(data, |state| {
                        state.set_preferred_scale(scale.fractional_scale())
                    });
                });
                let size = self.space.output_geometry(output).map(|rect| rect.size);
                top.with_pending_state(|state| state.size = size);
            }
            top.send_configure();
        }
    }

    pub(super) fn dismiss_popup(&mut self) {
        let Some(mut grab) = self.popup_grab.take() else {
            return;
        };
        if !grab.has_ended() {
            grab.ungrab(PopupUngrabStrategy::All);
        }
        if self.keyboard.has_grab(grab.serial()) {
            self.keyboard.clone().unset_grab(self);
        }
        if self.pointer.has_grab(grab.serial()) {
            self.pointer
                .clone()
                .unset_grab(self, SERIAL_COUNTER.next_serial(), self.time());
        }
        self.dirty = true;
    }

    fn place_popup(&self, popup: &PopupSurface, mut positioner: PositionerState) {
        if let Some(anchor) = self.objects.anchor {
            positioner.anchor_rect = anchor;
        }
        let kind = PopupKind::Xdg(popup.clone());
        let geometry = find_popup_root_surface(&kind)
            .ok()
            .and_then(|root| {
                let (_, origin) = self
                    .windows
                    .iter()
                    .find(|(window, _)| top(window).wl_surface() == &root)?;
                let output = self.space.output_under(origin.to_f64()).next()?;
                let mut bounds = self.space.output_geometry(output)?;
                bounds.loc -= *origin + get_popup_toplevel_coords(&kind);
                Some(positioner.get_unconstrained_geometry(bounds))
            })
            .unwrap_or_else(|| positioner.get_geometry());
        popup.with_pending_state(|state| {
            state.positioner = positioner;
            state.geometry = geometry;
        });
    }
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<server::Client>()
            .expect("all clients use the same dispatcher")
            .compositor
    }

    fn new_subsurface(&mut self, surface: &WlSurface, _: &WlSurface) {
        subsurface::new_child(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        if is_sync_subsurface(surface) {
            return;
        }
        // This latches the entire synchronized subtree, replacing the previous
        // SHM leases only once the new state becomes current.
        subsurface::apply_offsets(surface);
        self.commit_icon(surface);
        self.committed = true;
        if self.buffers.apply(surface) {
            self.applied(surface);
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.retire_tree(surface);
        if matches!(&self.cursor, CursorImageStatus::Surface(cursor) if surface == cursor) {
            self.cursor = CursorImageStatus::default_named();
        }
        self.dirty = true;
    }
}

impl State {
    // A commit waiting on an acquire fence must not change shell state.
    pub(super) fn applied(&mut self, surface: &WlSurface) {
        self.check_press_mapping();
        self.dirty = true;
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface) {
            if !mapped(surface) && !popup.is_initial_configure_sent() {
                let _ = popup.send_configure();
            }
            return;
        }
        self.surface_changed(surface);
    }

    pub(super) fn surface_changed(&mut self, surface: &WlSurface) {
        self.dirty = true;
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let Some(index) = self
            .windows
            .iter()
            .position(|(window, _)| top(window).wl_surface() == &root)
        else {
            return;
        };
        let (window, origin) = self.windows[index].clone();
        window.on_commit();
        // With no explicit window geometry the bbox includes children. Keep
        // the parent surface fixed even when a child extends to the left.
        let mut location = if !buffer::has_explicit_geometry(&window) {
            origin + buffer::bbox(&window).loc
        } else {
            origin
        };
        if &root == surface && mapped(&root) {
            let old = location;
            if self.native && !identity(&window).placed.replace(true) {
                location = self.placement(&window, origin);
            } else {
                location = self.resized_location(&window, location);
            }
            self.windows[index].1 += location - old;
        }
        if self
            .space
            .element_location(&window)
            .is_some_and(|old| old != location)
        {
            self.space.map_element(window.clone(), location, false);
        }
        if &root == surface {
            self.commit_window(&window, location);
        }
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.shell
    }

    fn ack_configure(&mut self, surface: WlSurface, _: Configure) {
        configure::set_acknowledged(&surface, true);
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let index = self.windows.len() % self.heads.len().max(1);
        let origin = self
            .space
            .outputs()
            .nth(index)
            .map(|o| o.current_location())
            .unwrap_or_default();
        let window = Window::new_wayland_window(surface);
        self.transfer.next_id += 1;
        window.user_data().insert_if_missing(|| Identity {
            id: self.transfer.next_id,
            placed: Cell::new(false),
        });
        self.windows.push((window, origin));
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        // A clipped or off-output ancestor is still mapped. A role awaiting
        // its first buffer is not, so assigning it is equivalent to null.
        if surface.parent().is_some_and(|parent| !mapped(&parent)) {
            edit_parent(surface.wl_surface(), |parent| *parent = None);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
        self.interactive(surface, seat, serial, None);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edge: ResizeEdge,
    ) {
        if edge != ResizeEdge::None {
            self.interactive(surface, seat, serial, Some(edge));
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self
            .windows
            .iter()
            .position(|(window, _)| top(window) == &surface)
        {
            let (window, _) = self.windows.remove(index);
            self.unmap(&window);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.track_order(surface.wl_surface());
        self.place_popup(&surface, positioner);
        if self.popups.track_popup(surface.clone().into()).is_err() {
            surface.send_popup_done();
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let popup = PopupKind::Xdg(surface.clone());
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        if Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat)
            || self.transfer_active()
            || !self
                .trigger
                .as_ref()
                .is_some_and(|trigger| trigger.permits(&root, serial))
            || self
                .keyboard
                .current_focus()
                .is_none_or(|focus| !focus.id().same_client_as(&root.id()))
        {
            surface.send_popup_done();
            return;
        }
        let Ok(grab) = self.popups.grab_popup(root, popup, &self.seat, serial) else {
            return;
        };
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        self.pointer
            .clone()
            .set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        self.popup_grab = Some(grab);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(&surface, positioner);
        surface.send_repositioned(token);
    }

    fn popup_destroyed(&mut self, popup: PopupSurface) {
        self.retire_tree(popup.wl_surface());
        buffer::discard_tree(popup.wl_surface());
        self.popups.cleanup();
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| grab.has_ended())
        {
            self.dismiss_popup();
        }
        self.refocus();
        if self.keyboard.current_focus().as_ref() == Some(popup.wl_surface()) {
            self.keyboard.clone().set_focus(
                self,
                popup.get_parent_surface(),
                SERIAL_COUNTER.next_serial(),
            );
        }
        self.dirty = true;
    }
}

impl BufferHandler for State {
    // Both renderers retire uses independently of the wl_buffer resource.
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl OutputHandler for State {}
impl FractionalScaleHandler for State {}

delegate_output!(State);
delegate_fractional_scale!(State);
delegate_viewporter!(State);
delegate_shm!(State);
