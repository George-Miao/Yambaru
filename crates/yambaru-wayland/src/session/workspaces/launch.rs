//! Direct launches are identified by the first independent root on one
//! ordinary Wayland socket. Neither an app ID nor a PID can claim a launch.

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use wayland_server::backend::{ClientId, DisconnectReason, WeakHandle};
use wayland_server::{Client, Resource};
use yambaru_core::control::Lifetime;
use yambaru_core::{OutputId, WindowId, WorkspaceId};

use super::{Session, State, key};
use crate::session::keyboard::Request;
use crate::session::shell::top;
use crate::session::{app, server};

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Launches(Vec<Launch>);

pub(super) enum Destination {
    Scratchpad(Arc<str>),
    Terminal { from: Lifetime, app_id: Arc<str> },
    // A started peer may still open its own ordinary window, but focus
    // moving away irrevocably released the right to occupy a slot.
    Independent,
}

struct Launch {
    destination: Destination,
    origin: Origin,
    until: Instant,
    phase: Phase,
}

#[derive(Clone, Copy)]
pub(super) struct Origin {
    pub output: OutputId,
    pub workspace: WorkspaceId,
    pub revision: u64,
}

enum Phase {
    Queued,
    Starting(Client),
    // The first mapped surface can precede membership, e.g. under lock
    // or while no heads are connected. It no longer has a startup timeout.
    Mapped {
        root: Option<u64>,
        peer: ClientId,
        focus: bool,
    },
}

impl Destination {
    fn terminal(&self) -> Option<WindowId> {
        match self {
            Self::Scratchpad(_) | Self::Independent => None,
            Self::Terminal { from, .. } => Some(from.target().placement.window),
        }
    }

    fn current(&self, state: &State) -> bool {
        match self {
            Self::Independent => false,
            Self::Scratchpad(_) => state.keys.can_recover_scratchpad(),
            Self::Terminal { from, app_id } => state.terminal_source(app_id) == Some(*from),
        }
    }
}

impl Launches {
    pub(super) fn targets(&self) -> impl Iterator<Item = &Destination> {
        self.0.iter().map(|launch| &launch.destination)
    }

    pub(super) fn queue(&mut self, destination: Destination, origin: Origin) {
        self.0.push(Launch {
            destination,
            origin,
            until: Instant::now() + TIMEOUT,
            phase: Phase::Queued,
        });
    }

    pub(super) fn pending(&self, client: &Client) -> Option<usize> {
        self.0
            .iter()
            .position(|launch| matches!(&launch.phase, Phase::Starting(peer) if peer == client))
    }

    // A second root mapped in the same dispatch is not a second launch.
    // In particular it must not supersede the first root's pending focus.
    pub(super) fn claimed(&self, client: &Client) -> bool {
        self.0.iter().any(
            |launch| matches!(&launch.phase, Phase::Mapped { peer, .. } if *peer == client.id()),
        )
    }

    // Keep the connection claimed until every sibling in the same batch
    // has joined. Registration order is not first-buffer order.
    pub(super) fn arrival(&self, key: u64) -> Option<(&Destination, Option<Origin>)> {
        self.0.iter().find_map(|launch| match launch.phase {
            Phase::Mapped {
                root: Some(root),
                focus,
                ..
            } if root == key => Some((&launch.destination, focus.then_some(launch.origin))),
            _ => None,
        })
    }

    pub(super) fn unmap(&mut self, key: u64) {
        for launch in &mut self.0 {
            if let Phase::Mapped { root, .. } = &mut launch.phase
                && *root == Some(key)
            {
                // A new commit of the same role is not the claimed map. Keep
                // siblings in this dispatch from inheriting its focus.
                *root = None;
                break;
            }
        }
    }

    pub(super) fn retire_maps(&mut self, finished: impl Fn(u64) -> bool) {
        self.0.retain(|launch| match launch.phase {
            Phase::Mapped { root, .. } => root.is_some_and(|key| !finished(key)),
            Phase::Queued | Phase::Starting(_) => true,
        });
    }
}

// The process guard never holds a descriptor open. A helper that inherited
// a copy cannot leave the original command's last buffer covering a terminal.
struct Command {
    backend: WeakHandle,
    peer: ClientId,
}

impl Drop for Command {
    fn drop(&mut self) {
        if let Some(backend) = self.backend.upgrade() {
            backend.kill_client(self.peer.clone(), DisconnectReason::ConnectionClosed);
        }
    }
}

type Opening<T> = io::Result<Option<(UnixStream, T)>>;

impl Session {
    /// Drain the queued press for this terminal. Keep the guard until the
    /// direct program exits; after dropping it wake the dispatch loop.
    pub fn open_terminal_child(&mut self, window: WindowId) -> Opening<impl Drop + Send + use<>> {
        Ok(self
            .open_direct(|dest| dest.terminal() == Some(window))?
            .map(|(socket, peer)| {
                let backend = self.state.display.backend_handle().downgrade();
                (socket, Command { backend, peer })
            }))
    }

