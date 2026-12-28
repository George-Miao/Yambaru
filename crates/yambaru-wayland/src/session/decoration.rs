use std::cell::Cell;

use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::{
    zxdg_decoration_manager_v1::{self as manager, ZxdgDecorationManagerV1 as Manager},
    zxdg_toplevel_decoration_v1::{self as decoration, Error, Mode, ZxdgToplevelDecorationV1 as Decoration},
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, Resource, WEnum, delegate_global_dispatch,
};
use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes, with_states};
use smithay::wayland::shell::xdg::decoration::{
    XdgDecorationHandler, XdgDecorationManagerGlobalData, XdgDecorationState,
};
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};

use super::{State, buffer};

// A new v1 decoration blocks non-null attachments until its first configure,
// even when the client has acknowledged an earlier bare xdg_surface.configure.
#[derive(Default)]
struct AwaitingConfigure(Cell<bool>);

pub(super) fn reject_attach(surface: &WlSurface, client: &Client, display: &DisplayHandle) -> bool {
    let waiting = with_states(surface, |data| {
        let Some(waiting) = data.data_map.get::<AwaitingConfigure>() else {
            return false;
        };
        if waiting.0.get()
            && data
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .initial_decoration_configure_sent
        {
            waiting.0.set(false);
        }
        waiting.0.get()
    });
    if !waiting {
        return false;
    }
    // Smithay keeps the decoration handle private. Only on a protocol error,
    // find this client's live decoration for the offending toplevel. Resolve
    // resources outside with_all_objects_for, which holds the backend lock.
    let mut ids = Vec::new();
    let _ = display
        .backend_handle()
        .with_all_objects_for(client.id(), |id| {
            if id.interface().name == Decoration::interface().name {
                ids.push(id);
            }
        });
    for id in ids {
        if let Ok(decoration) = Decoration::from_id(display, id)
            && let Some(top) = decoration.data::<ToplevelSurface>()
            && top.wl_surface() == surface
            && top.alive()
        {
            decoration.post_error(
                Error::UnconfiguredBuffer,
                "buffer attached before decoration configure",
            );
            return true;
        }
    }
    false
}

impl State {
    fn decorate(&mut self, top: ToplevelSurface, new: bool) {
        // Smithay suppresses an unchanged mode. Latch any first configure
        // before resetting its retransmit flag: renegotiation never revokes
        // attachment permission, but destroy followed by creation does.
        with_states(top.wl_surface(), |data| {
            let waiting = data.data_map.get_or_insert(AwaitingConfigure::default);
            let mut role = data
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            if new || role.initial_decoration_configure_sent {
                waiting.0.set(new);
            }
            role.initial_decoration_configure_sent = false;
        });
        // There is no server frame. Keep the first reply together with the
        // initial size, after the client's bufferless role commit.
        top.with_pending_state(|state| state.decoration_mode = Some(Mode::ClientSide));
        if !top.is_initial_configure_sent() {
            return;
        }
        if let Some(workspaces) = &mut self.workspaces {
            workspaces.respond(&top);
            self.dirty = true;
        } else {
            top.send_configure();
        }
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, top: ToplevelSurface) {
        self.decorate(top, true);
    }

    fn request_mode(&mut self, top: ToplevelSurface, _: Mode) {
        self.decorate(top, false);
    }

    fn unset_mode(&mut self, top: ToplevelSurface) {
        self.decorate(top, false);
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &Manager,
        request: manager::Request,
        data: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        // Smithay advertises v1, which forbids creating a decoration with a
        // buffer already attached, even before that attachment is committed.
        if let manager::Request::GetToplevelDecoration { ref toplevel, .. } = request
            && let Some(top) = state.shell.get_toplevel(toplevel)
        {
            let surface = top.wl_surface();
            let pending = with_states(surface, |data| {
                matches!(
                    data.cached_state
                        .get::<SurfaceAttributes>()
                        .pending()
                        .buffer,
                    Some(BufferAssignment::NewBuffer(_))
                )
            });
            if (pending || buffer::attached(surface))
                && let manager::Request::GetToplevelDecoration { id, .. } = request
            {
                init.init(id, top)
                    .post_error(Error::UnconfiguredBuffer, "toplevel already has a buffer");
                return;
            }
        }
        XdgDecorationState::request(state, client, manager, request, data, display, init);
    }
}

impl Dispatch<Decoration, ToplevelSurface> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        decoration: &Decoration,
        request: decoration::Request,
        top: &ToplevelSurface,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if !top.alive() {
            decoration.post_error(Error::Orphaned, "decoration outlived toplevel");
            return;
        }
        if let decoration::Request::SetMode {
            mode: WEnum::Unknown(_),
        } = request
        {
            decoration.post_error(Error::InvalidMode, "invalid decoration mode");
            return;
        }
        if matches!(request, decoration::Request::Destroy) {
            with_states(top.wl_surface(), |data| {
                data.data_map
                    .get::<AwaitingConfigure>()
                    .unwrap()
                    .0
                    .set(false);
            });
        }
        XdgDecorationState::request(state, client, decoration, request, top, display, init);
    }
}

delegate_global_dispatch!(State: [Manager: XdgDecorationManagerGlobalData] => XdgDecorationState);
