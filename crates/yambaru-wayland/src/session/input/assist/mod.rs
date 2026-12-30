//! One physical base chord approves one uninterrupted, visible XDG owner.
//! Pending exec and active service share that lifetime. A new chord, even
//! for the same application, can never redeem a delayed old socket.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::Lifetime;

use self::controls::Held;
use self::wire::Link;
use super::State;
use crate::native;
use crate::session::keyboard::Request;
use crate::session::shell::top;
use crate::session::{REFRESH, Session, app, server};

mod controls;
mod wire;

const ARM: Duration = Duration::from_secs(10);
const SESSION: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(in crate::session) struct Assistance {
    next: u64,
    grant: Option<Grant>,
}

struct Grant {
    id: u64,
    root: WlSurface,
    source: Lifetime,
    app_id: Arc<str>,
    expires: Instant,
    held: Held,
    phase: Phase,
}

enum Phase {
    Chord(Chord),
    Launch,
    Active(Box<Link>),
}

// The trigger and its modifiers may belong to different keyboards.
// Retain all origin/terminal tokens through the unplug grace interval.
struct Chord {
    command: Arc<[String]>,
    releases: Vec<native::Release>,
    due: Option<Instant>,
}

impl Grant {
    fn deadline(&self) -> Instant {
        self.held
            .deadline()
            .map_or(self.expires, |end| end.min(self.expires))
    }

    fn current(&self, state: &State) -> bool {
        Instant::now() < self.deadline()
            && state.assist_target(&self.app_id) == Some(&self.root)
            && state.presented_window_source() == Some(self.source)
            && match &self.phase {
                Phase::Chord(_) => !state.window_focus_pending(),
                Phase::Launch => state.assist_ready(),
                Phase::Active(link) => state.assist_ready() && link.live(),
            }
    }
}

impl Assistance {
    pub(in crate::session) fn deadline(&self) -> Option<Instant> {
        self.grant.as_ref().map(|grant| grant.deadline())
    }

    pub(in crate::session) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.grant.as_ref().map(|grant| &grant.phase) {
            Some(Phase::Active(link)) => link.poll_ready(cx),
            _ => Poll::Pending,
        }
    }

    pub(super) fn release_deadline(&self) -> Option<Instant> {
        match &self.grant.as_ref()?.phase {
            Phase::Chord(chord) => chord.due,
            _ => None,
        }
    }

    pub(in crate::session) fn armed(&self) -> bool {
        self.grant.is_some()
    }
}

impl Session {
    /// True only for a pending launch or a live supervised helper. The host
    /// checks after processing the current seat, lock and protocol batch.
    pub fn assistance_current(&self, id: u64) -> bool {
        self.state.assistance.grant.as_ref().is_some_and(|grant| {
            grant.id == id && !matches!(grant.phase, Phase::Chord(_)) && grant.current(&self.state)
        })
    }

    /// Preserve the approved offer behind an ordinary first map. Do not
    /// start a child or admit a completed exec until focus is decided.
    pub fn assistance_deferred(&self, id: u64) -> bool {
        self.state
            .assistance
            .grant
            .as_ref()
            .is_some_and(|grant| grant.id == id && matches!(grant.phase, Phase::Launch))
            && self.state.window_focus_pending()
    }

    /// Match the accepting connection, not the app-ID string, against the
    /// supervised X11 bridge before starting a helper for a native app.
    pub fn assistance_recipient(&self, id: u64) -> Option<u32> {
        let grant = self.state.assistance.grant.as_ref()?;
        if grant.id != id || !matches!(grant.phase, Phase::Launch) {
            return None;
        }
        let pid = grant
            .root
            .client()?
            .get_credentials(&self.state.display)
            .ok()?
            .pid;
        (pid > 0).then_some(pid as u32)
    }

    /// The launcher owns the child. A duplicate pidfd ties the private
    /// connection to that exact process even if the socket is inherited.
    pub fn admit_assistance(
        &mut self,
        id: u64,
        socket: UnixStream,
        process: OwnedFd,
    ) -> io::Result<()> {
        let state = &mut self.state;
        let Some(grant) = state.assistance.grant.as_ref() else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        if grant.id != id
            || !matches!(grant.phase, Phase::Launch)
            || state.window_focus_pending()
            || !grant.current(state)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let link = Link::new(socket, process, state.keys.policy.keymap())?;
        if !link.live() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let grant = state.assistance.grant.as_mut().unwrap();
        grant.phase = Phase::Active(Box::new(link));
        grant.expires = Instant::now() + SESSION;
        Ok(())
    }

    /// An old worker may complete after a replacement was already requested.
    pub fn end_assistance(&mut self, id: u64) {
        if self
            .state
            .assistance
            .grant
            .as_ref()
            .is_some_and(|grant| grant.id == id)
        {
            self.state.revoke_assistance();
        }
    }
}

