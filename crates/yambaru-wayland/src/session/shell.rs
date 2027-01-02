use std::cell::Cell;

use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
    find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::input::Seat;
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, get_role,
    is_sync_subsurface, send_surface_state, with_states,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::shell::wlr_layer::LAYER_SURFACE_ROLE;
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::{delegate_fractional_scale, delegate_shm, delegate_viewporter};
use yambaru_core::layout::Expansion;

pub(super) use super::buffer::mapped;
use super::keyboard::{Gate, Scope};
use super::{State, app, buffer, configure, server, subsurface};

struct Identity {
    id: u64,
    placed: Cell<bool>,
    listable: Cell<bool>,
}

fn identity(window: &Window) -> &Identity {
    window.user_data().get().expect("registered toplevel")
}

pub(super) fn key(window: &Window) -> u64 {
    identity(window).id
}

pub(super) fn listable(window: &Window) -> bool {
    identity(window).listable.get()
}

pub(super) fn top(window: &Window) -> &ToplevelSurface {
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

    // A toolkit can put a desktop window and a panel on the same socket.
    // Neither client identity nor a panel's keyboard grant makes a layer
    // (including its menus) an XDG toplevel.
    pub(super) fn desktop_surface(&self, surface: &WlSurface) -> bool {
        let Some(client) = surface.client() else {
            return false;
        };
        if !server::is_shell(&client) {
            return true;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some(popup) = self.popups.find_popup(&root) {
            let Ok(parent) = find_popup_root_surface(&popup) else {
                return false;
            };
            root = parent;
        }
        self.space
            .elements()
            .any(|window| top(window).wl_surface() == &root)
    }

    pub(super) fn focused(&self) -> Option<&Window> {
        let mut surface = self.keyboard.current_focus()?;
        if let Some(popup) = self.popups.find_popup(&surface) {
            surface = find_popup_root_surface(&popup).ok()?;
        }
        self.space
            .elements()
            .find(|window| top(window).wl_surface() == &surface)
    }

    pub(super) fn focus_id(&self) -> Option<u64> {
        self.focused().map(key)
    }

    fn expansion_request(&mut self, surface: ToplevelSurface, kind: Expansion, set: bool) {
        if let Some(lab) = &mut self.workspaces {
            lab.expand(&surface, kind, set);
            self.dirty = true;
        } else if set {
            // Preserve Smithay's ordinary response policy outside the lab.
            surface.send_configure();
        }
    }

    pub(super) fn resize(&self, w: i32, h: i32) {
        if self.workspaces.is_some() {
            return;
        }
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

    fn keyboard_disconnected(&mut self) {
        if let Some(lab) = &mut self.workspaces {
            lab.keyboard_disconnected();
        } else {
            self.disconnected_focus = self.keyboard.current_focus();
        }
    }

    pub(super) fn restore_disconnected_focus(&mut self) {
        let Some(prior) = self.disconnected_focus.take() else {
            return;
        };
        if self.keyboard.current_focus().as_ref() != Some(&prior) || prior.client().is_some() {
            return;
        }
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| grab.has_ended())
        {
            self.dismiss_popup();
        }
        if self.keyboard.is_grabbed() || self.focused().is_some() {
            return;
        }
        let next = self.space.elements().next_back().cloned();
        self.focus(next.as_ref());
        self.refocus();
    }

    fn unmap(&mut self, window: &Window) {
        // xdg_toplevel.set_parent promotes direct children on unmap and
        // role destruction. Remapping must not recreate the old hierarchy.
        let root = top(window).wl_surface();
        self.retire_assistance(root);
        self.retire_shortcut_owner(root);
        let parent = edit_parent(root, Option::take);
        for (child, _) in &self.windows {
            edit_parent(top(child).wl_surface(), |link| {
                if link.as_ref() == Some(root) {
                    link.clone_from(&parent);
                }
            });
        }
        let focused = self.focused() == Some(window);
        // A dialog can own the keyboard when its viewer unmaps first.
        // Queue the return now, before either role loses the family link.
        let closing_viewer = !focused
            && self.workspaces.as_ref().is_some_and(|lab| {
                self.focused()
                    .is_some_and(|owner| lab.closing_viewer(window, owner))
            });
        self.retire_press(top(window).wl_surface());
        self.clear_resize(window);
        self.space.unmap_elem(window);
        self.mirror_role_changed(root);
        self.recheck_captures();
        let replacement = self.workspaces.as_mut().and_then(|lab| lab.close(window));
        self.retire_window(window);
        buffer::discard_tree(top(window).wl_surface());
        // During wl_client_destroy individual seat resources can still be
        // alive but no longer have a client. A leave that references such
        // a surface is invalid. Reconcile against the surviving scene after
        // teardown, never an intermediate sibling of the departing client.
        let live = root.client().is_some();
        if live {
            // Send leave before a following destroy in this live client's
            // batch.
            self.refocus();
        }
        if focused || (closing_viewer && replacement.is_some()) {
            if self
                .workspaces
                .as_ref()
                .is_some_and(|lab| lab.switching_workspace())
            {
                // The outgoing client can unmap after the destination was
                // submitted. Send leave without cancelling its focus receipt.
                if live {
                    self.withdraw_window_focus();
                }
            } else if let Some(workspace) = replacement {
                self.focus_after_replacement(workspace, live);
            } else if !live {
                self.keyboard_disconnected();
            } else if self.workspaces.is_some() {
                self.focus_after_close(parent.as_ref());
            } else {
                let next = self.space.elements().next_back().cloned();
                self.focus(next.as_ref());
            }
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

    fn commit_window(&mut self, window: &Window, origin: Point<i32, Logical>, first: bool) -> bool {
        let top = top(window);
        let visible = self.space.element_location(window).is_some();
        if mapped(top.wl_surface()) {
            let app_changed = app::apply(window);
            if app_changed {
                self.mirror_role_changed(top.wl_surface());
                if self.focused() == Some(window) {
                    self.release_terminal_launches();
                }
            }
            identity(window).listable.set(true);
            let stable = self
                .workspaces
                .as_mut()
                .is_some_and(|lab| lab.commit(window, app_changed));
            if visible {
                return stable && !first;
            }
            if self.workspaces.is_none() {
                self.dismiss_popup();
            }
            self.space.map_element(window.clone(), origin, false);
            let mut focus = !self.locked()
                && !self.layer_focused()
                && (self.workspaces.is_none() || self.may_focus_map(window));
            if first && self.desktop() {
                focus = self.place_initial(window, focus);
            }
            if focus {
                if let Some(lab) = &mut self.workspaces {
                    lab.reveal_map(window);
                }
                self.focus(Some(window));
            }
        } else if visible {
            self.unmap(window);
            top.reset_initial_configure_sent();
            configure::set_acknowledged(top.wl_surface(), false);
        } else if let Some(lab) = &mut self.workspaces {
            // A configured but unmapped root can still commit size limits.
            lab.register(window);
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
        false
    }

    pub(super) fn dismiss_blocked_popup(&mut self, hit: Option<&WlSurface>) -> bool {
        let Some(grab) = &self.popup_grab else {
            return false;
        };
        // Keep Smithay's owner-events rule, including clicks in another menu
        // of this client. Only intercept when its normal outside dismissal
        // would give the blocked parent a keyboard enter.
        if self.locked()
            || grab.has_ended()
            || !self.pointer.has_grab(grab.serial())
            || hit.is_some_and(|surface| {
                grab.current_grab()
                    .is_some_and(|popup| surface.id().same_client_as(&popup.id()))
            })
            || !self.defer_modal_parent()
        {
            return false;
        }
        self.dismiss_popup();
        self.keyboard
            .clone()
            .set_focus(self, None, SERIAL_COUNTER.next_serial());
        self.sync_seat();
        self.refocus();
        true
    }

    pub(super) fn dismiss_popup(&mut self) {
        let Some(mut grab) = self.popup_grab.take() else {
            return;
        };
        if let Some(lab) = &mut self.workspaces {
            lab.popup_dismissed();
        }
        if !grab.has_ended() {
            grab.ungrab(PopupUngrabStrategy::All);
        }
        self.layer_tree_changed();
        if self.keyboard.has_grab(grab.serial()) {
            self.keyboard.clone().unset_grab(self);
        }
        if self.pointer.has_grab(grab.serial()) {
            self.pointer
                .clone()
                .unset_grab(self, SERIAL_COUNTER.next_serial(), self.time());
        }
        self.dirty = true;
        self.sync_grab();
        self.sync_seat();
    }

    fn popup_area(&self, root: &WlSurface) -> Option<Rectangle<i32, Logical>> {
        if let Some(bounds) = self.layer_popup_bounds(root) {
            return Some(bounds);
        }
        let (window, origin) = self
            .windows
            .iter()
            .find(|(window, _)| top(window).wl_surface() == root)?;
        if self.workspaces.is_some() {
            return self.popup_bounds(window);
        }
        let output = self.space.output_under(origin.to_f64()).next()?;
        let mut bounds = self.space.output_geometry(output)?;
        bounds.loc -= *origin;
        Some(bounds)
    }

    pub(super) fn place_popup(&self, popup: &PopupSurface, mut positioner: PositionerState) {
        if let Some(anchor) = self.objects.anchor {
            positioner.anchor_rect = anchor;
        }
        let kind = PopupKind::Xdg(popup.clone());
        let geometry = find_popup_root_surface(&kind)
            .ok()
            .and_then(|root| self.popup_area(&root))
            .map(|mut bounds| {
                bounds.loc -= get_popup_toplevel_coords(&kind);
                positioner.get_unconstrained_geometry(bounds)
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
        self.tablets.commit_cursor(surface);
        if self.workspaces.is_some() && !buffer::prepare_projection(surface) {
            return;
        }
        app::latch(surface);
        if let Some(change) = self.buffers.apply(surface) {
            self.published(surface, change);
        }
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.forget_constraint(surface);
        self.lock_destroyed(surface);
        self.layer_destroyed(surface);
        self.retire_tree(surface);
        self.tablets.drop_cursor(surface);
        if matches!(&self.cursor, CursorImageStatus::Surface(cursor) if surface == cursor) {
            self.cursor = CursorImageStatus::default_named();
        }
        self.dirty = true;
    }
}

impl State {
    fn repaint_projected(&mut self, surface: &WlSurface, previous: Option<u64>) -> bool {
        if !self.desktop() || self.locked() {
            return false;
        }
        // A passive preview or drag ghost can draw on a head without
        // entering its layers. Still allow an exact existing receipt to
        // pace a stationary client before falling back to a full solve.
        let indirect = self.navigation_blocked() || self.drag_active();
        if indirect && previous.is_none() {
            return false;
        }
        let mut found = false;
        for index in 0..self.heads.len() {
            let head = &self.heads[index];
            let shown = self
                .layers
                .iter()
                .filter(|layer| layer.output == Some(head.id));
            let pending = [&head.queued, &head.following]
                .into_iter()
                .filter(|receipt| !receipt.withdrawn)
                .flat_map(|receipt| &receipt.layers);
            if !shown.chain(pending).any(|layer| {
                layer.surface == *surface
                    && layer.projection.is_some()
                    && layer.current(self)
                    && super::scene::mapped_under(surface, top(&layer.window).wl_surface())
            }) {
                continue;
            }
            if !found && let Some(previous) = previous {
                let mut paced = false;
                for head in &mut self.heads {
                    paced |= head.queued.extend_frame(surface, previous);
                    paced |= head.following.extend_frame(surface, previous);
                }
                if paced {
                    return true;
                }
            }
            if indirect {
                return false;
            }
            self.heads[index].repaint = true;
            found = true;
        }
        found
    }

    // A commit waiting on an acquire fence must not change shell state.
    pub(super) fn published(&mut self, surface: &WlSurface, change: buffer::Publication) {
        use buffer::Publication;

        // Desynchronized children have no new root role to publish. A
        // toplevel must still latch its XDG ack, identity and size limits.
        if !matches!(change, Publication::Role(_)) && get_parent(surface).is_some() {
            let previous = match change {
                Publication::Frame(previous) => Some(previous),
                _ => None,
            };
            if self.repaint_projected(surface, previous) {
                return;
            }
        }
        self.check_press_mapping();
        let root = change.root();
        match root {
            buffer::Root::Applied => self.popups.commit(surface),
            buffer::Root::Retained => app::discard(surface),
        }
        self.layer_applied(surface, root);
        if root == buffer::Root::Applied
            && let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
        {
            if !mapped(surface) && !popup.is_initial_configure_sent() {
                let _ = popup.send_configure();
            }
            self.dirty = true;
            return;
        }
        self.surface_changed(surface, change);
    }

    pub(super) fn surface_changed(&mut self, surface: &WlSurface, change: buffer::Publication) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let Some(index) = self
            .windows
            .iter()
            .position(|(window, _)| top(window).wl_surface() == &root)
        else {
            if matches!(self.visible_cursor(), CursorImageStatus::Surface(cursor) if *cursor == root)
            {
                self.cursor_changed();
            } else {
                self.dirty = true;
            }
            return;
        };
        let (window, origin) = self.windows[index].clone();
        for head in &mut self.heads {
            head.queued.invalidate_placement(&window);
            head.following.invalidate_placement(&window);
        }
        window.on_commit();
        // With no explicit window geometry the bbox includes children. Keep
        // the parent surface fixed even when a child extends to the left.
        let mut location = if !buffer::has_explicit_geometry(&window) {
            origin + buffer::bbox(&window).loc
        } else {
            origin
        };
        // Destroying a direct subsurface also updates the root's bounding
        // box. It cannot apply root metadata still waiting on a fence.
        let root_commit = change.root() == buffer::Root::Applied && &root == surface;
        let mapping = root_commit && mapped(&root);
        let first = mapping && !identity(&window).placed.replace(true);
        if mapping {
            let old = location;
            if self.native && first {
                location = self.placement(&window, origin);
            } else {
                location = self.resized_location(&window, location);
            }
            self.windows[index].1 += location - old;
        }
        let moved = self
            .space
            .element_location(&window)
            .is_some_and(|old| old != location);
        if moved {
            self.space.map_element(window.clone(), location, false);
        }
        if root_commit {
            let stable = self.commit_window(&window, location, first);
            if stable
                && !moved
                && !matches!(change, buffer::Publication::Role(_))
                && self.repaint_projected(surface, None)
            {
                return;
            }
        } else if let Some(lab) = &mut self.workspaces {
            lab.subsurface_changed(&window);
        }
        self.dirty = true;
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.shell
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        if let Some(lab) = &mut self.workspaces
            && let Configure::Toplevel(configure) = configure
        {
            // Smithay can still report an outstanding serial of a role
            // unmapped since that configure. Never admit it as a new map.
            if !lab.ack(&surface, configure.serial.into()) {
                return;
            }
            self.dirty = true;
        }
        configure::set_acknowledged(&surface, true);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        // An application can dismiss its own focused root, not an attached
        // dialog's parent or a window underneath a shell grab.
        if surface.parent().is_none()
            && self.focused().is_some_and(|window| top(window) == &surface)
            && self.keyboard_gate(false) == Gate::Open(Scope::Desktop)
        {
            self.minimize_focused();
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.expansion_request(surface, Expansion::Maximized, true);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.expansion_request(surface, Expansion::Maximized, false);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        // An output preference cannot transfer control to a preview.
        self.expansion_request(surface, Expansion::Fullscreen, true);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.expansion_request(surface, Expansion::Fullscreen, false);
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
            listable: Cell::new(false),
        });
        self.windows.push((window, origin));
        // A reused xdg_surface may already own protected content. Even a
        // short-lived role can withdraw permission for this client's cursor.
        self.recheck_captures();
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.assist_identity_changed(surface.wl_surface());
        self.shortcut_identity_changed(surface.wl_surface());
        self.mirror_role_changed(surface.wl_surface());
        // A protected rename retires a listed window immediately. Returning
        // to a public name must not relist it before a fresh root commit.
        if !self.graphics.private_apps.is_empty()
            && let Some((window, _)) = self.windows.iter().find(|(w, _)| top(w) == &surface)
            && self.private_window(window)
        {
            identity(window).listable.set(false);
            // Live metadata alone can withdraw plane eligibility. A static
            // fullscreen client need not attach another buffer or ask for
            // capture before we retire its current or pending primary.
            self.dirty |= self.layers.iter().any(|layer| layer.window == *window);
        }
        self.recheck_captures();
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        self.mirror_role_changed(surface.wl_surface());
        // A clipped or off-output ancestor is still mapped. A role awaiting
        // its first buffer is not, so assigning it is equivalent to null.
        if let Some(parent) = surface.parent() {
            if mapped(&parent) {
                self.retire_assistance(surface.wl_surface());
                self.retire_shortcut_owner(surface.wl_surface());
            } else {
                edit_parent(surface.wl_surface(), |parent| *parent = None);
            }
        }
        self.recheck_captures();
        if self.workspaces.is_some() {
            self.dirty = true;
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
            self.forget_keyboard(key(&window));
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
        // A final wl_touch.release and xdg_popup.grab can share a dispatch.
        // Revoke orphaned serials before either kind of popup can use them.
        self.sync_absolute();
        let blocked = self.locked()
            || Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat)
            || self.transfer_active();
        if get_role(&root) == Some(LAYER_SURFACE_ROLE) {
            // A layer popup can have its first commit queued behind the grab.
            // Sending popup_done alone would still let that commit configure
            // it.
            if blocked || !self.grab_layer_popup(&root, &surface, serial) {
                self.deny_layer_popup(&surface);
            }
            return;
        }
        if blocked
            || self.layer_focused()
            || !self.desktop_surface(&root)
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
        self.revoke_assistance();
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        self.pointer
            .clone()
            .set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        self.popup_grab = Some(grab);
        self.sync_grab();
        self.sync_seat();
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
        self.layer_tree_changed();
        if self.locked() || self.layer_popup_destroyed(&popup) {
            self.dirty = true;
            return;
        }
        if popup.wl_surface().client().is_none() {
            if self.keyboard.current_focus().as_ref() == Some(popup.wl_surface()) {
                self.keyboard_disconnected();
            }
            self.dirty = true;
            return;
        }
        if self.workspaces.is_some() {
            if self.keyboard.current_focus().as_ref() == Some(popup.wl_surface())
                && self
                    .popup_grab
                    .as_ref()
                    .is_some_and(|grab| grab.has_ended())
                && self.defer_modal_parent()
            {
                // PopupPointerGrab::unset otherwise restores keyboard focus
                // to the blocked parent while we update pointer focus.
                self.keyboard
                    .clone()
                    .set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
            // Smithay restores pending pointer focus when a grab ends. Update
            // it from the surviving layers before unsetting the popup grab.
            self.refocus();
        }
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
        self.sync_seat();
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

impl OutputHandler for State {
    fn output_bound(&mut self, _: Output, output: WlOutput) {
        self.workspace_lists.bound(&output);
    }
}
impl FractionalScaleHandler for State {}

delegate_fractional_scale!(State);
delegate_viewporter!(State);
delegate_shm!(State);
