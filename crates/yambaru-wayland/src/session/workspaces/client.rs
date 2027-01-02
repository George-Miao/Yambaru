use std::time::{Duration, Instant};
use std::{io, mem};

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Transform;
use smithay::wayland::compositor::{send_surface_state, with_states};
use smithay::wayland::fractional_scale::with_fractional_scale;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData};
use wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use yambaru_color::style::Style;
use yambaru_core::control::{Control, Target};
use yambaru_core::geometry::Size;
use yambaru_core::layout::{Expansion, Limits, Mode};
use yambaru_core::presented::{Configures, Error, Surface};
use yambaru_core::scene::ScratchChange;
use yambaru_core::{OutputId, Placement, WindowId, WorkspaceId, scene};

use super::super::buffer;
use super::super::shell::{key, top};
use super::launch::Destination;
use super::rules::Initial;
use super::{Focus, PlacementEffect, Policy, State, Workspaces, rect};

const LAYOUT_WAIT: Duration = Duration::from_millis(70);

// In these layouts choosing a newly registered tile can cover the
// incumbent. Wait for permission to focus its first mapped buffer.
fn selects_on_map(mode: Mode) -> bool {
    matches!(mode, Mode::Deck | Mode::Monocle)
}

// A dialog and a toplevel have the same wire identity. Only an independent
// window owns a desktop membership or a per-output presentation history.
enum Role {
    Attached(Option<WindowId>, Configures),
    Member(WindowId, Surface),
}

pub(super) struct Client {
    pub window: Window,
    pub urgent: bool,
    pub registered: u64,
    pub last_focus: u64,
    pub(super) origin: Option<(OutputId, WorkspaceId)>,
    pub(super) initial: Option<Initial>,
    // Resolved on identity or policy change, never in a frame's paint loop.
    pub(super) style: Option<Style>,
    // Configured fullscreen area for the published content. The client's
    // geometry may be smaller (letterbox) or a simulated tile on another page.
    pub(super) fullscreen: Option<Size>,
    limits: Limits,
    role: Role,
    respond: bool,
}

impl Client {
    pub(super) fn initial_placement(&self) -> Option<PlacementEffect> {
        match self.initial {
            Some(Initial::Applied(effect)) => Some(effect),
            _ => None,
        }
    }

    pub(super) fn mapped_root(&self) -> bool {
        self.surface()
            .is_some_and(|surface| surface.committed().is_some())
    }

    pub(super) fn committed_size(&self) -> Size {
        match &self.role {
            Role::Attached(_, history) => history.committed(),
            Role::Member(_, surface) => surface.committed(),
        }
        .expect("first mapped buffer")
        .geometry
        .size
    }

    pub fn family(&self) -> Option<WindowId> {
        match self.role {
            Role::Attached(parent, _) => parent,
            Role::Member(id, _) => Some(id),
        }
    }

    pub fn surface(&self) -> Option<&Surface> {
        match &self.role {
            Role::Member(_, surface) => Some(surface),
            Role::Attached(..) => None,
        }
    }

    pub fn surface_mut(&mut self) -> Option<&mut Surface> {
        match &mut self.role {
            Role::Member(_, surface) => Some(surface),
            Role::Attached(..) => None,
        }
    }

    fn read_limits(window: &Window) -> Limits {
        with_states(top(window).wl_surface(), |data| {
            let mut cached = data.cached_state.get::<SurfaceCachedState>();
            let state = cached.current();
            let min = state.min_size;
            let max = state.max_size;
            let upper = |axis| {
                if axis == 0 {
                    i32::MAX as u32
                } else {
                    axis as u32
                }
            };
            let min = Size::new(min.w.max(1) as u32, min.h.max(1) as u32).unwrap();
            let max = Size::new(upper(max.w), upper(max.h)).unwrap();
            Limits::new(min, max).unwrap_or_default()
        })
    }