impl State {
    fn assist_target(&self, app_id: &str) -> Option<&WlSurface> {
        if !self.desktop_keys_open()
            || self.ime_active()
            || self.touch_active()
            || !self.keys.releases.is_empty()
        {
            return None;
        }
        let window = self.focused()?;
        let root = top(window).wl_surface();
        if self.transient_window(window)
            || self.private_window(window)
            || !server::is_ordinary(&root.client()?)
            || !app::matches(root, app_id)
            || !self.modal_allows(window)
        {
            return None;
        }
        Some(root)
    }

    fn assist_ready(&self) -> bool {
        let mods = self.keyboard.modifier_state().serialized;
        self.keys.policy.first_held().is_none()
            && mods.depressed == 0
            && mods.latched == 0
            && mods.locked == 0
    }

    pub(in crate::session) fn arm_assistance(&mut self, app_id: Arc<str>, command: Arc<[String]>) {
        if !self.keys.physical_chord() {
            return;
        }
        let Some((root, source)) = self.assist_target(&app_id).zip(self.window_source()) else {
            return;
        };
        let root = root.clone();
        self.assistance.next += 1;
        self.assistance.grant = Some(Grant {
            id: self.assistance.next,
            root,
            source,
            app_id,
            expires: Instant::now() + ARM,
            held: Held::default(),
            phase: Phase::Chord(Chord {
                command,
                releases: Vec::new(),
                due: None,
            }),
        });
    }

    pub(super) fn assist_release(&mut self, source: native::Release, now: Instant) {
        let Some(Grant {
            phase: Phase::Chord(chord),
            ..
        }) = &mut self.assistance.grant
        else {
            return;
        };
        if chord.releases.len() == 16 {
            self.revoke_assistance();
            return;
        }
        chord.releases.push(source);
        if self.keys.policy.first_held().is_none() {
            chord.due = Some(now + REFRESH);
        }
    }

    // Only a drained native seat can settle an approval. A new physical
    // down forces ordinary commands to settle but cancels this consent.
    pub(super) fn settle_assistance(
        &mut self,
        now: Instant,
        live: impl FnMut(native::Release) -> bool,
    ) {
        let Some(grant) = self.assistance.grant.as_ref() else {
            return;
        };
        let Phase::Chord(chord) = &grant.phase else {
            return;
        };
        if chord.due.is_none_or(|due| due > now) {
            return;
        }
        if chord.releases.iter().copied().all(live)
            && self.assist_ready()
            && grant.current(self)
            && self.keys.request(Request::Assist {
                id: grant.id,
                command: chord.command.clone(),
            })
        {
            self.assistance.grant.as_mut().unwrap().phase = Phase::Launch;
        } else {
            self.revoke_assistance();
        }
    }

    pub(in crate::session) fn revoke_assistance(&mut self) {
        if let Some(mut grant) = self.assistance.grant.take() {
            grant.held.release(self.time());
        }
    }

    pub(in crate::session) fn retire_assistance(&mut self, root: &WlSurface) {
        if self
            .assistance
            .grant
            .as_ref()
            .is_some_and(|grant| grant.root == *root)
        {
            self.revoke_assistance();
        }
    }

    pub(in crate::session) fn assist_identity_changed(&mut self, root: &WlSurface) {
        if self
            .assistance
            .grant
            .as_ref()
            .is_some_and(|grant| grant.root == *root && !app::matches(root, &grant.app_id))
        {
            self.revoke_assistance();
        }
    }

    // A privileged peer runs last. Never service it in front of a queued
    // physical takeover, an expiring lock, or an unconfirmed focus switch.
    pub(in crate::session) fn dispatch_assistance(&mut self, drained: bool) {
        let Some(grant) = self.assistance.grant.as_ref() else {
            return;
        };
        if !grant.current(self) {
            self.revoke_assistance();
            return;
        }
        if !drained {
            return;
        }
        let Phase::Active(link) = &mut self.assistance.grant.as_mut().unwrap().phase else {
            return;
        };
        if !link.dispatch() {
            self.revoke_assistance();
            return;
        }
        // A first map may disappear before ever taking focus. Service the
        // bounded transport and its deadlines, but do not deliver into an
        // undecided placement. A confirmed leave drops the queue entirely.
        if self.window_focus_pending() {
            return;
        }
        while let Some(grant) = self.assistance.grant.as_mut() {
            let Phase::Active(link) = &mut grant.phase else {
                break;
            };
            let Some(input) = link.next() else { break };
            if !self.deliver_assisted(input) {
                self.revoke_assistance();
                break;
            }
        }
    }
}
