//! The launcher grants one client a shell connection. Each role then has
//! independent pending requests, applied buffer geometry and presented hits.
//! No desktop window, namespace or other client credential implies a grant.

mod input;
mod layout;
mod paint;
mod placement;
mod protocol;

#[cfg(test)]
mod tests;

use std::io;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::Arc;

use smithay::desktop::{PopupKind, PopupManager, find_popup_root_surface};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1::ZwlrLayerShellV1 as Manager;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1 as LayerSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{get_parent, get_role, with_states};
use smithay::wayland::shell::wlr_layer::Layer;
use smithay::wayland::shell::xdg::{XDG_POPUP_ROLE, XdgShellState};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DisplayHandle, Resource};

use self::layout::{Reservations, Settings, Work};
pub(super) use self::placement::{Band, Surface};
use self::placement::{Placement, Trees};
use self::protocol::{Commit, Mapping};
use super::{Session, State, buffer, server};

type Extent = Size<i32, Logical>;
type Location = Point<i32, Logical>;
type Bounds = Rectangle<i32, Logical>;

#[derive(Default)]
pub(super) struct Layers {
    input: input::Input,
    roles: Vec<Role>,
    reservations: Reservations,
    trees: Trees,
}

impl Layers {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        // Register before the first client. On the system backend an added
        // global can reach existing registries before filtering takes effect.
        display.create_global::<State, Manager, _>(4, ());
        Self::default()
    }
}

impl Session {
    /// Admit the server end of a fresh socketpair supplied only to a trusted
    /// desktop shell command. The peer may create multiple layer surfaces.
    /// Disconnecting it withdraws those roles, not other shell clients.
    pub fn admit_shell(&mut self, stream: UnixStream) -> io::Result<()> {
        if self.state.workspaces.is_none() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a private shell socketpair",
            ));
        }
        self.state
            .display
            .insert_client(stream, Arc::new(server::Client::shell()))?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Explicit(usize),
    Automatic(Option<usize>),
}

impl Target {
    fn head(self) -> Option<usize> {
        match self {
            Self::Explicit(id) => Some(id),
            Self::Automatic(id) => id,
        }
    }

    // Removal is reconciled before a head number can be reused. Only an
    // implicit assignment may survive disconnection, including zero heads.
    fn reconcile(
        self,
        connected: impl FnOnce(usize) -> bool,
        fallback: Option<usize>,
    ) -> Option<Self> {
        if self.head().is_some_and(connected) {
            return Some(self);
        }
        match self {
            Self::Explicit(_) => None,
            Self::Automatic(_) => Some(Self::Automatic(fallback)),
        }
    }
}

struct Role {
    resource: LayerSurface,
    root: WlSurface,
    target: Target,
    mapping: Mapping,
    current: Option<Settings>,
    size: Option<Extent>,
    placement: Option<Placement>,
    tree: Vec<Rc<Surface>>,
}

impl Role {
    fn new(resource: LayerSurface, root: WlSurface, target: Target, layer: Layer) -> Self {
        Self {
            resource,
            root,
            target,
            mapping: Mapping::new(layer),
            current: None,
            size: None,
            placement: None,
            tree: Vec::new(),
        }
    }

    fn withdraw(&mut self, shell: &XdgShellState) {
        self.tree.clear();
        self.placement = None;
        placement::dismiss(shell, &self.root);
        if self.root.alive() {
            buffer::discard_tree(&self.root);
        }
    }

    fn unmap(&mut self, shell: &XdgShellState) {
        self.withdraw(shell);
        self.current = None;
        self.size = None;
    }
}

impl State {
    pub(super) fn layer_outputs(&mut self) {
        if self.layer.roles.is_empty() {
            return;
        }
        let fallback = self.heads.first().map(|head| head.id);
        let mut retired = false;
        self.layer.roles.retain_mut(|role| {
            let next = role
                .target
                .reconcile(|id| self.heads.iter().any(|head| head.id == id), fallback);
            if next == Some(role.target) {
                return true;
            }
            retired |= !role.tree.is_empty();
            role.withdraw(&self.shell);
            let Some(target) = next else {
                role.resource.closed();
                return false;
            };
            role.target = target;
            role.mapping.configures.retarget();
            true
        });
        self.layer.reservations.clear_heads();
        for index in 0..self.heads.len() {
            self.arrange_layers(self.heads[index].id, None);
        }
        self.dirty = true;
        if retired {
            self.retire_layers();
        }
    }

    // Reserve in layer priority and creation order. Neutral clients must
    // see the finished work area, including panels created after them.
    fn arrange_layers(&mut self, id: usize, changed: Option<&WlSurface>) {
        let head = self
            .heads
            .iter()
            .find(|head| head.id == id)
            .expect("live layer output");
        let clip = self
            .space
            .output_geometry(&head.output)
            .expect("mapped output");
        let output_scale = head.output.current_scale();
        let scale = output_scale.fractional_scale();
        let integer_scale = output_scale.integer_scale();
        let mut work = Work::new(clip);
        let mut retired = false;
        let mut moved = false;
        for exclusive in [true, false] {
            for layer in Band::Above.layers().into_iter().chain(Band::Below.layers()) {
                for role in &mut self.layer.roles {
                    let Some(settings) = role.current else {
                        continue;
                    };
                    if role.target.head() != Some(id)
                        || settings.layer != layer
                        || settings.exclusive().is_some() != exclusive
                    {
                        continue;
                    }
                    let (size, origin) = work.place(&settings, role.size);
                    let placement = Placement {
                        clip,
                        origin,
                        scale,
                        integer_scale,
                    };
                    if role.placement.is_none_or(|old| {
                        old.scale != scale || old.integer_scale != integer_scale || old.clip != clip
                    }) {
                        retired |= !role.tree.is_empty();
                        role.tree.clear();
                        role.mapping.configures.retarget();
                        with_states(&role.root, |data| placement.prefer(&role.root, data));
                    }
                    role.configure(size);
                    let repositioned = role.placement.replace(placement) != Some(placement);
                    moved |= repositioned;
                    if repositioned || changed == Some(&role.root) {
                        retired |= self.layer.trees.update(role);
                    }
                }
            }
        }
        self.layer.reservations.set(id, work.reserved, clip.size);
        if moved {
            self.reposition_layer_popups(id);
        }
        if retired {
            self.retire_layers();
        }
    }