    pub fn state(&self) -> scene::Client {
        scene::Client {
            geometry: self
                .surface()
                .and_then(Surface::committed)
                .map(|commit| commit.geometry),
            limits: self.limits,
        }
    }

    fn configure(
        &mut self,
        control: &Control,
        now: Duration,
        expansion: Option<Expansion>,
    ) -> Result<(), Error> {
        let top = top(&self.window);
        if let Role::Member(_, surface) = &mut self.role
            && surface
                .sync_with(control, now, expansion, |feedback| {
                    top.with_pending_state(|state| {
                        state.size = Some(
                            (feedback.size.width() as i32, feedback.size.height() as i32).into(),
                        );
                    });
                    top.send_configure().into()
                })?
                .is_some()
        {
            self.respond = false;
            return Ok(());
        }
        // Initial dialogs and offscreen windows still require an initial
        // configure. Activation-only serials also participate in XDG ack order.
        if self.respond || top.has_pending_changes() {
            let send = || top.send_configure().into();
            match &mut self.role {
                Role::Attached(_, history) => history.configure_with(now, send)?,
                Role::Member(_, surface) => surface.configure_with(now, send)?,
            };
            self.respond = false;
        }
        Ok(())
    }
}

impl State {
    // Closing a workspace's final member, an active tab or the outgoing
    // owner during a layout change can expose a new owner on the next flip.
    pub(in crate::session) fn focus_after_replacement(
        &mut self,
        workspace: WorkspaceId,
        live: bool,
    ) {
        let lab = self.workspaces.as_mut().unwrap();
        let pending = lab.pending_focus.take();
        let reveal = lab.reveal.take();
        let follow = lab.follow.take();
        if live {
            self.focus(None);
        } else {
            // During disconnect, leave would reference a clientless surface.
            lab.keyboard_output = None;
            lab.focus_revision += 1;
        }
        let lab = self.workspaces.as_mut().unwrap();
        lab.reveal = reveal;
        lab.follow = follow;
        lab.pending_focus = if pending.is_none() && lab.reveal.is_none() && lab.follow.is_none() {
            lab.scene
                .desktop()
                .output(workspace)
                .map(|output| Focus::Replacement(output, workspace))
        } else {
            pending
        };
    }
}

impl Workspaces {
    pub(in crate::session) fn register(&mut self, window: &Window) {
        let origin = if self.policy == Policy::Desktop {
            self.placement_origin()
        } else {
            None
        };
        let limits = Client::read_limits(window);
        self.clients
            .entry(key(window))
            .and_modify(|client| client.limits = limits)
            .or_insert_with(|| Client {
                window: window.clone(),
                registered: self.focus_revision,
                last_focus: 0,
                origin,
                initial: None,
                style: self.appearance.matched(window),
                urgent: false,
                limits,
                role: Role::Attached(None, Configures::default()),
                respond: false,
                fullscreen: None,
            });
    }

    pub(in crate::session) fn closing_viewer(&self, root: &Window, focused: &Window) -> bool {
        let Some(Role::Member(viewer, _)) = self.clients.get(&key(root)).map(|client| &client.role)
        else {
            return false;
        };
        self.family(focused) == Some(*viewer)
            && self.scene.desktop().terminal_for(*viewer).is_some()
    }

