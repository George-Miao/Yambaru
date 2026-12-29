//! Read-only ext-workspace for the launcher's shell connections. Each bind
//! owns an independent set of handles, including every bound wl_output alias.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::mem;

use wayland_protocols::ext::workspace::v1::server::ext_workspace_group_handle_v1::{
    self as group, ExtWorkspaceGroupHandleV1 as GroupHandle, GroupCapabilities,
};
use wayland_protocols::ext::workspace::v1::server::ext_workspace_handle_v1::{
    self as workspace, ExtWorkspaceHandleV1 as Handle, State as Flags, WorkspaceCapabilities,
};
use wayland_protocols::ext::workspace::v1::server::ext_workspace_manager_v1::{
    self as manager, ExtWorkspaceManagerV1 as Manager,
};
use wayland_server::backend::{ClientId, InvalidId};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use yambaru_core::{OutputId, WorkspaceId};

use super::{State, Workspaces};
use crate::session::render::Head;
use crate::session::server;

pub(in crate::session) struct Lists(Vec<Reader>);

struct Reader {
    client: Client,
    manager: Manager,
    initial: bool,
    bound: bool,
    groups: BTreeMap<OutputId, Group>,
    spaces: BTreeMap<WorkspaceId, Space>,
}

struct Group {
    handle: GroupHandle,
    outputs: Vec<WlOutput>,
}

struct Space {
    handle: Handle,
    output: OutputId,
    index: u32,
    flags: Flags,
}

impl Lists {
    pub(in crate::session) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<State, Manager, _>(1, ());
        Self(Vec::new())
    }

    // Smithay has registered this object, but topology, lock and presentation
    // can still change before the end of this turn.
    pub(in crate::session) fn bound(&mut self, output: &WlOutput) {
        if !self.0.is_empty()
            && let Some(client) = output.client()
        {
            for reader in &mut self.0 {
                reader.bound |= reader.client == client;
            }
        }
    }
}

impl State {
    pub(in crate::session) fn publish_workspace_lists(&mut self) {
        if self.workspace_lists.0.is_empty() {
            return;
        }
        let live = self
            .workspaces
            .as_deref()
            .filter(|_| self.keyboard_active && !self.locked());
        self.workspace_lists
            .0
            .retain_mut(|reader| reader.update(&self.display, live, &self.heads).is_ok());
    }
}

impl Reader {
    // Detach before any enter or removal. A workspace folding onto a survivor
    // keeps its handle. A replacement output never inherits the old group.
    fn detach(&mut self, live: Option<&Workspaces>) -> bool {
        let mut changed = false;
        self.spaces.retain(|id, space| {
            let destination = live.and_then(|lab| lab.scene.desktop().output(*id));
            if destination == Some(space.output) {
                return true;
            }
            let group = &self.groups[&space.output].handle;
            if space.handle.is_alive() {
                if group.is_alive() {
                    group.workspace_leave(&space.handle);
                    changed = true;
                }
                if destination.is_none() {
                    space.handle.removed();
                    changed = true;
                }
            }
            destination.is_some()
        });
        self.groups.retain(|id, group| {
            if live.is_some_and(|lab| lab.scene.desktop().list(*id).is_some()) {
                return true;
            }
            if group.handle.is_alive() {
                for output in group.outputs.iter().filter(|o| o.is_alive()) {
                    group.handle.output_leave(output);
                }
                group.handle.removed();
                changed = true;
            }
            false
        });
        changed
    }

    fn update(
        &mut self,
        display: &DisplayHandle,
        live: Option<&Workspaces>,
        heads: &[Head],
    ) -> Result<(), InvalidId> {
        let mut changed = mem::take(&mut self.initial);
        changed |= self.detach(live);
        let bound = mem::take(&mut self.bound);
        if let Some(lab) = live {
            for head in heads {
                if let Some(&(id, _)) = lab.heads.get(&head.id) {
                    changed |= self.head(display, lab, head, id, bound)?;
                }
            }
        }
        if changed {
            self.manager.done();
        }
        Ok(())
    }

