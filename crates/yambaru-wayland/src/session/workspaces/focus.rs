//! The desk chooses an interaction target. Only a live presentation of
//! that target can authorize a particular keyboard resource or modal child.

use smithay::delegate_xdg_dialog;
use smithay::desktop::{Space, Window};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::dialog::XdgDialogHandler;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};
use yambaru_core::control::{Lifetime, Target, Transfer};
use yambaru_core::layout::{Direction, Mode};
use yambaru_core::scene::Neighbor;
use yambaru_core::{OutputId, Placement, WindowId};

use super::super::shell::{key, top};
use super::{Focus, State, Workspaces};

impl XdgDialogHandler for State {
    fn modal_changed(&mut self, surface: ToplevelSurface, _: bool) {
        // A queued frame may already contain this layer, but under the
        // previous stacking order. Only a new presentation can grant focus.
        if surface.parent().is_some() && self.space.elements().any(|w| top(w) == &surface) {
            self.workspaces.as_mut().unwrap().focus_revision += 1;
            self.dirty = true;
        }
    }
}

delegate_xdg_dialog!(State);

fn dialog_parent(surface: &WlSurface, modal_only: bool) -> Option<WlSurface> {
    with_states(surface, |data| {
        let role = data
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .unwrap()
            .lock()
            .unwrap();
        if modal_only && !role.modal {
            return None;
        }
        role.parent.clone()
    })
}

impl Workspaces {
    pub(in crate::session) fn popup_dismissed(&mut self) {
        // A frame queued with the hard popup above a late modal is not
        // evidence that the modal has been presented after the grab.
        self.focus_revision += 1;
    }

    pub(super) fn modal_leaf<'a>(
        &self,
        space: &'a Space<Window>,
        family: WindowId,
    ) -> Option<&'a Window> {
        // Walk the stack once. A raised modal selects its branch, but a
        // deeper modal on that branch wins even through nonmodal parents.
        let mut selected = None;
        for candidate in space.elements().rev() {
            if self.family(candidate) != Some(family) {
                continue;
            }
            let Some(parent) = dialog_parent(top(candidate).wl_surface(), true) else {
                continue;
            };
            if let Some(leaf) = selected {
                let ancestors =
                    std::iter::successors(Some(parent), |surface| dialog_parent(surface, false));
                if !ancestors
                    .take(self.clients.len())
                    .any(|surface| &surface == top(leaf).wl_surface())
                {
                    continue;
                }
            }
            selected = Some(candidate);
        }
        selected
    }
}

impl State {
    pub(super) fn modal_for(&self, window: &Window) -> Option<&Window> {
        let lab = self.workspaces.as_ref()?;
        lab.modal_leaf(&self.space, lab.family(window)?)
    }

    pub(super) fn popup_owner(&self) -> Option<&Window> {
        self.popup_grab.as_ref().filter(|grab| !grab.has_ended())?;
        self.focused()
    }

    pub(in crate::session) fn defer_modal_parent(&mut self) -> bool {
        let Some(root) = self
            .popup_grab
            .as_ref()
            .and_then(|grab| grab.keyboard_grab_start_data().focus.as_ref())
        else {
            return false;
        };
        let Some(parent) = self.space.elements().find(|w| top(w).wl_surface() == root) else {
            return false;
        };
        if self.modal_for(parent).is_none_or(|modal| modal == parent) {
            return false;
        }
        // Resolve the current modal leaf again on the first fresh receipt.
        self.workspaces
            .as_mut()
            .unwrap()
            .pending_focus
            .get_or_insert_with(|| Focus::Window(parent.clone()));
        true
    }

    pub(in crate::session) fn modal_allows(&self, window: &Window) -> bool {
        self.popup_owner() == Some(window)
            || self.modal_for(window).is_none_or(|modal| modal == window)
    }

    pub(in crate::session) fn workspace_modal(&self) -> bool {
        self.focused()
            .is_some_and(|window| self.modal_for(window).is_some())
    }

    fn focus_captured(&self) -> bool {
        self.locked()
            || self.captured()
            || self
                .control()
                .is_some_and(|control| control.grab().is_some())
            || self.navigation_blocked()
    }

    pub(in crate::session) fn may_focus_map(&self, window: &Window) -> bool {
        let lab = self.workspaces.as_ref().unwrap();
        if self.focus_captured()
            || lab.reveal.is_some()
            || lab.follow.is_some()
            || !matches!(lab.pending_focus, None | Some(Focus::Window(_)))
            || lab.clients[&key(window)].registered != lab.focus_revision
            || !self.modal_allows(window)
        {
            return false;
        }
        if let Some(focused) = self.focused()
            && (self.workspace_modal() || top(window).parent().is_some())
        {
            return lab.family(focused) == lab.family(window);
        }
        true
    }

