//! Smithay 0.7 keeps its pending layer configures until role destruction,
//! even across an unmap. Manage the request and acknowledgement lifetime
//! here so an old serial can never authorize a new map.

use std::collections::VecDeque;

use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_shell_v1 as shell;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::{
    Error, Request,
};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::{
    BufferAssignment, SurfaceAttributes, get_role, give_role, with_states,
};
use smithay::wayland::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, LAYER_SURFACE_ROLE, Layer,
};
use smithay::wayland::shell::xdg::{XDG_POPUP_ROLE, XdgPopupSurfaceData};
use wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup;
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use super::super::configure;
use super::{
    Extent, LayerSurface, Manager, Role, Settings, State, Target, buffer, placement, server,
};

// A stalled client can still have an in-flight ack for any outstanding
// serial. Coalesce new suggestions at capacity instead of evicting serials.
pub(super) const MAX_PENDING: usize = 64;

#[derive(Default)]
pub(super) struct Configures {
    pending: VecDeque<u32>,
    sent: Option<Extent>,
    deferred: Option<Extent>,
    acknowledged: bool,
}

impl Configures {
    pub fn suggest(&mut self, size: Extent, send: impl FnOnce(Extent) -> u32) {
        self.deferred = None;
        if self.sent == Some(size) {
            return;
        }
        if self.pending.len() == MAX_PENDING {
            self.deferred = Some(size);
            return;
        }
        self.pending.push_back(send(size));
        self.sent = Some(size);
    }

    pub fn ack(&mut self, serial: u32) -> Result<Option<Extent>, Error> {
        // Queue order, not numeric comparison, also works across serial wrap.
        let index = self
            .pending
            .iter()
            .position(|&n| n == serial)
            .ok_or(Error::InvalidSurfaceState)?;
        self.pending.drain(..=index);
        self.acknowledged = true;
        Ok(self.deferred.take())
    }

    pub fn may_attach(&self) -> bool {
        self.acknowledged
    }

    pub fn retarget(&mut self) {
        // A different scale or host warrants a new configure even at the
        // same logical size. Earlier suggestions can still be in flight.
        self.sent = None;
        self.deferred = None;
    }
}

pub(super) struct Mapping {
    initial: Layer,
    pub configures: Configures,
    pub pending: Settings,
    submitted: Option<Commit>,
}

impl Mapping {
    pub fn new(layer: Layer) -> Self {
        Self {
            initial: layer,
            configures: Configures::default(),
            pending: Settings {
                layer,
                ..Settings::default()
            },
            submitted: None,
        }
    }

    pub fn commit(&mut self, detach: bool) -> Result<(), Error> {
        // Pending requests can change while an acquire fence is held. Only
        // the settings in this transaction follow the applied view.
        self.submitted = Some(if detach {
            Commit::Unmap
        } else if self.pending.valid() {
            Commit::Apply(self.pending)
        } else {
            return Err(Error::InvalidSize);
        });
        Ok(())
    }

    pub fn apply(&mut self) -> Option<Commit> {
        let commit = self.submitted.take()?;
        if matches!(commit, Commit::Unmap) {
            *self = Self::new(self.initial);
        }
        Some(commit)
    }
}

impl Role {
    pub(super) fn configure(&mut self, size: Extent) {
        self.mapping.configures.suggest(size, |size| {
            let serial = SERIAL_COUNTER.next_serial().into();
            self.resource
                .configure(serial, size.w as u32, size.h as u32);
            serial
        });
    }

    fn request(&mut self, request: Request) -> Result<(), Error> {
        match request {
            Request::SetSize { width, height } => {
                self.mapping.pending.size = (
                    i32::try_from(width).map_err(|_| Error::InvalidSize)?,
                    i32::try_from(height).map_err(|_| Error::InvalidSize)?,
                )
                    .into();
            }
            Request::SetAnchor { anchor } => {
                self.mapping.pending.anchor =
                    Anchor::try_from(anchor).map_err(|(error, _)| error)?;
            }
            Request::SetExclusiveZone { zone } => self.mapping.pending.zone = zone.into(),
            Request::SetMargin {
                top,
                right,
                bottom,
                left,
            } => {
                self.mapping.pending.top = top;
                self.mapping.pending.right = right;
                self.mapping.pending.bottom = bottom;
                self.mapping.pending.left = left;
            }
            Request::SetLayer { layer } => {
                self.mapping.pending.layer =
                    Layer::try_from(layer).map_err(|_| Error::InvalidSurfaceState)?;
            }
            Request::SetKeyboardInteractivity {
                keyboard_interactivity,
            } => {
                let mode = KeyboardInteractivity::try_from(keyboard_interactivity)
                    .map_err(|(error, _)| error)?;
                if mode == KeyboardInteractivity::OnDemand && self.resource.version() < 4 {
                    return Err(Error::InvalidKeyboardInteractivity);
                }
                self.mapping.pending.keyboard = mode;
            }
            Request::AckConfigure { serial } => {
                if let Some(size) = self.mapping.configures.ack(serial)? {
                    self.configure(size);
                }
            }
            Request::Destroy => {}
            _ => return Err(Error::InvalidSurfaceState),
        }
        Ok(())
    }
}

