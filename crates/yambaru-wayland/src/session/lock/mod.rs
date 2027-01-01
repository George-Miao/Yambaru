//! Admission, opaque presentation and the lock client's acknowledgement are
//! separate transitions. Only an acknowledged owner can request desktop paint;
//! even then, normal input and capture await a fresh presentation on every
//! head.

mod input;
mod protocol;
mod render;
mod surface;

#[cfg(test)]
mod tests;

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use smithay::output::Output;
use smithay::utils::{Logical, Size};
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_manager_v1::ExtSessionLockManagerV1 as Manager;
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1 as LockSurface;
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1 as SessionLock;
use wayland_server::backend::DisconnectReason;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, DisplayHandle, Resource};

use self::surface::Surface;
use super::{NativeOutput, Session, State, buffer, server};

type Extent = Size<i32, Logical>;

#[derive(Default)]
pub(super) struct Lock {
    input: input::Input,
    phase: Phase,
    // The first generation of this uninterrupted protective interval. Frame
    // generations can advance independently on admission, loss and hotplug.
    interval: u64,
    generation: u64,
    screens: Vec<Screen>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Open,

    // No peer yet, or the previous one failed. Both require the same cover.
    Orphaned,

    Admitted(Peer),
    Restoring,
}

struct Peer {
    client: Client,
    grant: Option<Grant>,
}

struct Grant {
    resource: SessionLock,
    confirmed: bool,
}

struct Screen {
    id: usize,
    output: Output,
    size: Extent,
    scale: f64,
    generation: u64,
    presented: bool,
    surface: Option<Surface>,
}

// Carried alongside, not instead of, the renderer's exact frame/flip identity.
// A plan made before a lock, replacement, replug or unlock cannot cross it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Frame {
    head: usize,
    generation: u64,
    covering: bool,
}

impl Frame {
    pub(super) fn covering(self) -> bool {
        self.covering
    }
}

impl Screen {
    fn withdraw(&mut self) {
        if let Some(mut role) = self.surface.take() {
            role.show(&self.output, false);
            if role.surface.is_alive() {
                buffer::discard_tree(&role.surface);
            }
        }
    }
}

impl Lock {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        // Register before accepting clients. The system backend may announce
        // dynamically created globals to already bound registries before its
        // visibility filter knows about the new global.
        display.create_global::<State, Manager, _>(1, ());
        Self::default()
    }

    fn covering(&self) -> bool {
        matches!(self.phase, Phase::Orphaned | Phase::Admitted(_))
    }

    fn interval(&self) -> Option<u64> {
        self.covering().then_some(self.interval)
    }

    fn grant(&self) -> Option<&Grant> {
        let Phase::Admitted(peer) = &self.phase else {
            return None;
        };
        peer.grant.as_ref()
    }

    fn transition(&mut self, phase: Phase) {
        // A wake can leave no logical focus to detach at this handoff.
        self.input.end_wake();
        if let Phase::Admitted(peer) = &self.phase {
            server::revoke_locker(&peer.client);
        }
        self.generation += 1;
        if matches!(phase, Phase::Orphaned) && !self.covering() {
            self.interval = self.generation;
        }
        for screen in &mut self.screens {
            screen.withdraw();
            screen.generation = self.generation;
            screen.presented = false;
        }
        if matches!(phase, Phase::Open) {
            self.screens.clear();
        }
        self.phase = phase;
    }

    fn retain_outputs(&mut self, connected: impl Fn(usize, &Output) -> bool) {
        self.screens.retain_mut(|screen| {
            let keep = connected(screen.id, &screen.output);
            if !keep {
                screen.withdraw();
            }
            keep
        });
    }

    fn map(&mut self, id: usize, output: &Output, size: Extent) -> bool {
        let scale = output.current_scale().fractional_scale();
        if let Some(screen) = self.screens.iter_mut().find(|screen| screen.id == id) {
            if screen.size == size && screen.scale == scale {
                return false;
            }
            self.generation += 1;
            screen.generation = self.generation;
            screen.presented = false;
            screen.size = size;
            screen.scale = scale;
            if let Some(role) = &mut screen.surface {
                role.show(output, false);
                role.configure(output, size);
            }
        } else {
            self.generation += 1;
            self.screens.push(Screen {
                id,
                output: output.clone(),
                size,
                scale,
                generation: self.generation,
                presented: false,
                surface: None,
            });
        }
        true
    }

    fn frame(&self, head: usize) -> Frame {
        let generation = self
            .screens
            .iter()
            .find(|screen| screen.id == head)
            .map_or(self.generation, |screen| screen.generation);
        Frame {
            head,
            generation,
            covering: self.covering(),
        }
    }

    fn presented(&mut self, frame: Frame, drawn: Option<&WlSurface>) {
        let Some(screen) = self
            .screens
            .iter_mut()
            .find(|screen| screen.id == frame.head && screen.generation == frame.generation)
        else {
            return;
        };
        screen.presented = true;
        if let Some(role) = &mut screen.surface {
            role.show(&screen.output, drawn == Some(&role.surface));
        }
    }

    fn complete(&self) -> bool {
        !self.screens.is_empty() && self.screens.iter().all(|screen| screen.presented)
    }

    // Both lists follow connection order. A parked connector can retain an
    // earlier frame number even when verification or rollback has failed.
    fn scanouts<'a>(&self, mut outputs: impl Iterator<Item = NativeOutput<'a>>) -> bool {
        self.screens.iter().all(|screen| {
            outputs.next().is_some_and(|output| {
                output.generation == screen.id as u64
                    && output.presented_frame.is_some()
                    && output.signal.settled
            })
        }) && outputs.next().is_none()
    }
}