    pub(in crate::session) fn focus_after_close(&mut self, parent: Option<&WlSurface>) {
        if self.locked() {
            return;
        }
        let window = parent
            .and_then(|parent| {
                self.space
                    .elements()
                    .find(|w| top(w).wl_surface() == parent)
            })
            .map(|window| self.modal_for(window).unwrap_or(window).clone());
        let window = window.or_else(|| {
            self.space
                .elements()
                .rev()
                .find(|window| self.modal_allows(window) && self.visible_owner(window).is_some())
                .cloned()
        });
        self.focus(window.as_ref());
    }

    pub(in crate::session) fn workspace_focused(&mut self) {
        let Some(window) = self.focused() else { return };
        if self.visible_owner(window).is_none() || !self.modal_allows(window) {
            return;
        }
        let id = self.workspaces.as_ref().unwrap().family(window).unwrap();
        let lab = self.workspaces.as_mut().unwrap();
        let client = lab.clients.get_mut(&lab.members[&id]).unwrap();
        client.last_focus = lab.focus_revision;
        self.dirty |= std::mem::take(&mut client.urgent);
        // A close can give the keyboard to a still-visible survivor before
        // the next flip. A minimize can do so on that flip. Both take
        // precedence over a structural successor when remembering the
        // keyboard owner. In a deck this leaves the displayed tab alone.
        let owner = lab.scene.control().owner(id).unwrap();
        let workspace = owner.placement.workspace;
        lab.scene
            .desktop_mut()
            .focus(owner.placement)
            .expect("visible keyboard owner");
        if lab
            .scene
            .layout(workspace)
            .is_some_and(|l| matches!(l.mode(), Mode::Deck | Mode::Split))
        {
            lab.scene.layout_mut(workspace).unwrap().resume(id);
        }
    }

    pub(in crate::session) fn activation_source(&self, source: &WlSurface) -> Option<Lifetime> {
        if self.locked() {
            return None;
        }
        let window = self.focused()?;
        let output = self.visible_owner(window)?;
        if !self.modal_allows(window) || self.navigation_blocked() || !self.keyboard_active {
            return None;
        }
        self.layers
            .iter()
            .find(|layer| {
                layer.surface == *source
                    && layer.window == *window
                    && layer.current(self)
                    && layer.projection.is_some_and(|p| p.target.output == output)
            })?
            .lifetime
    }

    pub(super) fn activation_request(&mut self, surface: &WlSurface, authorized: bool) {
        if self.locked() {
            return;
        }
        let Some(window) = self
            .space
            .elements()
            .find(|w| top(w).wl_surface() == surface)
        else {
            return;
        };
        let lab = self.workspaces.as_ref().unwrap();
        let Some(id) = lab.family(window) else { return };
        let focused = self.focused().and_then(|w| lab.family(w)) == Some(id);
        if authorized
            && self.keyboard_active
            && !self.focus_captured()
            && lab.pending_focus.is_none()
            && lab.reveal.is_none()
            && lab.follow.is_none()
            && (!self.workspace_modal() || focused)
            && self
                .visible_owner(self.modal_for(window).unwrap_or(window))
                .is_some()
            && let Some(target) = lab.scene.control().owner(id)
        {
            let requested = window.clone();
            if self.control_mut().unwrap().keyboard(target) == Transfer::Applied {
                self.trigger = None;
                self.focus_target(target, Some(requested));
                self.refocus();
                return;
            }
        }
        if !focused {
            let lab = self.workspaces.as_mut().unwrap();
            lab.clients.get_mut(&lab.members[&id]).unwrap().urgent = true;
            self.dirty = true;
        }
    }

    pub(in crate::session) fn press_workspace(
        &mut self,
        target: Target,
        location: Point<f64, Logical>,
    ) {
        let clicked = self.window_at(location);
        self.focus_target(target, clicked);
    }

    pub(in crate::session) fn control_changed(&mut self, target: Target) {
        self.focus_target(target, None);
    }

    pub(super) fn focus_target(&mut self, target: Target, requested: Option<Window>) {
        if self.locked() {
            return;
        }
        let lab = self.workspaces.as_mut().unwrap();
        let Some(lifetime) = lab.scene.control().lifetime(target) else {
            return;
        };
        if lab.scene.focus(target.placement).is_err() {
            return;
        }
        if !self.navigation_blocked()
            && let Some(window) = self.presented_window(target, requested)
        {
            self.focus(Some(&window));
        } else {
            let lab = self.workspaces.as_mut().unwrap();
            lab.focus_revision += 1;
            lab.pending_focus = Some(Focus::Target(lifetime));
        }
        self.dirty = true;
    }

