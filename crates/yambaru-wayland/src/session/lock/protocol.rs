//! Dispatch directly: the unlock callback must identify the exact resource,
//! and a rejected unlock must never run the compositor's unlock transition.

use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1 as manager;
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::{Error, Request};
use wayland_server::backend::ClientId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use super::{Grant, Manager, Phase, SessionLock, State, server};

impl GlobalDispatch<Manager, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_locker(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::Lock { id } = request {
            let resource = init.init(id, ());
            // A bound manager can outlive both its global visibility and its
            // grant. Do not let it compete with a replacement or lock again.
            if let Phase::Admitted(peer) = &mut state.lock.phase
                && peer.client == *client
                && server::is_locker(client)
                && peer.grant.is_none()
            {
                peer.grant = Some(Grant {
                    resource,
                    confirmed: false,
                });
            } else {
                resource.finished();
            }
        }
    }
}

impl Dispatch<SessionLock, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        lock: &SessionLock,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let owner = state
            .lock
            .grant()
            .filter(|grant| grant.resource == *lock && server::is_locker(client));
        match request {
            Request::GetLockSurface {
                id,
                surface,
                output,
            } => {
                // Requests in flight for a finished lock still allocate IDs,
                // but never acquire a role in the active generation.
                let role = init.init(id, ());
                if owner.is_some() {
                    state.add_lock_surface(lock, role, surface, output);
                }
            }
            Request::Destroy => {
                if owner.is_some_and(|grant| grant.confirmed) {
                    lock.post_error(Error::InvalidDestroy, "cannot destroy an acknowledged lock");
                }
            }
            Request::UnlockAndDestroy => {
                if !owner.is_some_and(|grant| grant.confirmed) {
                    lock.post_error(Error::InvalidUnlock, "lock was not acknowledged");
                    return;
                }
                state.lock.transition(Phase::Restoring);
                state.dirty = true;
                state.sync_lock_focus();
            }
            _ => unreachable!("only version 1 is advertised"),
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, lock: &SessionLock, _: &()) {
        if state
            .lock
            .grant()
            .is_some_and(|grant| grant.resource == *lock)
        {
            state.orphan();
        }
    }
}