impl State {
    // Check the request, not just the commit: an early attach followed by a
    // valid acknowledgement in the same dispatch batch is still an error.
    pub(in crate::session) fn layer_attach(&self, surface: &WlSurface) -> bool {
        if let Some(role) = self.layer.roles.iter().find(|role| role.root == *surface)
            && !role.mapping.configures.may_attach()
        {
            role.resource.post_error(
                Error::InvalidSurfaceState,
                "buffer attached before layer configure acknowledgement",
            );
            return false;
        }
        true
    }

    pub(in crate::session) fn layer_commit(&mut self, surface: &WlSurface) -> bool {
        if get_role(surface) == Some(XDG_POPUP_ROLE) {
            return !placement::denied(surface);
        }
        let Some(role) = self
            .layer
            .roles
            .iter_mut()
            .find(|role| role.root == *surface)
        else {
            return true;
        };
        let detach = with_states(surface, |data| {
            matches!(
                data.cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .buffer,
                Some(BufferAssignment::Removed)
            )
        });
        if let Err(error) = role
            .mapping
            .commit(detach && (role.current.is_some() || buffer::attached(surface)))
        {
            role.resource
                .post_error(error, "zero extent requires opposing anchors");
            return false;
        }
        true
    }

    fn parent_popup(&mut self, parent: &WlSurface, popup: &XdgPopup) -> Result<(), Error> {
        let popup = self
            .shell
            .get_popup(popup)
            .filter(|popup| popup.alive())
            .ok_or(Error::InvalidSurfaceState)?;
        with_states(popup.wl_surface(), |data| {
            let mut attrs = data
                .data_map
                .get::<XdgPopupSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            if attrs.committed || attrs.parent.is_some() {
                return Err(Error::InvalidSurfaceState);
            }
            attrs.parent = Some(parent.clone());
            Ok(())
        })?;
        // new_popup registered this parentless popup already. PopupManager
        // inserts it into the parent's tree on the first surface commit.
        let positioner = popup.with_pending_state(|pending| pending.positioner);
        self.place_popup(&popup, positioner);
        Ok(())
    }
}

pub(super) enum Commit {
    Apply(Settings),
    Unmap,
}

impl GlobalDispatch<Manager, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_shell(&client)
    }

    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        if state.workspaces.is_some() && server::is_shell(client) {
            init.init(id, ());
        } else {
            init.post_error(id, shell::Error::Role, "layer shell is private");
        }
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &Manager,
        request: shell::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let shell::Request::GetLayerSurface {
            id,
            surface,
            output,
            layer,
            ..
        } = request
        else {
            return;
        };
        let resource = init.init(id, ());
        let Ok(layer) = Layer::try_from(layer) else {
            manager.post_error(shell::Error::InvalidLayer, "unknown layer");
            return;
        };
        // Smithay permits repeating the same role string. A wl_surface must
        // not acquire two independent layer state machines, even on one peer.
        if !server::is_shell(client)
            || configure::has_xdg_surface(&surface)
            || with_states(&surface, |data| data.role.is_some())
            || give_role(&surface, LAYER_SURFACE_ROLE).is_err()
        {
            manager.post_error(shell::Error::Role, "surface already assigned");
            return;
        }
        let pending = with_states(&surface, |data| {
            matches!(
                data.cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .buffer,
                Some(BufferAssignment::NewBuffer(_))
            )
        });
        if pending || buffer::attached(&surface) {
            manager.post_error(
                shell::Error::AlreadyConstructed,
                "surface already has a buffer",
            );
            return;
        }
        let target = if let Some(output) = output {
            let Some(head) = state.heads.iter().find(|head| head.output.owns(&output)) else {
                resource.closed();
                return;
            };
            Target::Explicit(head.id)
        } else {
            Target::Automatic(state.heads.first().map(|head| head.id))
        };
        state
            .layer
            .roles
            .push(Role::new(resource, surface, target, layer));
    }
}

impl Dispatch<LayerSurface, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &LayerSurface,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(role) = state
            .layer
            .roles
            .iter_mut()
            .find(|role| role.resource == *resource)
        else {
            // A closed role is inert, including requests already in flight.
            return;
        };
        let result = if let Request::GetPopup { popup } = request {
            let root = role.root.clone();
            state.parent_popup(&root, &popup)
        } else {
            role.request(request)
        };
        if let Err(error) = result {
            resource.post_error(error, "invalid layer surface request");
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &LayerSurface, _: &()) {
        state.remove_layer(|role| role.resource == *resource);
    }
}