    pub(super) fn reserve_layers(&mut self) {
        let lab = self.workspaces.as_deref_mut().expect("workspace update");
        self.layer.reservations.apply(
            &mut lab.scene,
            lab.heads.iter().map(|(&id, &(output, _))| (id, output)),
        );
    }

    pub(super) fn layer_popup_bounds(&self, root: &WlSurface) -> Option<Bounds> {
        let role = self.layer.roles.iter().find(|role| role.root == *root)?;
        let placement = role.placement?;
        // Smithay constrains a popup against both signed endpoints. Do not
        // hand it an unrepresentable far edge after an extreme margin.
        let mut bounds = placement.clip;
        bounds.loc.x = bounds.loc.x.checked_sub(placement.origin.x)?;
        bounds.loc.y = bounds.loc.y.checked_sub(placement.origin.y)?;
        bounds.loc.x.checked_add(bounds.size.w)?;
        bounds.loc.y.checked_add(bounds.size.h)?;
        Some(bounds)
    }

    fn reposition_layer_popups(&self, id: usize) {
        for role in &self.layer.roles {
            if role.target.head() != Some(id) || role.size.is_none() {
                continue;
            }
            for (kind, _) in PopupManager::popups_for_surface(&role.root) {
                if let PopupKind::Xdg(popup) = kind
                    && popup.is_initial_configure_sent()
                {
                    let positioner = popup.with_pending_state(|pending| pending.positioner);
                    if positioner.reactive {
                        self.place_popup(&popup, positioner);
                        let _ = popup.send_pending_configure();
                    }
                }
            }
        }
    }

    pub(super) fn layer_applied(&mut self, surface: &WlSurface, change: buffer::Root) {
        if self.layer.roles.is_empty()
            || !surface
                .client()
                .is_some_and(|client| server::is_shell(&client))
        {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let popup = if get_role(&root) == Some(XDG_POPUP_ROLE) {
            let Some(popup) = self.popups.find_popup(&root) else {
                return;
            };
            let Ok(parent) = find_popup_root_surface(&popup) else {
                return;
            };
            root = parent;
            Some(popup)
        } else {
            None
        };
        let Some(role) = self.layer.roles.iter_mut().find(|role| role.root == root) else {
            return;
        };
        if let Some(popup) = popup
            && popup.wl_surface() == surface
            && !buffer::mapped(surface)
            && role.tree.iter().any(|item| item.surface == *surface)
        {
            let _ = PopupManager::dismiss_popup(&root, &popup);
        }
        // Consume the staged settings even when the root upload failed.
        // Its children may have published new pixels or a different stack.
        if role.root == *surface
            && let Some(commit) = role.mapping.apply()
            && change == buffer::Root::Applied
        {
            let changed = match commit {
                Commit::Unmap => {
                    role.unmap(&self.shell);
                    true
                }
                Commit::Apply(settings) => {
                    let size = with_states(surface, |data| buffer::view(data).map(|view| view.dst));
                    let changed = role.current != Some(settings) || role.size != size;
                    role.current = Some(settings);
                    role.size = size;
                    changed
                }
            };
            if changed {
                let unmap = role.current.is_none();
                if let Some(id) = role.target.head() {
                    self.arrange_layers(id, Some(surface));
                }
                if unmap {
                    self.retire_layers();
                }
                return;
            }
        }
        // A pure damage/input-region update or a desynchronized child
        // replaces this tree only. It must not trigger a new layout solve.
        if self.layer.trees.update(role) {
            self.retire_layers();
        }
    }

    fn remove_layer(&mut self, matches: impl Fn(&Role) -> bool) {
        let Some(index) = self.layer.roles.iter().position(matches) else {
            return;
        };
        let mut role = self.layer.roles.remove(index);
        role.withdraw(&self.shell);
        if let Some(id) = role.target.head() {
            self.arrange_layers(id, None);
        }
        self.dirty = true;
        self.retire_layers();
    }

    pub(super) fn layer_destroyed(&mut self, surface: &WlSurface) {
        if self.layer.roles.iter().any(|role| role.root == *surface) {
            self.remove_layer(|role| role.root == *surface);
        } else if self
            .layer
            .roles
            .iter()
            .any(|role| role.tree.iter().any(|item| item.surface == *surface))
        {
            self.layer_tree_changed();
        }
    }

    pub(super) fn layer_tree_changed(&mut self) {
        let mut retired = false;
        for role in &mut self.layer.roles {
            if role.tree.len() > 1 {
                retired |= self.layer.trees.update(role);
            }
        }
        if retired {
            self.dirty = true;
            self.retire_layers();
        }
    }

    pub(super) fn suspend_layers(&mut self) {
        for role in &mut self.layer.roles {
            role.tree.clear();
            placement::dismiss(&self.shell, &role.root);
        }
        self.retire_layers();
    }

    pub(super) fn resume_layers(&mut self) {
        for role in &mut self.layer.roles {
            self.layer.trees.update(role);
            self.dirty |= !role.tree.is_empty();
        }
    }
}