    pub(in crate::session) fn close(&mut self, window: &Window) -> Option<WorkspaceId> {
        let key = key(window);
        self.background.withdraw(key);
        self.launches.unmap(key);
        self.activation.revoke(top(window).wl_surface());
        if matches!(&self.pending_focus, Some(Focus::Window(pending)) if pending == window) {
            self.pending_focus = None;
        }
        // A submitted switch may already have withdrawn the outgoing
        // controller. Read its receipt before retiring the surface.
        let outgoing = self.keyboard_output.and_then(|output| {
            let workspace = self.displayed.get(&output)?.workspace;
            let window = self.clients.get(&key)?.family()?;
            let target = Target {
                output,
                placement: Placement { window, workspace },
            };
            // The proposed mode may already have withdrawn this tile
            // from Control. Its old frame can authorize waiting for the
            // next flip, never keyboard delivery to the incoming tile.
            (self.displayed_tab(target).is_some()
                || (self.current_mode(output).is_none() && self.displayed_role(target).is_some()))
            .then_some(target)
        });
        let Role::Member(id, _) = self.clients.remove(&key)?.role else {
            return None;
        };
        self.members.remove(&id);
        let control = self.scene.control();
        let owner = outgoing.or_else(|| control.owner(id)).filter(|target| {
            self.keyboard_output == Some(target.output)
                && self.scene.desktop().active(target.output) == Some(target.placement.workspace)
        });
        let replaced = self.scene.desktop().terminal_for(id).is_some();
        let pending_selection = match self.pending_focus {
            Some(Focus::Target(lifetime)) => {
                let target = lifetime.target();
                target.placement.window == id
                    && control.lifetime(target) == Some(lifetime)
                    && control.view(target).is_some_and(|view| view.tab.is_some())
            }
            _ => false,
        };
        let recovering = match self.pending_focus {
            Some(Focus::Replacement(output, workspace)) => {
                self.scene.desktop().active(output) == Some(workspace)
                    && self.keyboard_output.is_none()
                    && self.reveal.is_none()
                    && self.follow.is_none()
            }
            _ => false,
        };
        // Before releasing the loan, redirect an interrupted home request
        // to the member underneath. Keep its revision: a later keyboard
        // choice, a different membership, or a tagged copy cannot claim it.
        if let Some((requested, _)) = &mut self.displaced
            && requested.target().placement.window == id
            && let Some(terminal) = requested.covered_terminal(self.scene.desktop())
        {
            *requested = terminal;
        }
        self.scene.desktop_mut().close(id).expect("live membership");
        let desktop = self.scene.desktop();
        match self.pending_focus {
            Some(Focus::Arrival(slot)) if slot.window == id => {
                self.focus_revision += 1;
                self.pending_focus = desktop
                    .output(slot.workspace)
                    .filter(|&output| desktop.active(output) == Some(slot.workspace))
                    .map(|output| Focus::Workspace(output, slot.workspace, None));
            }
            Some(Focus::Target(lifetime)) if pending_selection => {
                // The destination can close between solve and flip. Invalidate
                // its queued receipt and recover on the replacement's first
                // flip.
                self.focus_revision += 1;
                let output = lifetime.target().output;
                self.pending_focus = desktop
                    .active(output)
                    .map(|next| Focus::Workspace(output, next, None));
            }
            Some(Focus::Workspace(output, workspace, _))
                if desktop.output(workspace) != Some(output) =>
            {
                self.pending_focus = None;
            }
            Some(Focus::Replacement(output, workspace))
                if !recovering || desktop.active(output) != Some(workspace) =>
            {
                // The last member of the successor can disappear in the
                // same disconnect. A queued frame for it cannot grant focus.
                self.focus_revision += 1;
                self.pending_focus = if recovering && desktop.output(workspace).is_none() {
                    desktop
                        .active(output)
                        .map(|next| Focus::Replacement(output, next))
                } else {
                    None
                };
            }
            _ => {}
        }
        let owner = owner?;
        let shown = self.displayed.get(&owner.output)?;
        let next = desktop.active(owner.output)?;
        (shown.workspace == owner.placement.workspace
            && shown.preview.is_none()
            && !shown.targets.is_passive()
            // A terminal covered by this child is not a visible fallback
            // yet. Its own first return frame must carry the handoff.
            && (replaced || outgoing.is_some() || next != shown.workspace))
            .then_some(next)
    }