impl Session {
    /// Revoke desktop access before asking the trusted launcher to start a
    /// locker. Returns whether a private connection is needed.
    pub fn request_lock(&mut self) -> bool {
        self.state.request_lock()
    }

    /// Desktop input and capture remain restricted until the authenticated
    /// unlock has been followed by a fresh desktop frame on every output.
    pub fn locked(&self) -> bool {
        self.state.locked()
    }

    /// Match an accepted request to the same uninterrupted protection, even
    /// across locker replacement. Authenticated unlock ends this interval
    /// immediately, before desktop redraw can finish.
    pub fn lock_interval(&self) -> Option<u64> {
        self.state.lock.interval()
    }

    /// After dispatch, the active seat has presented an opaque cover (black
    /// fallback or private UI) on every current output. This is not proof of
    /// authentication or UI readiness. Asynchronous waiters must also match
    /// the [`Self::lock_interval`] observed at request time.
    pub fn lock_covered(&self) -> bool {
        let lock = &self.state.lock;
        // A mirror-only seat still has physical scanouts to cover, but it
        // has no interactive desktop and cannot grant locker focus.
        (self.state.keyboard_active || self.state.heads.is_empty())
            && lock.covering()
            && lock.complete()
            && self
                .native_status()
                .is_none_or(|native| native.active && lock.scanouts(native.outputs()))
    }

    /// Identifies the current desktop access interval for asynchronous exports.
    /// Require an unlocked session both at capture and at publication, with
    /// the same revision: a complete lock/unlock can occur during encoding.
    pub fn lock_revision(&self) -> u64 {
        self.state.lock.generation
    }

    /// After dispatch, a confirmed private UI has keyboard focus on an active
    /// seat and every connected head has presented this lock's cover.
    pub fn locker_ready(&self) -> bool {
        self.state.keyboard_active
            && !self.native.as_ref().is_some_and(|n| n.sleeping())
            && self.state.lock_focus().is_some_and(|surface| {
                self.state.keyboard.current_focus().as_ref() == Some(surface)
            })
    }

    /// The supervisor may replace a disconnected locker without ever
    /// restoring the ordinary desktop. It owns retry timing and child reaping.
    pub fn needs_locker(&self) -> bool {
        matches!(self.state.lock.phase, Phase::Orphaned)
    }

    /// Revoke the sole admitted child after dispatching its last protocol
    /// requests and before launching a successor. An inherited socket held by
    /// a helper must not preserve the child's authority after it exits.
    pub fn locker_exited(&mut self) {
        if let Phase::Admitted(peer) = &self.state.lock.phase {
            let id = peer.client.id();
            self.state.orphan();
            self.state
                .display
                .backend_handle()
                .kill_client(id, DisconnectReason::ConnectionClosed);
        }
    }

    /// Admit only the server end of a fresh socketpair made by the trusted
    /// launcher for this lock. No peer on the public listener has this role.
    /// Failure leaves protection in place, even before the first admission.
    pub fn admit_locker(&mut self, stream: UnixStream) -> io::Result<()> {
        if self.state.workspaces.is_none() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if !self.request_lock() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a private locker socketpair",
            ));
        }
        let client = self
            .state
            .display
            .insert_client(stream, Arc::new(server::Client::locker()))?;
        self.state.lock.transition(Phase::Admitted(Peer {
            client,
            grant: None,
        }));
        self.state.dirty = true;
        Ok(())
    }
}

