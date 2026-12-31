//! A group follows explicit workspace navigation, not the destination
//! chosen by an application rule, a window move or output recovery.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;

use yambaru_core::{OutputId, WorkspaceId};

use super::{Session, State, Workspaces, invalid, valid_selector};

#[derive(Debug, Default, Eq, PartialEq)]
pub struct WorkspaceGroups(BTreeMap<String, String>);

impl WorkspaceGroups {
    pub fn try_insert(&mut self, connector: String, group: String) -> io::Result<()> {
        if !valid_selector(&connector) || !valid_selector(&group) {
            return Err(invalid(
                "expected an exact connector and workspace group name",
            ));
        }
        if self.0.len() >= 64 {
            return Err(invalid("expected at most 64 grouped displays"));
        }
        let Entry::Vacant(slot) = self.0.entry(connector) else {
            return Err(invalid("duplicate workspace group connector"));
        };
        slot.insert(group);
        Ok(())
    }
}

impl Session {
    /// Replace group membership without switching any active workspace.
    pub fn install_workspace_groups(&mut self, groups: WorkspaceGroups) {
        if self.state.desktop() {
            self.state.workspaces.as_mut().unwrap().groups = groups;
        }
    }
}

impl State {
    pub(in crate::session) fn awaiting_group_frame(&self, head: usize) -> bool {
        self.workspaces.as_ref().is_some_and(|lab| {
            !lab.followers.is_empty()
                && lab
                    .heads
                    .get(&head)
                    .is_some_and(|(id, _)| lab.followers.contains(id))
        })
    }
}

impl Workspaces {
    // Resolve names on each switch: a reconnect replaces the output ID,
    // and a temporary host can have a different list from its usual one.
    // Only the initiating head schedules a keyboard transfer. Each output
    // still has to present its own new image before it can expose it.
    pub(super) fn activate_peers(&mut self, source: OutputId, workspace: WorkspaceId) -> bool {
        self.followers.remove(&source);
        if self.groups.0.is_empty() || self.heads.len() < 2 {
            return false;
        }
        let desktop = self.scene.desktop_mut();
        let Some(group) = self.groups.0.get(desktop.saved(source).unwrap().hardware()) else {
            return false;
        };
        let index = desktop
            .list(source)
            .unwrap()
            .iter()
            .position(|&id| id == workspace)
            .expect("reconciled selection");
        let mut changed = false;
        for &(peer, _) in self.heads.values() {
            if peer == source
                || self.parked.contains(&peer)
                || self.groups.0.get(desktop.saved(peer).unwrap().hardware()) != Some(group)
            {
                continue;
            }
            let list = desktop.list(peer).unwrap();
            let next = list[index.min(list.len() - 1)];
            if desktop.active(peer) != Some(next) {
                desktop.activate(peer, next).expect("live group member");
                self.followers.insert(peer);
                changed = true;
            }
        }
        changed
    }
}