    // Before the initial role commit no configure may be sent. Thereafter
    // even redundant or denied requests need a serial in the ACK history.
    pub(in crate::session) fn respond(&mut self, surface: &ToplevelSurface) -> Option<WindowId> {
        let client = self
            .clients
            .values_mut()
            .find(|client| top(&client.window) == surface)?;
        client.respond = true;
        match client.role {
            Role::Member(id, _) => Some(id),
            Role::Attached(..) => None,
        }
    }

    pub(in crate::session) fn expand(
        &mut self,
        surface: &ToplevelSurface,
        kind: Expansion,
        set: bool,
    ) {
        let Some(window) = self.respond(surface) else {
            return;
        };
        let Some(owner) = self.scene.control().owner(window) else {
            return;
        };
        let workspace = owner.placement.workspace;
        if self.scene.desktop().is_scratchpad(window)
            || !self.scene.desktop().is_visible(owner.placement)
            || self.scene.desktop().output(workspace) != Some(owner.output)
        {
            return;
        }
        // The client can leave simulated fullscreen, but repeating its
        // fullscreen request cannot take over the whole output. respond()
        // still guarantees a configure for every accepted or denied request.
        if self
            .scene
            .layout(workspace)
            .is_some_and(|l| l.simulated_fullscreen(window))
        {
            if kind == Expansion::Fullscreen && !set {
                self.scene
                    .layout_mut(workspace)
                    .unwrap()
                    .set_simulated_fullscreen(window, false);
            }
            return;
        }
        self.set_expansion(owner.placement, kind, set);
    }

    // A key changes the presented window, not a different client's pending
    // request. Only the client may change its restore state under fullscreen.
    pub(super) fn toggle_expansion(&mut self, placement: Placement, kind: Expansion) -> bool {
        if self.scene.desktop().is_scratchpad(placement.window) {
            return false;
        }
        let current = self
            .scene
            .layout(placement.workspace)
            .and_then(|layout| layout.active_expansion());
        if let Some((window, state)) = current
            && (window != placement.window
                || (state == Expansion::Fullscreen && kind == Expansion::Maximized))
        {
            return false;
        }
        self.set_expansion(placement, kind, current != Some((placement.window, kind)))
    }

    fn set_expansion(&mut self, placement: Placement, kind: Expansion, set: bool) -> bool {
        let Placement { window, workspace } = placement;
        let layout = self.scene.layout_mut(workspace).expect("owner workspace");
        // An overlay cannot steal a neighbor's expansion or its restore state.
        if layout.always_on_top(window) {
            return false;
        }
        let current = layout.expansion();
        let maximized = Some((window, Expansion::Maximized));
        let fullscreen = Some((window, Expansion::Fullscreen));
        match (kind, set) {
            (Expansion::Maximized, _) if current == fullscreen => {
                if set {
                    self.restore.insert(placement);
                } else {
                    self.restore.remove(&placement);
                }
            }
            (Expansion::Fullscreen, true) if current != fullscreen => {
                if current == maximized {
                    self.restore.insert(placement);
                } else {
                    self.restore.remove(&placement);
                }
                layout.expand(fullscreen);
            }
            (Expansion::Fullscreen, false) if current == fullscreen => {
                let restore = self.restore.remove(&placement);
                layout.expand(if restore { maximized } else { None });
            }
            (Expansion::Maximized, true) => {
                layout.expand(maximized);
            }
            (Expansion::Maximized, false) if current == maximized => {
                layout.expand(None);
            }
            _ => {}
        }
        true
    }

    pub(in crate::session) fn ack(&mut self, surface: &WlSurface, serial: u32) -> bool {
        let Some(client) = self
            .clients
            .values_mut()
            .find(|client| top(&client.window).wl_surface() == surface)
        else {
            return false;
        };
        match &mut client.role {
            Role::Attached(_, history) => history.ack(serial).is_ok(),
            Role::Member(id, surface) => surface.ack(*id, serial).is_ok(),
        }
    }

