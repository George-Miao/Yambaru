use std::cell::Cell;

use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
    find_popup_root_surface, get_popup_toplevel_coords,
};
use smithay::input::Seat;
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::reexports::wayland_server::protocol::{
    wl_buffer::WlBuffer, wl_seat::WlSeat, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, SubsurfaceCachedState,
    TraversalAction, add_pre_commit_hook, get_children, get_parent, is_sync_subsurface,
    send_surface_state, with_states, with_surface_tree_downward,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
    XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::{delegate_fractional_scale, delegate_output, delegate_shm, delegate_viewporter};

use super::{State, configure, server};

// Smithay stores wl_subsurface.set_position on the child's cached state,
// which can be committed independently or implicitly by a remote ancestor.
// Only a real commit of the direct parent latches the requested position.
#[derive(Default)]
struct ParentOffset(Cell<Point<i32, Logical>>);

struct HasChildren;

fn latch_offsets(
    _: &mut State,
    _: &smithay::reexports::wayland_server::DisplayHandle,
    parent: &WlSurface,
) {
    for child in get_children(parent) {
        with_states(&child, |data| {
            let offset = data.data_map.get_or_insert(ParentOffset::default);
            offset.0.set(
                data.cached_state
                    .get::<SubsurfaceCachedState>()
                    .pending()
                    .location,
            );
        });
    }
}

fn apply_offsets(surface: &WlSurface) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, data, _| {
            if let Some(offset) = data.data_map.get::<ParentOffset>() {
                data.cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location = offset.0.get();
            }
        },
        |_, _, _| true,
    );
}

fn top(window: &Window) -> &ToplevelSurface {
    window.toplevel().expect("only Wayland windows are mapped")
}

pub(super) fn mapped(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
}

impl State {
    fn focused(&self) -> Option<&ToplevelSurface> {
        let surface = self.keyboard.current_focus()?;
        self.space
            .elements()
            .map(top)
            .find(|top| top.wl_surface() == &surface)
    }

    pub(super) fn resize(&self, w: i32, h: i32) {
        if let Some(top) = self.focused() {
            top.with_pending_state(|state| state.size = Some((w, h).into()));
            top.send_pending_configure();
        }
    }

    pub(super) fn close(&self) {
        if let Some(top) = self.focused() {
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
        let focused = self.keyboard.current_focus().as_ref() == Some(top(window).wl_surface());
        self.space.unmap_elem(window);
        // Send leave while the wl_surface still exists, before a following
        // destroy in the same client batch makes its object ID unusable.
        self.refocus();
        if focused {
            let next = self.space.elements().next_back().cloned();
            self.focus(next.as_ref());
        }
        self.dirty = true;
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

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        with_states(surface, |data| {
            data.data_map
                .get_or_insert(ParentOffset::default)
                .0
                .set(Point::default())
        });
        if with_states(parent, |data| {
            data.data_map.insert_if_missing(|| HasChildren)
        }) {
            add_pre_commit_hook(parent, latch_offsets);
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        if is_sync_subsurface(surface) {
            return;
        }
        // This latches the entire synchronized subtree, replacing the previous
        // SHM leases only once the new state becomes current.
        apply_offsets(surface);
        on_commit_buffer_handler::<Self>(surface);
        self.dirty = true;
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface) {
            if !mapped(surface) && !popup.is_initial_configure_sent() {
                let _ = popup.send_configure();
            }
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let Some((window, origin)) = self
            .windows
            .iter()
            .find(|(window, _)| top(window).wl_surface() == &root)
            .cloned()
        else {
            return;
        };
        window.on_commit();
        // With no explicit window geometry the bbox includes children. Keep
        // the parent surface fixed even when a child extends to the left.
        let location = if with_states(&root, |data| {
            data.cached_state
                .get::<SurfaceCachedState>()
                .current()
                .geometry
                .is_none()
        }) {
            origin + window.bbox().loc
        } else {
            origin
        };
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

    fn destroyed(&mut self, surface: &WlSurface) {
        if matches!(&self.cursor, CursorImageStatus::Surface(cursor) if surface == cursor) {
            self.cursor = CursorImageStatus::default_named();
        }
        self.dirty = true;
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
        self.windows
            .push((Window::new_wayland_window(surface), origin));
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
    // No additional texture cache outside Smithay owns client buffers.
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
