use std::collections::VecDeque;

use smithay::backend::renderer::buffer_dimensions;
use smithay::output::Output;
use smithay::utils::{Buffer, SERIAL_COUNTER, Size, Transform};
use smithay::wayland::compositor::{
    BufferAssignment, SurfaceAttributes, give_role, send_surface_state, with_states,
};
use smithay::wayland::fractional_scale::with_fractional_scale;
use smithay::wayland::viewporter::ViewportCachedState;
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1::{
    Error, Request,
};
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::Error as LockError;
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};

use super::{Extent, LockSurface, SessionLock, State, buffer};

pub(super) struct Surface {
    role: LockSurface,
    pub(super) surface: WlSurface,
    pub(super) shown: bool,
    configures: Configures,
}

#[derive(Default)]
pub(super) struct Configures {
    pending: VecDeque<(u32, Extent)>,
    acknowledged: Option<Extent>,
    buffer: Option<Size<i32, Buffer>>,
}

impl Configures {
    pub(super) fn send(&mut self, serial: u32, size: Extent) {
        self.pending.push_back((serial, size));
    }

    pub(super) fn ack(&mut self, serial: u32) -> Result<(), Error> {
        // Only this role's own emitted serials count. Queue order handles
        // wraparound and consumes all older outstanding configures at once.
        let index = self
            .pending
            .iter()
            .position(|(sent, _)| *sent == serial)
            .ok_or(Error::InvalidSerial)?;
        self.acknowledged = Some(self.pending[index].1);
        self.pending.drain(..=index);
        Ok(())
    }

    pub(super) fn commit(
        &mut self,
        buffer: Option<Size<i32, Buffer>>,
        scale: i32,
        transform: Transform,
        viewport: Option<Extent>,
    ) -> Result<(), Error> {
        let expected = self.acknowledged.ok_or(Error::CommitBeforeFirstAck)?;
        let size = buffer.ok_or(Error::NullBuffer)?;
        if size.w % scale != 0
            || size.h % scale != 0
            || viewport.unwrap_or_else(|| size.to_logical(scale, transform)) != expected
        {
            return Err(Error::DimensionsMismatch);
        }
        self.buffer = Some(size);
        Ok(())
    }
}

impl Surface {
    pub(super) fn live(&self) -> bool {
        self.role.is_alive() && self.surface.is_alive()
    }

    pub(super) fn drawable(&self, size: Extent) -> bool {
        self.live()
            && with_states(&self.surface, |data| {
                buffer::view(data).is_some_and(|view| view.dst == size)
            })
    }

    pub(super) fn show(&mut self, output: &Output, shown: bool) {
        let shown = shown && self.live();
        if self.shown != shown {
            self.shown = shown;
            if shown {
                output.enter(&self.surface);
            } else {
                output.leave(&self.surface);
            }
        }
    }

    pub(super) fn configure(&mut self, output: &Output, size: Extent) {
        let scale = output.current_scale();
        with_states(&self.surface, |data| {
            send_surface_state(
                &self.surface,
                data,
                scale.integer_scale(),
                Transform::Normal,
            );
            with_fractional_scale(data, |state| {
                state.set_preferred_scale(scale.fractional_scale())
            });
        });
        let serial = SERIAL_COUNTER.next_serial().into();
        self.configures.send(serial, size);
        self.role.configure(serial, size.w as u32, size.h as u32);
    }
}

impl State {
    pub(super) fn add_lock_surface(
        &mut self,
        lock: &SessionLock,
        role: LockSurface,
        surface: WlSurface,
        output: WlOutput,
    ) {
        if give_role(&surface, "ext_session_lock_surface_v1").is_err() {
            lock.post_error(LockError::Role, "surface already has a role");
            return;
        }
        let attached = with_states(&surface, |data| {
            let mut attrs = data.cached_state.get::<SurfaceAttributes>();
            matches!(attrs.pending().buffer, Some(BufferAssignment::NewBuffer(_)))
                || matches!(attrs.current().buffer, Some(BufferAssignment::NewBuffer(_)))
        });
        if attached || buffer::attached(&surface) {
            lock.post_error(
                LockError::AlreadyConstructed,
                "surface already has a buffer",
            );
            return;
        }
        // Multiple wl_output bindings alias the same head. A removed global
        // can race a client request; leave that role inert, never retarget it.
        let Some(screen) = self
            .lock
            .screens
            .iter_mut()
            .find(|screen| screen.output.owns(&output))
        else {
            return;
        };
        if screen.surface.is_some() {
            lock.post_error(
                LockError::DuplicateOutput,
                "output already has a lock surface",
            );
            return;
        }
        let mut surface = Surface {
            role,
            surface,
            shown: false,
            configures: Configures::default(),
        };
        surface.configure(&screen.output, screen.size);
        screen.surface = Some(surface);
    }

    // Run before staging: the GPU buffer owner consumes the attachment before
    // Smithay's pre-commit hook. Metadata-only commits must revalidate the
    // dimensions of the previous attachment, even while its fence is pending.
    pub(in crate::session) fn lock_commit(&mut self, surface: &WlSurface) -> bool {
        let Some(role) = self
            .lock
            .screens
            .iter_mut()
            .filter_map(|screen| screen.surface.as_mut())
            .find(|role| role.surface == *surface)
        else {
            return true;
        };
        let result = with_states(surface, |data| {
            let mut attrs = data.cached_state.get::<SurfaceAttributes>();
            let attrs = attrs.pending();
            let buffer = match &attrs.buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => buffer_dimensions(buffer),
                Some(BufferAssignment::Removed) => None,
                None => role.configures.buffer,
            };
            let viewport = data
                .cached_state
                .get::<ViewportCachedState>()
                .pending()
                .size();
            role.configures.commit(
                buffer,
                attrs.buffer_scale,
                attrs.buffer_transform.into(),
                viewport,
            )
        });
        if let Err(error) = result {
            role.role.post_error(error, "invalid lock surface commit");
            return false;
        }
        true
    }

    fn withdraw_lock_surface(&mut self, matches: impl Fn(&Surface) -> bool) {
        if let Some(screen) = self
            .lock
            .screens
            .iter_mut()
            .find(|screen| screen.surface.as_ref().is_some_and(&matches))
        {
            screen.withdraw();
            self.lock.generation += 1;
            screen.generation = self.lock.generation;
            screen.presented = false;
            self.dirty = true;
            self.sync_lock_focus();
        }
    }

    pub(in crate::session) fn lock_destroyed(&mut self, surface: &WlSurface) {
        self.withdraw_lock_surface(|role| role.surface == *surface);
    }
}

impl Dispatch<LockSurface, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        role: &LockSurface,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let Request::AckConfigure { serial } = request
            && let Some(surface) = state
                .lock
                .screens
                .iter_mut()
                .filter_map(|screen| screen.surface.as_mut())
                .find(|surface| surface.role == *role)
            && let Err(error) = surface.configures.ack(serial)
        {
            role.post_error(error, "unknown or consumed lock configure serial");
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, role: &LockSurface, _: &()) {
        state.withdraw_lock_surface(|surface| surface.role == *role);
    }
}