    // Only an authorized first buffer may replace the tiled incumbent.
    // A provisional configure or stale launch must not cover the keyboard.
    pub(in crate::session) fn reveal_map(&mut self, window: &Window) {
        let Role::Member(id, _) = self.clients[&key(window)].role else {
            return;
        };
        let Some(workspace) = self.scene.desktop().home(id) else {
            return;
        };
        let placement = Placement {
            window: id,
            workspace,
        };
        if self.scene.desktop().is_visible(placement)
            && !self.scene.covered(placement)
            && self
                .scene
                .layout(workspace)
                .is_some_and(|l| selects_on_map(l.mode()))
        {
            self.scene.layout_mut(workspace).unwrap().reveal_on_map(id);
        }
    }

    // Publish every root commit, even a frame-only request. Equal buffer
    // dimensions alone cannot prove that this is the same layout.
    pub(in crate::session) fn commit(&mut self, window: &Window, app_changed: bool) -> bool {
        let geometry = rect(buffer::projected_geometry(window));
        let client = self.clients.get_mut(&key(window)).expect("configured role");
        let previous = client.surface().and_then(Surface::committed);
        let fullscreen = client.fullscreen;
        let limits = client.limits;
        client.limits = Client::read_limits(window);
        let committed = match &mut client.role {
            Role::Attached(_, history) => {
                let next = history.committed().map_or(1, |commit| commit.id + 1);
                history.commit(next, geometry)
            }
            Role::Member(id, surface) => {
                let next = surface.committed().map_or(1, |commit| commit.id + 1);
                surface.commit(*id, next, geometry)
            }
        };
        let committed = committed.expect("attach requires an acknowledged configure");
        // Read the applied role only when this root's buffers are published.
        // A newer configure can already be pending after a page reversal;
        // its ack, and even a fenced commit, do not change drawable pixels.
        client.fullscreen = with_states(top(window).wl_surface(), |data| {
            let role = data
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            let state = &role.current;
            let size = state
                .size
                .filter(|_| state.states.contains(XdgState::Fullscreen))?;
            Size::new(size.w as u32, size.h as u32)
        });
        if app_changed {
            client.style = self.appearance.matched(window);
        }
        self.background.watch(window);
        !app_changed
            && !client.respond
            && limits == client.limits
            && fullscreen == client.fullscreen
            && previous.is_some_and(|old| {
                old.geometry == committed.geometry && old.serial == committed.serial
            })
            && !top(window).has_pending_changes()
    }

    pub(in crate::session) fn subsurface_changed(&mut self, window: &Window) {
        let Some(client) = self.clients.get_mut(&key(window)) else {
            return;
        };
        if !buffer::mapped(top(window).wl_surface()) || buffer::has_explicit_geometry(window) {
            return;
        }
        let geometry = rect(buffer::projected_geometry(window));
        match &mut client.role {
            Role::Attached(_, history) => history.update_geometry(geometry),
            Role::Member(id, surface) => surface
                .update_geometry(*id, geometry)
                .expect("live generation"),
        };
    }