    // The session stack is shared. A sticky window raised on another
    // workspace must not outrank the destination's own keyboard history.
    pub(super) fn remembered_window(&self, output: OutputId) -> Option<Window> {
        let lab = self.workspaces.as_ref()?;
        let desktop = lab.scene.desktop();
        let workspace = desktop.active(output)?;
        let target = lab.scene.control().owner(desktop.focused(workspace)?)?;
        if target.output != output || target.placement.workspace != workspace {
            return None;
        }
        self.presented_window(target, None)
    }

    pub(super) fn parked_owner(&self) -> Option<Lifetime> {
        let lab = self.workspaces.as_ref()?;
        let (previous, revision) = lab.displaced?;
        (revision == lab.focus_revision
            && lab.keyboard_output.is_none()
            && self.focused().is_none()
            && matches!(lab.pending_focus, None | Some(Focus::Survivor(_)))
            && previous.still_joined(lab.scene.desktop()))
        .then_some(previous)
    }

    pub(super) fn returning_window(&self, output: OutputId) -> Option<Window> {
        let placement = self.parked_owner()?.target().placement;
        let lab = self.workspaces.as_ref()?;
        if lab.scene.desktop().active(output) != Some(placement.workspace) {
            return None;
        }
        if let Some(target) = lab.scene.control().owner(placement.window) {
            if target.output != output || target.placement != placement {
                return None;
            }
            self.presented_window(target, None)
        } else {
            // A layout change can hide the outgoing owner while its
            // replacement is still queued. Resume the saved visible tab.
            self.deck_replacement(output)
        }
    }

    pub(super) fn deck_replacement(&self, output: OutputId) -> Option<Window> {
        let lab = self.workspaces.as_ref()?;
        let (workspace, Mode::Deck, false) = lab.view(output)? else {
            return None;
        };
        let window = lab.scene.layout(workspace)?.deck_focus()?;
        let target = lab.scene.control().owner(window)?;
        if target.output != output || target.placement.workspace != workspace {
            return None;
        }
        self.presented_window(target, None)
    }

    pub(super) fn presented_window(
        &self,
        target: Target,
        requested: Option<Window>,
    ) -> Option<Window> {
        let lab = self.workspaces.as_ref().unwrap();
        let id = target.placement.window;
        let root = &lab.clients[&lab.members[&id]].window;
        let window = requested
            .as_ref()
            .filter(|window| lab.family(window) == Some(id))
            .or_else(|| {
                self.space
                    .elements()
                    .rev()
                    .find(|window| *window != root && lab.family(window) == Some(id))
            })
            .unwrap_or(root)
            .clone();
        // A row may have the same placement lifetime in the old split.
        // It cannot authorize a transfer to the newly selected tab.
        let selected = lab
            .scene
            .control()
            .view(target)
            .is_some_and(|view| view.tab.is_some());
        let ready = !selected || lab.displayed_tab(target).is_some();
        let window = self.modal_for(&window).cloned().unwrap_or(window);
        (ready && self.visible_owner(&window) == Some(target.output)).then_some(window)
    }

    // Do not replay activation, a hidden reveal, or a speculative handoff on
    // unlock. Only the previously focused family can retain keyboard focus.
    pub(in crate::session) fn suspend_workspace_focus(
        &mut self,
    ) -> Option<(Window, Lifetime, u64)> {
        self.cancel_dialog();
        self.invalidate_activation();
        let lab = self.workspaces.as_mut()?;
        lab.focus_revision += 1;
        lab.pending_focus = None;
        lab.follow = None;
        lab.reveal = None;
        let target = self.focused_target()?;
        let window = self.focused()?;
        // Attached dialogs share a family lifetime. Registration also pins
        // this particular map across the revision boundary above.
        let registered = self
            .workspaces
            .as_ref()?
            .clients
            .get(&key(window))?
            .registered;
        Some((
            window.clone(),
            self.control()?.lifetime(target)?,
            registered,
        ))
    }

    pub(in crate::session) fn resume_workspace_focus(
        &mut self,
        saved: Option<(Window, Lifetime, u64)>,
    ) {
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        // A role registered under cover can delay its first buffer until
        // after unlock. It never inherits map-time keyboard authority.
        let revision = lab.focus_revision;
        lab.focus_revision += 1;
        lab.pending_focus = None;
        lab.follow = None;
        lab.reveal = None;
        let Some((window, saved, registered)) = saved else {
            return;
        };
        let Some(client) = lab.clients.get(&key(&window)) else {
            return;
        };
        let prior = saved.target();
        let control = lab.scene.control();
        let Some(target) = control.owner(prior.placement.window) else {
            return;
        };
        if !self.keyboard_active
            || client.registered != registered
            || client.family() != Some(prior.placement.window)
            || !control
                .lifetime(target)
                .is_some_and(|current| current.same_membership(saved))
        {
            return;
        }
        // A detached desktop can return on a new output generation. Only
        // its fresh ordinary receipt can reauthorize the original holder.
        let replaced = target.output != prior.output;
        if replaced
            && (lab.scene.desktop().active(prior.output).is_some()
                || lab
                    .displayed
                    .get(&target.output)
                    .is_none_or(|shown| shown.focus_revision != revision))
        {
            return;
        }
        if self.focus_captured() {
            return;
        }
        let candidate = self.modal_for(&window).unwrap_or(&window);
        if (!replaced || candidate == &window)
            && self.visible_owner(candidate) == Some(target.output)
        {
            let candidate = candidate.clone();
            self.focus(Some(&candidate));
        }
    }