    fn head(
        &mut self,
        display: &DisplayHandle,
        lab: &Workspaces,
        head: &Head,
        id: OutputId,
        bound: bool,
    ) -> Result<bool, InvalidId> {
        let desktop = lab.scene.desktop();
        let mut changed = false;
        let group = match self.groups.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let handle =
                    self.client
                        .create_resource::<GroupHandle, _, State>(display, 1, ())?;
                self.manager.workspace_group(&handle);
                handle.capabilities(GroupCapabilities::empty());
                changed = true;
                entry.insert(Group {
                    handle,
                    outputs: Vec::new(),
                })
            }
        };
        if bound || changed {
            changed |= group.bind(head, &self.client);
        }
        let shown = lab.view(id).map(|(workspace, ..)| workspace);
        for (index, &workspace) in desktop.list(id).expect("connected head").iter().enumerate() {
            let mut flags = Flags::empty();
            flags.set(Flags::Active, shown == Some(workspace));
            flags.set(
                Flags::Urgent,
                desktop.members(workspace).any(|w| lab.urgent(w)),
            );
            let index = index as u32;
            let space = match self.spaces.entry(workspace) {
                Entry::Occupied(mut entry) => {
                    let space = entry.get_mut();
                    changed |= space.refresh(index, flags);
                    if space.output == id {
                        continue;
                    }
                    space.output = id;
                    entry.into_mut()
                }
                Entry::Vacant(entry) => {
                    let handle = self
                        .client
                        .create_resource::<Handle, _, State>(display, 1, ())?;
                    self.manager.workspace(&handle);
                    handle.capabilities(WorkspaceCapabilities::empty());
                    let space = entry.insert(Space {
                        handle,
                        output: id,
                        index,
                        flags,
                    });
                    space.position();
                    space.handle.state(flags);
                    changed = true;
                    space
                }
            };
            if group.handle.is_alive() && space.handle.is_alive() {
                group.handle.workspace_enter(&space.handle);
                changed = true;
            }
        }
        Ok(changed)
    }
}

impl Group {
    fn bind(&mut self, head: &Head, client: &Client) -> bool {
        if !self.handle.is_alive() {
            return false;
        }
        self.outputs.retain(Resource::is_alive);
        let retained = self.outputs.len();
        for output in head.output.client_outputs(client) {
            if !self.outputs.contains(&output) {
                self.handle.output_enter(&output);
                self.outputs.push(output);
            }
        }
        self.outputs.len() != retained
    }
}

impl Space {
    fn position(&self) {
        // These are temporary workspaces. No persistent id, tag, title or
        // internal slot crosses this interface.
        self.handle.name((self.index + 1).to_string());
        self.handle.coordinates(self.index.to_ne_bytes().to_vec());
    }

    fn refresh(&mut self, index: u32, flags: Flags) -> bool {
        if (self.index == index && self.flags == flags) || !self.handle.is_alive() {
            return false;
        }
        if self.index != index {
            self.index = index;
            self.position();
        }
        if self.flags != flags {
            self.flags = flags;
            self.handle.state(flags);
        }
        true
    }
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
        if !server::is_shell(client) || state.workspaces.is_none() {
            init.post_error(id, 0u32, "workspace lists are private");
            return;
        }
        state.workspace_lists.0.push(Reader {
            client: client.clone(),
            manager: init.init(id, ()),
            initial: true,
            bound: false,
            groups: BTreeMap::new(),
            spaces: BTreeMap::new(),
        });
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::Stop = request {
            state.workspace_lists.0.retain(|r| r.manager != *manager);
            manager.finished();
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, manager: &Manager, _: &()) {
        state.workspace_lists.0.retain(|r| r.manager != *manager);
    }
}

// Both capability sets are empty. Unsupported requests are ignored; the
// backend retires destroy requests even before the corresponding removal.
impl Dispatch<GroupHandle, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &GroupHandle,
        _: group::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<Handle, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Handle,
        _: workspace::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}