    pub(super) fn membership(&mut self) -> io::Result<()> {
        // Promote and demote first. A parent can itself be reparented in the
        // same dispatch, so resolve ancestry only once memberships are final.
        let mut waiting = Vec::new();
        for (&key, client) in &mut self.clients {
            let top = top(&client.window);
            let parent = top.parent();
            if parent.is_some() {
                client.initial = None;
            }
            match (&mut client.role, parent) {
                (Role::Attached(_, history), None) => {
                    // Disconnection can precede the destruction callback by
                    // one dispatch. Do not open a home for a dead root.
                    let Some(peer) = top.wl_surface().client() else {
                        continue;
                    };
                    // A startup handshake is not a window. Give the client
                    // its initial configure without consuming the empty tail
                    // or moving the incumbent's tiled insertion point.
                    if self.launches.pending(&peer).is_some() {
                        client.respond |= !top.is_initial_configure_sent();
                        continue;
                    }
                    let direct = self.launches.claimed(&peer);
                    let desktop = self.scene.desktop_mut();
                    // An app launch does not reserve a destination. Choose
                    // from the live presentations when membership is formed.
                    let workspace = match self.policy {
                        Policy::Desktop => {
                            let confirmed = |output| {
                                let shown = self.displayed.get(&output)?;
                                let active = desktop.active(output)?;
                                (shown.workspace == active
                                    && shown.preview.is_none()
                                    && !shown.targets.is_passive())
                                .then_some(active)
                            };
                            self.keyboard_output
                                .and_then(confirmed)
                                .or_else(|| self.displayed.keys().copied().find_map(confirmed))
                                .or_else(|| {
                                    self.heads.values().find_map(|(id, _)| desktop.active(*id))
                                })
                        }
                        Policy::Lab => self
                            .heads
                            .get(&self.open_on)
                            .or_else(|| self.heads.values().next())
                            .and_then(|(output, _)| desktop.active(*output))
                            .or_else(|| desktop.workspaces().next()),
                    };
                    let Some(workspace) = workspace else {
                        // Native clients can connect before the first head.
                        // Keep their configure and actual commit history until
                        // there is a real workspace to own the membership.
                        continue;
                    };
                    let arrival = self.launches.arrival(key);
                    let origin = arrival.and_then(|(_, origin)| origin).filter(|origin| {
                        origin.revision == self.focus_revision
                            && desktop.active(origin.output) == Some(origin.workspace)
                    });
                    let workspace = origin.map_or(workspace, |origin| origin.workspace);
                    let follow = origin.filter(|_| {
                        self.pending_focus.is_none()
                            && self.follow.is_none()
                            && self.reveal.is_none()
                            && !self.navigation.active()
                            && self.dialog.is_none()
                    });
                    let window = desktop.open(workspace).map_err(io::Error::other)?;
                    self.members.insert(window, key);
                    client.last_focus = 0;
                    client.role =
                        Role::Member(window, mem::take(history).into_surface(window, LAYOUT_WAIT));
                    if let Some((Destination::Scratchpad(name), _)) = arrival {
                        let output = desktop.output(workspace).expect("live launch workspace");
                        let area = self
                            .heads
                            .values()
                            .find(|(id, _)| *id == output)
                            .expect("live head")
                            .1
                            .area;
                        assert!(self.scene.register_scratchpad(
                            window,
                            name.clone(),
                            area,
                            client.committed_size()
                        ));
                        if follow.is_some()
                            && let Some(ScratchChange::Shown(placement)) =
                                self.scene.toggle_named_scratchpad(workspace, name)
                        {
                            self.follow = Some(Target { output, placement });
                        }
                    } else if let Some((Destination::Terminal { from, .. }, _)) = arrival {
                        if follow.is_some() && self.scene.replace_terminal(*from, window) {
                            // The layout already selected this slot. A second
                            // explicit focus command would recenter a panned
                            // strip.
                            self.focus_revision += 1;
                            self.pending_focus =
                                Some(Focus::Arrival(Placement { window, workspace }));
                        }
                    } else if !direct
                        && client.registered == self.focus_revision
                        && self.scene.control().grab().is_none()
                        && !self.navigation.active()
                        && self.dialog.is_none()
                        && self.pending_focus.is_none()
                        && self
                            .scene
                            .layout(workspace)
                            .is_none_or(|l| !selects_on_map(l.mode()))
                    {
                        self.scene
                            .focus(Placement { window, workspace })
                            .map_err(io::Error::other)?;
                    }
                }
                (Role::Member(id, _), Some(_)) => {
                    self.scene
                        .desktop_mut()
                        .close(*id)
                        .map_err(io::Error::other)?;
                    self.members.remove(id);
                    let Role::Member(_, surface) = mem::replace(
                        &mut client.role,
                        Role::Attached(None, Configures::default()),
                    ) else {
                        unreachable!()
                    };
                    client.role = Role::Attached(None, surface.into_configures());
                    client.urgent = false;
                    top.with_pending_state(|state| state.size = None);
                }
                _ => {}
            }
            if let Some(Initial::Waiting(_)) = client.initial
                && !self.heads.is_empty()
                && let Role::Member(id, _) = client.role
            {
                waiting.push(id);
            }
        }
        // A mapped client waiting for the first connected head keeps the
        // claim. A completed promotion or a new parent consumes it.
        self.launches.retire_maps(|root| {
            let client = &self.clients[&root];
            client.surface().is_some() || top(&client.window).parent().is_some()
        });
        for id in waiting {
            let client = self.clients.get_mut(&self.members[&id]).unwrap();
            let Some(Initial::Waiting(decision)) = client.initial.take() else {
                unreachable!()
            };
            // Applying a headless map cannot revive its original focus grant.
            let _ = self.place_initial(id, decision);
        }
        let mut ancestry = Vec::new();
        for (&key, client) in &self.clients {
            if let Role::Attached(..) = client.role {
                let mut ancestor = client;
                while let Some(parent) = top(&ancestor.window).parent() {
                    ancestor = self
                        .clients
                        .values()
                        .find(|c| top(&c.window).wl_surface() == &parent)
                        .expect("mapped parent");
                }
                ancestry.push((key, ancestor.family()));
            }
        }
        for (key, id) in ancestry {
            if let Role::Attached(parent, _) = &mut self.clients.get_mut(&key).unwrap().role {
                *parent = id;
            }
        }
        Ok(())
    }