    pub(super) fn open_direct(
        &mut self,
        accepts: impl Fn(&Destination) -> bool,
    ) -> Opening<ClientId> {
        let Some(lab) = &self.state.workspaces else {
            return Ok(None);
        };
        let Some(index) = lab.launches.0.iter().position(|launch| {
            matches!(&launch.phase, Phase::Queued) && accepts(&launch.destination)
        }) else {
            return Ok(None);
        };
        let launch = &lab.launches.0[index];
        let ready = (launch.destination.terminal().is_some()
            || launch.origin.revision == lab.focus_revision)
            && launch.until > Instant::now()
            && self.state.shell_ready()
            && launch.destination.current(&self.state);
        let launches = &mut self.state.workspaces.as_mut().unwrap().launches.0;
        if !ready {
            launches.swap_remove(index);
            return Ok(None);
        }
        let result = UnixStream::pair().and_then(|(server, peer)| {
            // Default data: an ordinary desktop client, no shell, clipboard,
            // input method, locker or capture privileges.
            let client = self
                .state
                .display
                .insert_client(server, Arc::new(server::Client::default()))?;
            let id = client.id();
            launches[index].phase = Phase::Starting(client);
            Ok(Some((peer, id)))
        });
        if result.is_err() {
            launches.swap_remove(index);
        }
        result
    }
}

impl State {
    // A press on the same keyboard surface can change focus_revision.
    // Revoke only on a real keyboard transfer, source change, or reset.
    pub(in crate::session) fn release_terminal_launches(&mut self) {
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        if lab.launches.0.is_empty() {
            return;
        }
        lab.launches.0.retain_mut(|launch| {
            if launch.destination.terminal().is_some() {
                if matches!(launch.phase, Phase::Queued) {
                    return false;
                }
                launch.destination = Destination::Independent;
            }
            true
        });
        self.keys.cancel_terminal_requests();
    }

    pub(in crate::session) fn cancel_direct_requests(&mut self) {
        self.release_terminal_launches();
        if let Some(lab) = &mut self.workspaces {
            lab.launches
                .0
                .retain(|launch| !matches!(launch.phase, Phase::Queued));
        }
    }

    fn terminal_source(&self, app_id: &str) -> Option<Lifetime> {
        let window = self.focused()?;
        let role = top(window);
        if role.parent().is_some() {
            return None;
        }
        let surface = role.wl_surface();
        let from = self.shortcut_source()?;
        (server::is_ordinary(&surface.client()?)
            && app::matches(surface, app_id)
            && self.workspaces.as_ref()?.scene.can_replace_terminal(from))
        .then_some(from)
    }

    pub(super) fn launch_terminal_child(&mut self, app_id: Arc<str>, command: Arc<[String]>) {
        if !self.shell_ready() {
            return;
        }
        let Some(from) = self.terminal_source(&app_id) else {
            return;
        };
        let target = from.target();
        let window = target.placement.window;
        let lab = self.workspaces.as_mut().unwrap();
        if lab
            .launches
            .targets()
            .any(|dest| dest.terminal() == Some(window))
            || !self
                .keys
                .request(Request::ReplaceTerminal { window, command })
        {
            return;
        }
        lab.launches.queue(
            Destination::Terminal { from, app_id },
            Origin {
                output: target.output,
                workspace: target.placement.workspace,
                revision: lab.focus_revision,
            },
        );
    }

    pub(super) fn claim_direct_launch(&mut self, window: &Window, may_focus: bool) -> bool {
        let top = top(window);
        let lab = self.workspaces.as_ref().unwrap();
        if lab.launches.0.is_empty() || top.parent().is_some() {
            return false;
        }
        let Some(peer) = top.wl_surface().client() else {
            return false;
        };
        let Some(index) = lab.launches.pending(&peer) else {
            return false;
        };
        let destination = &lab.launches.0[index].destination;
        let terminal = destination.terminal().is_some();
        let focus = (may_focus || terminal) && self.shell_ready() && destination.current(self);
        let lab = self.workspaces.as_mut().unwrap();
        let launch = &mut lab.launches.0[index];
        if launch.until > Instant::now() {
            if terminal {
                launch.origin.revision = lab.focus_revision;
            }
            launch.phase = Phase::Mapped {
                root: Some(key(window)),
                peer: peer.id(),
                focus,
            };
        }
        // Do not let the ordinary first-map path focus a late client, or
        // run a workspace-creation rule for a window that has not arrived.
        true
    }

    pub(in crate::session) fn direct_launch_deadline(&self) -> Option<Instant> {
        self.workspaces
            .as_ref()?
            .launches
            .0
            .iter()
            .filter(|launch| !matches!(launch.phase, Phase::Mapped { .. }))
            .map(|launch| launch.until)
            .min()
    }

    pub(in crate::session) fn retire_direct_launches(&mut self, clock: impl FnOnce() -> Instant) {
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        if lab.launches.0.is_empty() {
            return;
        }
        let now = clock();
        let backend = self.display.backend_handle();
        lab.launches.0.retain(|launch| {
            match &launch.phase {
                Phase::Mapped { .. } => return true,
                Phase::Starting(client) if backend.get_client_data(client.id()).is_err() => {
                    return false;
                }
                _ if launch.until > now => return true,
                Phase::Starting(client) => {
                    backend.kill_client(client.id(), DisconnectReason::ConnectionClosed);
                }
                Phase::Queued => {}
            }
            eprintln!("yambaru: direct launch timed out");
            false
        });
    }
}
