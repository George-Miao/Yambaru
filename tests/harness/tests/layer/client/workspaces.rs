use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, event_created_child};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_group_handle_v1::{
    self as group, ExtWorkspaceGroupHandleV1 as GroupHandle,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_handle_v1::{
    self as workspace, ExtWorkspaceHandleV1 as Handle, State as Flags,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_manager_v1::{
    self as manager, ExtWorkspaceManagerV1 as Manager,
};
use yambaru::TestInput::RemoveOutput;
use yambaru_wayland::Session;

use super::super::{BLUE, GREEN, head, run, window};
use super::{Authority, Cover, Events, Server, Wire, private};

#[derive(Default)]
pub(super) struct Catalog {
    groups: Vec<Group>,
    spaces: Vec<Space>,
    batches: usize,
    finished: bool,
}

struct Group {
    handle: GroupHandle,
    outputs: Vec<WlOutput>,
    read_only: bool,
}

struct Space {
    handle: Handle,
    group: Option<GroupHandle>,
    index: Option<u32>,
    name: String,
    flags: Option<Flags>,
    read_only: bool,
}

impl Catalog {
    fn group(&self, output: &WlOutput) -> &GroupHandle {
        &self
            .groups
            .iter()
            .find(|g| g.outputs.contains(output))
            .unwrap()
            .handle
    }

    fn ordered(&self, group: &GroupHandle) -> Vec<&Space> {
        let mut list: Vec<_> = self
            .spaces
            .iter()
            .filter(|s| s.group.as_ref() == Some(group))
            .collect();
        list.sort_by_key(|s| s.index);
        list
    }

    fn check(&self) {
        for group in &self.groups {
            assert!(group.read_only);
            let list = self.ordered(&group.handle);
            let mut active = 0;
            for (index, space) in list.iter().enumerate() {
                assert!(space.read_only);
                assert_eq!(space.index, Some(index as u32));
                assert_eq!(space.name, (index + 1).to_string());
                active += usize::from(space.flags.unwrap().contains(Flags::Active));
            }
            assert!(active <= 1, "two active workspaces in a single group");
        }
    }

    fn shown(&self, output: &WlOutput) -> Vec<(Handle, Flags)> {
        self.ordered(self.group(output))
            .iter()
            .map(|s| (s.handle.clone(), s.flags.unwrap()))
            .collect()
    }
}

impl Dispatch<Manager, ()> for Events {
    event_created_child!(Events, Manager, [
        manager::EVT_WORKSPACE_GROUP_OPCODE => (GroupHandle, ()),
        manager::EVT_WORKSPACE_OPCODE => (Handle, ())
    ]);

    fn event(
        events: &mut Self,
        _: &Manager,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let catalog = &mut events.workspaces;
        assert!(!catalog.finished);
        match event {
            manager::Event::WorkspaceGroup { workspace_group } => catalog.groups.push(Group {
                handle: workspace_group,
                outputs: Vec::new(),
                read_only: false,
            }),
            manager::Event::Workspace { workspace } => catalog.spaces.push(Space {
                handle: workspace,
                group: None,
                index: None,
                name: String::new(),
                flags: None,
                read_only: false,
            }),
            manager::Event::Done => {
                catalog.check();
                catalog.batches += 1;
            }
            manager::Event::Finished => catalog.finished = true,
            _ => unreachable!(),
        }
    }
}

impl Dispatch<GroupHandle, ()> for Events {
    fn event(
        events: &mut Self,
        handle: &GroupHandle,
        event: group::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let catalog = &mut events.workspaces;
        assert!(!catalog.finished);
        let i = catalog
            .groups
            .iter()
            .position(|g| &g.handle == handle)
            .expect("event after group removal");
        let group = &mut catalog.groups[i];
        match event {
            group::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } => group.read_only = caps.is_empty(),
            group::Event::OutputEnter { output } => {
                assert!(!group.outputs.contains(&output));
                group.outputs.push(output);
            }
            group::Event::OutputLeave { output } => {
                let slot = group.outputs.iter().position(|o| *o == output).unwrap();
                group.outputs.remove(slot);
            }
            group::Event::WorkspaceEnter { workspace } => {
                let space = catalog
                    .spaces
                    .iter_mut()
                    .find(|s| s.handle == workspace)
                    .unwrap();
                assert!(space.group.replace(handle.clone()).is_none());
            }
            group::Event::WorkspaceLeave { workspace } => {
                let space = catalog
                    .spaces
                    .iter_mut()
                    .find(|s| s.handle == workspace)
                    .unwrap();
                assert_eq!(space.group.take().as_ref(), Some(handle));
            }
            group::Event::Removed => {
                assert!(group.outputs.is_empty());
                assert!(
                    !catalog
                        .spaces
                        .iter()
                        .any(|s| s.group.as_ref() == Some(handle))
                );
                catalog.groups.remove(i);
                handle.destroy();
            }
            _ => panic!("unexpected group event {event:?}"),
        }
    }
}

impl Dispatch<Handle, ()> for Events {
    fn event(
        events: &mut Self,
        handle: &Handle,
        event: workspace::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let catalog = &mut events.workspaces;
        assert!(!catalog.finished);
        let i = catalog
            .spaces
            .iter()
            .position(|s| &s.handle == handle)
            .expect("event after workspace removal");
        let space = &mut catalog.spaces[i];
        match event {
            workspace::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } => space.read_only = caps.is_empty(),
            workspace::Event::Name { name } => space.name = name,
            workspace::Event::Coordinates { coordinates } => {
                space.index = Some(u32::from_ne_bytes(coordinates.try_into().unwrap()))
            }
            workspace::Event::State {
                state: WEnum::Value(flags),
            } => space.flags = Some(flags),
            workspace::Event::Removed => {
                assert!(space.group.is_none());
                catalog.spaces.remove(i);
                handle.destroy();
            }
            _ => panic!("unexpected workspace event {event:?}"),
        }
    }
}