    pub(super) fn configure(&mut self, started: Instant) -> io::Result<()> {
        let now = started.elapsed();
        let control = self.scene.control();
        let desktop = self.scene.desktop();
        self.restore.retain(|&Placement { window, workspace }| {
            self.scene
                .layout(workspace)
                .and_then(|layout| layout.expansion())
                == Some((window, Expansion::Fullscreen))
                || (desktop.home(window) == Some(workspace)
                    && desktop.replacement_for(window).is_some())
        });
        self.waiting.clear();
        for client in self.clients.values_mut() {
            let expansion = match client.role {
                Role::Attached(..) => None,
                Role::Member(window, _) => control.owner(window).and_then(|owner| {
                    self.scene
                        .layout(owner.placement.workspace)?
                        .client_expansion(window)
                }),
            };
            top(&client.window).with_pending_state(|state| {
                for (kind, bit) in [
                    (Expansion::Maximized, XdgState::Maximized),
                    (Expansion::Fullscreen, XdgState::Fullscreen),
                ] {
                    if expansion == Some(kind) {
                        state.states.set(bit);
                    } else {
                        state.states.unset(bit);
                    }
                }
            });
            if let Some(feedback) = client.family().and_then(|id| control.feedback(id)) {
                let units = feedback.scale.units();
                client.window.with_surfaces(|surface, data| {
                    send_surface_state(
                        surface,
                        data,
                        units.div_ceil(120) as i32,
                        Transform::Normal,
                    );
                    with_fractional_scale(data, |state| {
                        state.set_preferred_scale(f64::from(units) / 120.)
                    });
                });
            }
            match client.configure(control, now, expansion) {
                Ok(()) | Err(Error::Backpressure) => {}
                Err(error) => return Err(io::Error::other(error)),
            }
            if let Role::Member(window, surface) = &mut client.role
                && surface.committed().is_some()
                && let Some(bound) = surface.barrier(now)
            {
                self.waiting.push(*window);
                // The cap belongs to the pending multi-head frame. A later
                // resize, even on another output, cannot renew its budget.
                let deadline = started + bound;
                self.cap = Some(self.cap.map_or(deadline, |prior| prior.min(deadline)));
            }
        }
        Ok(())
    }
}