    pub(super) fn close_focused(&self) {
        // focused() can resolve a popup to its parent. Never substitute the
        // ancestor for the actual, currently presented keyboard resource.
        if let Some(surface) = self.keyboard.current_focus()
            && let Some(window) = self.focused()
            && top(window).wl_surface() == &surface
            && self.activation_source(&surface).is_some()
        {
            top(window).send_close();
        }
    }

    pub(super) fn focus_direction(&mut self, direction: Direction, fallback: Option<isize>) {
        if self.navigation_blocked() || self.workspace_modal() || self.popup_grab.is_some() {
            return;
        }
        let Some(root) = self.keyboard.current_focus() else {
            // An empty tail has no keyboard surface. A stale or blocked
            // surface, in contrast, must never authorize a workspace jump.
            if let Some(step) = fallback {
                self.step_workspace(step);
            }
            return;
        };
        let Some(from) = self.activation_source(&root) else {
            return;
        };
        let lab = self.workspaces.as_mut().unwrap();
        if lab.navigation_mode(from.target().output).is_none() {
            return;
        }
        let Some((_, head)) = lab
            .heads
            .values()
            .find(|(id, _)| *id == from.target().output)
        else {
            return;
        };
        let next = lab.scene.neighbor(from, direction, *head, |id| {
            lab.clients[&lab.members[&id]].mapped_root()
        });
        match next {
            Ok(Some(Neighbor::Visible(target))) => {
                self.take_control(target);
            }
            Ok(Some(Neighbor::Reveal(request))) if lab.scene.reveal(&request) => {
                lab.reveal = Some(request);
                self.dirty = true;
            }
            Ok(None) => {
                if let Some(step) = fallback {
                    self.step_workspace(step);
                }
            }
            _ => {}
        }
    }

    pub(in crate::session) fn follow_workspace_move(&mut self, placement: Placement) {
        let lab = self.workspaces.as_mut().unwrap();
        let desktop = lab.scene.desktop_mut();
        let Some(output) = desktop.output(placement.workspace) else {
            return;
        };
        if desktop.activate(output, placement.workspace).is_ok() {
            lab.follow = Some(Target { output, placement });
            self.dirty = true;
        }
    }

    // Both operations are single-use. Neither a stale reveal nor a moved
    // client whose destination retired can authorize a future mapping.
    pub(super) fn resolve_focus(&mut self) {
        if self.locked() {
            return;
        }
        let lab = self.workspaces.as_mut().unwrap();
        // Rejecting the first projection restores the terminal selection.
        // A donor that simply closed leaves the viewer selected and still
        // entitled to its first confirmed receipt.
        if let Some(Focus::Arrival(slot)) = lab.pending_focus
            && (lab.scene.desktop().focused(slot.workspace) != Some(slot.window)
                || lab.scene.desktop().home(slot.window) != Some(slot.workspace))
        {
            lab.pending_focus = None;
        }
        // A covered first buffer or a deck slot showing only letterboxing
        // has no input target. Keep the incumbent's shortcuts usable and
        // don't let a later resize replay the abandoned focus request.
        if let Some(Focus::Window(mapped)) = &lab.pending_focus
            && let Some(window) = lab.family(mapped)
            && lab.scene.control().owner(window).is_none()
            && let Some(workspace) = lab.scene.desktop().home(window)
            && (lab.scene.covered(Placement { window, workspace })
                || lab
                    .scene
                    .layout(workspace)
                    .is_some_and(|layout| layout.mode() == Mode::Deck)
                    && lab.scene.control().feedback(window).is_some())
        {
            lab.pending_focus = None;
        }
        let revealed = lab
            .reveal
            .take()
            .and_then(|request| lab.scene.revealed(request));
        let moved = lab.follow.take().filter(|target| {
            lab.scene.desktop().is_visible(target.placement)
                && lab.scene.control().lifetime(*target).is_some()
        });
        if let Some(target) = moved.or(revealed)
            && lab.scene.control().grab().is_none()
            && !lab.navigation.active()
        {
            self.take_control(target);
        }
    }
}