fn output(wire: &Wire, name: u32) -> WlOutput {
    wire.globals
        .registry()
        .bind(name, 3, &wire.queue.handle(), ())
}

fn panel(server: &Server, name: u32) -> (Wire, Manager, WlOutput) {
    let mut wire = Wire::new(private(server, Session::admit_shell), Authority::Shell);
    let first = output(&wire, name);
    let manager = wire.globals.bind(&wire.queue.handle(), 1..=1, ()).unwrap();
    wire.wait("initial workspace list", |e| e.workspaces.batches == 1);
    (wire, manager, first)
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn output_bindings_and_workspace_moves_are_atomic() {
    run(
        "client::workspaces::output_bindings_and_workspace_moves_are_atomic",
        |runtime, server| {
            let (_left, first) = window(runtime, server, 0, GREEN);
            let (_right, second) = window(runtime, server, 1, BLUE);
            let (mut wire, manager, left) = panel(server, first);
            let original = wire.events.workspaces.shown(&left);
            let [(home, active), (tail, inactive)] = original.as_slice() else {
                panic!("{original:?}")
            };
            assert_eq!(*active, Flags::Active);
            assert!(inactive.is_empty());
            let alias = output(&wire, first);
            wire.wait("second binding of same output", |e| {
                e.workspaces.batches == 2
            });
            let right = output(&wire, second);
            wire.wait("late output binding", |e| e.workspaces.batches == 3);
            let list = &wire.events.workspaces;
            assert_eq!(list.group(&alias), list.group(&left));
            let dock = list.group(&right).clone();
            assert_ne!(list.group(&left), &dock);
            let moved = list.shown(&right)[0].0.clone();
            assert_ne!(&moved, home);
            // This reader has no policy authority. Even a committed transaction
            // targeting live handles cannot activate, delete or move
            // workspaces.
            tail.activate();
            home.remove();
            moved.assign(list.group(&left));
            dock.create_workspace("unrequested".into());
            manager.commit();
            wire.sync();
            server.refresh(|s| {
                let (head, active) = head(s, 0);
                let workspaces = s.workspace_scene().unwrap().desktop().list(head).unwrap();
                assert_eq!(workspaces.len(), 2);
                assert_eq!(workspaces[0], active);
                s.workspace_activate(workspaces[1]).unwrap();
            });
            wire.sync();
            assert_eq!(wire.events.workspaces.batches, 4);
            assert_eq!(
                wire.events.workspaces.shown(&left),
                [
                    (home.clone(), Flags::empty()),
                    (tail.clone(), Flags::Active)
                ]
            );
            server.refresh(|s| s.input(RemoveOutput(1)));
            wire.sync();
            let list = &wire.events.workspaces;
            assert_eq!(list.groups.len(), 1);
            assert_eq!(
                list.shown(&alias),
                [
                    (home.clone(), Flags::empty()),
                    (moved.clone(), Flags::empty()),
                    (tail.clone(), Flags::Active)
                ]
            );
            server.refresh(|s| {
                s.workspace_replug(1).unwrap();
            });
            wire.sync();
            let replacement = wire.globals.contents().with_list(|list| {
                list.iter()
                    .find(|g| g.interface == "wl_output" && g.name != first && g.name != second)
                    .unwrap()
                    .name
            });
            let new = output(&wire, replacement);
            wire.wait("replacement output", |e| {
                e.workspaces.groups.iter().any(|g| g.outputs.contains(&new))
            });
            let list = &wire.events.workspaces;
            assert_ne!(list.group(&new), &dock);
            assert!(!list.groups.iter().any(|g| g.outputs.contains(&right)));
            assert_eq!(list.shown(&new)[0], (moved, Flags::Active));
            assert_eq!(list.shown(&left).len(), 2);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn attention_lock_and_stop_are_per_reader() {
    run(
        "client::workspaces::attention_lock_and_stop_are_per_reader",
        |runtime, server| {
            let (left, first) = window(runtime, server, 0, GREEN);
            let (mut peer, _) = window(runtime, server, 1, BLUE);
            let (mut wire, manager, output) = panel(server, first);
            let original = wire.events.workspaces.shown(&output);
            let (grant, _) = peer.client.activation_token(None).unwrap();
            left.client.activate(grant).unwrap();
            wire.wait("urgent group", |e| e.workspaces.batches == 2);
            assert_eq!(
                wire.events.workspaces.shown(&output)[0],
                (original[0].0.clone(), Flags::Active | Flags::Urgent)
            );
            server.call(|s| assert!(s.request_lock()));
            let cover = Cover::confirmed(server);
            wire.sync();
            assert!(wire.events.workspaces.groups.is_empty());
            assert!(wire.events.workspaces.spaces.is_empty());
            assert_eq!(wire.events.workspaces.batches, 3);
            let (mut hidden, stopped, _) = panel(server, first);
            assert!(hidden.events.workspaces.groups.is_empty());
            assert!(hidden.events.workspaces.spaces.is_empty());
            stopped.stop();
            hidden.wait("finished workspace subscription", |e| e.workspaces.finished);
            cover.unlock();
            wire.wait("fresh active workspace", |e| {
                e.workspaces.batches > 3
                    && e.workspaces
                        .spaces
                        .iter()
                        .any(|s| s.flags == Some(Flags::Active))
            });
            let restored = wire.events.workspaces.shown(&output);
            assert_ne!(restored[0].0, original[0].0);
            assert!(restored[0].1.contains(Flags::Active));
            hidden.sync();
            assert_eq!(hidden.events.workspaces.batches, 1);
            // A consumer can discard children early. Future updates must not
            // reference those object IDs, even on a still-live manager.
            let list = &mut wire.events.workspaces;
            let discarded = list.group(&output).clone();
            for space in list.ordered(&discarded) {
                space.handle.destroy();
            }
            discarded.destroy();
            list.spaces.retain(|s| s.group.as_ref() != Some(&discarded));
            list.groups.retain(|g| g.handle != discarded);
            wire.sync();
            server.call(|s| assert!(s.request_lock()));
            wire.wait("remaining group withdrawn", |e| {
                e.workspaces.groups.is_empty()
            });
            manager.stop();
            wire.wait("stop after child destruction", |e| e.workspaces.finished);
        },
    );
}
