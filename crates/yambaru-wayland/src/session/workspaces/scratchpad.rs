//! A name belongs to one direct Wayland connection until its first root
//! maps. Neither an application ID nor the process that owns a public
//! connection is evidence that a window came from this shortcut.

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::desktop::Window;
use wayland_server::backend::DisconnectReason;
use wayland_server::{Client, Resource};
use yambaru_core::{OutputId, WorkspaceId};

use super::{Session, State, key};
use crate::session::keyboard::Request;
use crate::session::server;
use crate::session::shell::top;

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Launches(Vec<Launch>);

struct Launch {
    name: Arc<str>,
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
    Mapped { root: u64, focus: bool },
}

impl Launches {
    pub(super) fn pending(&self, client: &Client) -> Option<usize> {
        self.0
            .iter()
            .position(|launch| matches!(&launch.phase, Phase::Starting(peer) if peer == client))
    }

    /// Also consumed on close or reparent, never inherited by a later map.
    pub(super) fn take(&mut self, key: u64) -> Option<(Arc<str>, Option<Origin>)> {
        let index = self
            .0
            .iter()
            .position(|launch| matches!(launch.phase, Phase::Mapped { root, .. } if root == key))?;
        let launch = self.0.swap_remove(index);
        let focus = matches!(launch.phase, Phase::Mapped { focus: true, .. });
        Some((launch.name, focus.then_some(launch.origin)))
    }
}

impl Session {
    /// Pending launches need the same recovery shortcuts as mapped pads:
    /// their first buffer may arrive after a keymap replacement.
    pub fn has_scratchpads(&self) -> bool {
        self.state
            .workspaces
            .as_ref()
            .is_some_and(|lab| !lab.launches.0.is_empty() || lab.scene.desktop().has_scratchpads())
    }

    /// Consume a queued desktop request once. A stale request never starts
    /// a process after lock or a change of keyboard ownership. Dropping the
    /// returned endpoint before exec releases the name through ordinary EOF.
    pub fn open_scratchpad(&mut self, name: &str) -> io::Result<Option<UnixStream>> {
        let ready = self.state.shell_ready() && self.state.keys.can_recover_scratchpad();
        let Some(lab) = &mut self.state.workspaces else {
            return Ok(None);
        };
        let launches = &mut lab.launches.0;
        let Some(index) = launches.iter().position(|launch| {
            launch.name.as_ref() == name && matches!(launch.phase, Phase::Queued)
        }) else {
            return Ok(None);
        };
        let launch = &mut launches[index];
        if !ready || launch.origin.revision != lab.focus_revision || launch.until <= Instant::now()
        {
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
            launch.phase = Phase::Starting(client);
            Ok(Some(peer))
        });
        if result.is_err() {
            launches.swap_remove(index);
        }
        result
    }
}

impl State {
    pub(super) fn launch_scratchpad(
        &mut self,
        name: Arc<str>,
        command: Arc<[String]>,
        output: OutputId,
        workspace: WorkspaceId,
    ) {
        let lab = self.workspaces.as_mut().expect("desktop shortcut");
        if !self.keys.can_recover_scratchpad()
            || lab.launches.0.iter().any(|launch| launch.name == name)
            || !self.keys.request(Request::Scratchpad {
                name: name.clone(),
                command,
            })
        {
            return;
        }
        lab.launches.0.push(Launch {
            name,
            origin: Origin {
                output,
                workspace,
                revision: lab.focus_revision,
            },
            until: Instant::now() + TIMEOUT,
            phase: Phase::Queued,
        });
    }

    pub(super) fn claim_scratchpad(&mut self, window: &Window, may_focus: bool) -> bool {
        let top = top(window);
        let lab = self.workspaces.as_ref().unwrap();
        if lab.launches.0.is_empty() || top.parent().is_some() {
            return false;
        }
        let Some(index) = top
            .wl_surface()
            .client()
            .and_then(|peer| lab.launches.pending(&peer))
        else {
            return false;
        };
        let focus = may_focus && self.shell_ready();
        let launch = &mut self.workspaces.as_mut().unwrap().launches.0[index];
        if launch.until > Instant::now() {
            launch.phase = Phase::Mapped {
                root: key(window),
                focus,
            };
        }
        // Do not let the ordinary first-map path focus a pending pad, or
        // run a workspace-creation rule for a window that has not arrived.
        true
    }

    pub(in crate::session) fn scratchpad_deadline(&self) -> Option<Instant> {
        self.workspaces
            .as_ref()?
            .launches
            .0
            .iter()
            .filter(|launch| !matches!(launch.phase, Phase::Mapped { .. }))
            .map(|launch| launch.until)
            .min()
    }

    pub(in crate::session) fn retire_scratchpads(&mut self, clock: impl FnOnce() -> Instant) {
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
            eprintln!("yambaru: scratchpad launch timed out");
            false
        });
    }
}