impl State {
    pub(super) fn request_lock(&mut self) -> bool {
        if self.workspaces.is_none() {
            return false;
        }
        self.reap_locker();
        if !self.covering() {
            self.lock.transition(Phase::Orphaned);
            self.invalidate_mirrors();
            self.lock_outputs();
            self.dirty = true;
            self.enter_lock();
        }
        matches!(self.lock.phase, Phase::Orphaned)
    }

    pub(super) fn locked(&self) -> bool {
        !matches!(self.lock.phase, Phase::Open)
    }

    pub(super) fn covering(&self) -> bool {
        self.lock.covering()
    }

    fn orphan(&mut self) {
        self.lock.transition(Phase::Orphaned);
        self.dirty = true;
        self.sync_lock_focus();
    }

    // A child can die without ever binding the global, so a lock resource's
    // destructor alone cannot release the reservation.
    fn reap_locker(&mut self) {
        if let Phase::Admitted(peer) = &self.lock.phase
            && self
                .display
                .backend_handle()
                .get_client_data(peer.client.id())
                .is_err()
        {
            self.orphan();
        }
    }

    pub(super) fn lock_outputs(&mut self) {
        if !self.locked() {
            return;
        }
        let focused = self.lock_focus().is_some();
        self.lock.retain_outputs(|id, output| {
            self.heads
                .iter()
                .any(|head| head.id == id && &head.output == output)
                || self
                    .mirrors
                    .outputs()
                    .any(|(key, target)| key == id && target == output)
        });
        for head in &self.heads {
            let bounds = self
                .space
                .output_geometry(&head.output)
                .expect("mapped lock output");
            self.dirty |= self.lock.map(head.id, &head.output, bounds.size);
        }
        if !self.mirrors.is_empty() {
            // There is no wl_output to give to a locker. Count this panel's
            // own black flip instead. Native generations are allocated in
            // connection order, including mirrors interleaved with heads.
            for (id, output) in self.mirrors.outputs() {
                let size = super::render::upright_mode(output)
                    .expect("mirror timing")
                    .size;
                self.dirty |= self.lock.map(id, output, (size.w, size.h).into());
            }
            self.lock.screens.sort_unstable_by_key(|screen| screen.id);
        }
        if focused {
            self.sync_lock_focus();
        }
    }

    // Retain the role and buffer, but require a fresh flip to grant focus
    // or finish unlocking after standby or a change of signal encoding.
    pub(super) fn invalidate_lock_output(&mut self, id: usize) {
        self.dirty = true;
        if let Some(screen) = self.lock.screens.iter_mut().find(|screen| screen.id == id) {
            self.lock.generation += 1;
            screen.generation = self.lock.generation;
            screen.presented = false;
            if let Some(role) = &mut screen.surface {
                role.show(&screen.output, false);
            }
            self.sync_lock_focus();
        }
    }

    pub(super) fn lock_frame(&self, id: usize) -> Frame {
        self.lock.frame(id)
    }

    pub(super) fn lock_surface(&self, id: usize) -> Option<&WlSurface> {
        if !self.lock.grant()?.confirmed {
            return None;
        }
        let screen = self.lock.screens.iter().find(|screen| screen.id == id)?;
        let role = screen.surface.as_ref()?;
        role.drawable(screen.size).then_some(&role.surface)
    }

    pub(super) fn lock_presented(&mut self, frame: Frame, drawn: Option<&WlSurface>) {
        self.lock.presented(frame, drawn);
    }

    pub(super) fn lock_focus(&self) -> Option<&WlSurface> {
        if self.waking_keyboard() || !self.lock.grant()?.confirmed || !self.lock.complete() {
            return None;
        }
        self.lock.screens.iter().find_map(|screen| {
            let role = screen.surface.as_ref()?;
            (role.shown && role.live()).then_some(&role.surface)
        })
    }

    // Resolve the whole topology batch, never an intermediate survivor after
    // one connector disappears but before its replacement has been mapped.
    pub(super) fn sync_lock(&mut self) {
        if !self.locked() {
            return;
        }
        self.reap_locker();
        if !self.heads.is_empty() && self.lock.complete() {
            match &mut self.lock.phase {
                Phase::Admitted(Peer {
                    grant: Some(grant), ..
                }) if !grant.confirmed && grant.resource.is_alive() => {
                    grant.resource.locked();
                    grant.confirmed = true;
                    // A client can submit its first buffer before locked.
                    self.dirty |= self
                        .lock
                        .screens
                        .iter()
                        .any(|screen| screen.surface.is_some());
                }
                Phase::Restoring => {
                    self.lock.transition(Phase::Open);
                    self.invalidate_mirrors();
                    self.leave_lock();
                    return;
                }
                _ => {}
            }
        }
        self.sync_lock_focus();
    }
}
