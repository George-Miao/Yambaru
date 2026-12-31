//! Named floating pads are a pool. A pending terminal child is not one.

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use yambaru_core::{OutputId, WorkspaceId};

use super::launch::{Destination, Origin};
use super::{Session, State};
use crate::session::keyboard::Request;

impl Session {
    /// Pending launches need the same recovery shortcuts as mapped pads.
    pub fn has_scratchpads(&self) -> bool {
        self.state.workspaces.as_ref().is_some_and(|lab| {
            lab.scene.desktop().has_scratchpads()
                || lab
                    .launches
                    .targets()
                    .any(|dest| matches!(dest, Destination::Scratchpad(_)))
        })
    }

    pub fn open_scratchpad(&mut self, name: &str) -> io::Result<Option<UnixStream>> {
        let opened = self.open_direct(
            |dest| matches!(dest, Destination::Scratchpad(pad) if pad.as_ref() == name),
        )?;
        Ok(opened.map(|(socket, _)| socket))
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
            || lab
                .launches
                .targets()
                .any(|dest| matches!(dest, Destination::Scratchpad(pad) if *pad == name))
            || !self.keys.request(Request::Scratchpad {
                name: name.clone(),
                command,
            })
        {
            return;
        }
        lab.launches.queue(
            Destination::Scratchpad(name),
            Origin {
                output,
                workspace,
                revision: lab.focus_revision,
            },
        );
    }
}
