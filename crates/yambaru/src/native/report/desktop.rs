//! Publish policy lists and confirmed scanout evidence separately. A policy
//! change need not have reached the monitor yet, even on an active seat.

#[cfg(test)]
mod tests;

use yambaru_core::control::{Role, Target};
use yambaru_core::layout::Mode;
use yambaru_core::scene::Scene;
use yambaru_core::{OutputId, Placement, WindowId, WorkspaceId};
use yambaru_ipc::desktop::{self, Key, Layout, Output, State, View, Workspace};
use yambaru_ipc::{Handle, Pick};
use yambaru_wayland::{Picked, Session};

pub(in crate::native) fn publish(handle: &Handle, session: &Session) {
    let active = !session.locked() && session.native_status().is_some_and(|status| status.active);
    update(handle, active.then_some(session));
}

fn update(handle: &Handle, session: Option<&Session>) {
    let Some(live) = session.and_then(Inventory::new) else {
        handle.publish_desktop(State::default());
        return;
    };
    match live.changed(handle.desktop().as_deref()) {
        None => handle.reject_desktop(),
        Some(true) => handle.publish_desktop(live.snapshot()),
        Some(false) => {}
    }
}

struct Inventory<'a> {
    session: &'a Session,
    scene: &'a Scene,
    keyboard: Option<Key>,
    focus: Option<Target>,
}

impl<'a> Inventory<'a> {
    fn new(session: &'a Session) -> Option<Self> {
        let scene = session.workspace_scene()?;
        let keyboard = session.workspace_keyboard();
        Some(Self {
            session,
            scene,
            keyboard: keyboard.map(|(head, _)| output_key(head)),
            focus: keyboard.and_then(|(_, target)| target),
        })
    }

    fn view(&self, output: OutputId) -> Option<View> {
        let (workspace, mode, overview) = self.session.displayed_workspace(output)?;
        Some(View {
            workspace: workspace_key(workspace),
            layout: layout(mode),
            overview,
        })
    }

    fn layout(&self, workspace: WorkspaceId) -> Layout {
        layout(
            self.scene
                .layout(workspace)
                .map(|l| l.mode())
                .unwrap_or_default(),
        )
    }

    fn placement(&self, target: Target, visible: bool) -> desktop::Placement {
        let Placement { window, workspace } = target.placement;
        let desktop = self.scene.desktop();
        let role = if visible {
            self.session.displayed_role(target)
        } else {
            None
        };
        desktop::Placement {
            window: window_key(window),
            home: desktop.home(window) == Some(workspace),
            tags: Vec::new(),
            urgent: self.session.workspace_urgent(window),
            minimized: desktop.is_minimized(window),
            always_on_top: self
                .scene
                .layout(workspace)
                .is_some_and(|layout| layout.always_on_top(window)),
            sticky: desktop.is_sticky(target.placement),
            scratchpad: desktop.is_scratchpad(window),
            summoned: desktop.summoned() == Some(target.placement),
            displayed: role.is_some(),
            controller: role == Some(Role::Owner),
            focused: self.focus == Some(target),
            tab: role
                .and_then(|_| self.session.displayed_tab(target))
                .map(|(position, count)| desktop::Tab { position, count }),
        }
    }

    // Validate the entire budget before allocating. Even an oversized inventory
    // persisting across many frames must not repeatedly copy its valid prefix.
    // After the first difference, only sizes and label lengths are needed.
    fn changed(&self, previous: Option<&State>) -> Option<bool> {
        let desktop = self.scene.desktop();
        let mut labels = Labels {
            count: desktop::MAX_TAGS,
            bytes: desktop::MAX_BYTES,
        };
        let mut workspaces = desktop::MAX_WORKSPACES;
        let mut placements = desktop::MAX_PLACEMENTS;
        let mut changed = previous.is_none_or(|state| {
            state.keyboard != self.keyboard || state.presenting != self.session.presenting()
        });
        let mut outputs = previous.into_iter().flat_map(|state| &state.outputs);
        for (index, output) in desktop.outputs().enumerate() {
            if index == desktop::MAX_OUTPUTS {
                return None;
            }
            let connector = desktop.saved(output)?.hardware();
            labels.name(connector)?;
            let list = desktop.list(output)?;
            workspaces = workspaces.checked_sub(list.len())?;
            let old = outputs.next().filter(|_| !changed);
            if !changed {
                changed = old.is_none_or(|head| {
                    head.key != output_key(output)
                        || head.connector != connector
                        || head.displayed != self.view(output)
                        || head.workspaces.len() != list.len()
                });
            }
            for (index, &workspace) in list.iter().enumerate() {
                let old_space = old
                    .filter(|_| !changed)
                    .and_then(|head| head.workspaces.get(index));
                if !changed {
                    changed = old_space.is_none_or(|space| {
                        space.key != workspace_key(workspace)
                            || space.layout != self.layout(workspace)
                    });
                }
                let names = desktop.subscriptions(workspace).map(|(name, _)| name);
                changed |=
                    labels.changed(names, old_space.map(|space| space.subscriptions.as_slice()))?;
                let visible = !changed && visible(old.and_then(|head| head.displayed), workspace);
                let mut members = old_space.into_iter().flat_map(|space| &space.placements);
                for window in desktop.members(workspace) {
                    placements = placements.checked_sub(1)?;
                    let member = members.next().filter(|_| !changed);
                    changed |=
                        labels.changed(desktop.tags(window), member.map(|p| p.tags.as_slice()))?;
                    if !changed {
                        let p = self.placement(target(output, workspace, window), visible);
                        changed = member.is_none_or(|old| {
                            old.window != p.window
                                || old.home != p.home
                                || old.urgent != p.urgent
                                || old.minimized != p.minimized
                                || old.always_on_top != p.always_on_top
                                || old.sticky != p.sticky
                                || old.scratchpad != p.scratchpad
                                || old.summoned != p.summoned
                                || old.displayed != p.displayed
                                || old.controller != p.controller
                                || old.focused != p.focused
                                || old.tab != p.tab
                        });
                    }
                }
                changed |= members.next().is_some();
            }
        }
        Some(changed || outputs.next().is_some())
    }

    // Called only on change, under the same immutable session borrow as the
    // bounded comparison above. Preserve the policy order and empty tails.
    fn snapshot(&self) -> State {
        let desktop = self.scene.desktop();
        let mut outputs = Vec::new();
        for output in desktop.outputs() {
            let displayed = self.view(output);
            let list = desktop.list(output).expect("live output");
            let mut workspaces = Vec::with_capacity(list.len());
            for &workspace in list {
                let visible = visible(displayed, workspace);
                let placements = desktop
                    .members(workspace)
                    .map(|window| {
                        let mut p = self.placement(target(output, workspace, window), visible);
                        p.tags = desktop.tags(window).map(str::to_owned).collect();
                        p
                    })
                    .collect();
                workspaces.push(Workspace {
                    key: workspace_key(workspace),
                    layout: self.layout(workspace),
                    subscriptions: desktop
                        .subscriptions(workspace)
                        .map(|(name, _)| name.to_owned())
                        .collect(),
                    placements,
                });
            }
            outputs.push(Output {
                key: output_key(output),
                connector: desktop
                    .saved(output)
                    .expect("live output")
                    .hardware()
                    .to_owned(),
                displayed,
                workspaces,
            });
        }
        State {
            outputs,
            keyboard: self.keyboard,
            presenting: self.session.presenting(),
        }
    }
}

struct Labels {
    count: usize,
    bytes: usize,
}

impl Labels {
    fn name(&mut self, name: &str) -> Option<()> {
        if name.len() > desktop::MAX_NAME {
            return None;
        }
        self.bytes = self.bytes.checked_sub(name.len())?;
        Some(())
    }

    fn changed<'a>(
        &mut self,
        names: impl Iterator<Item = &'a str>,
        previous: Option<&[String]>,
    ) -> Option<bool> {
        let mut prior = previous.unwrap_or_default().iter();
        let mut changed = false;
        for name in names {
            self.count = self.count.checked_sub(1)?;
            self.name(name)?;
            changed = changed || prior.next().is_none_or(|old| old != name);
        }
        Some(changed || prior.next().is_some())
    }
}

pub(in crate::native) fn picked(request: Pick, selection: Picked) {
    let (target, color) = match selection {
        Picked::Window(target) => (target, None),
        Picked::Color { target, rgb } => (target, Some(rgb)),
    };
    let output = output_key(target.output);
    let workspace = workspace_key(target.placement.workspace);
    let window = window_key(target.placement.window);
    match color {
        Some(rgb) => request.color(output, workspace, window, rgb),
        None => request.window(output, workspace, window),
    }
}

fn window_key(id: WindowId) -> Key {
    Key {
        slot: id.slot(),
        generation: id.generation(),
    }
}

fn output_key(id: OutputId) -> Key {
    Key {
        slot: id.slot(),
        generation: id.generation(),
    }
}

fn workspace_key(id: WorkspaceId) -> Key {
    Key {
        slot: id.slot(),
        generation: id.generation(),
    }
}

fn layout(mode: Mode) -> Layout {
    match mode {
        Mode::Scroll => Layout::Scroll,
        Mode::Vertical => Layout::Vertical,
        Mode::Master => Layout::MasterStack,
        Mode::Grid => Layout::Grid,
        Mode::Monocle => Layout::Monocle,
        Mode::Split => Layout::Split,
        Mode::Deck => Layout::Deck,
    }
}

fn visible(view: Option<View>, workspace: WorkspaceId) -> bool {
    view.is_some_and(|v| !v.overview && v.workspace == workspace_key(workspace))
}

fn target(output: OutputId, workspace: WorkspaceId, window: WindowId) -> Target {
    Target {
        output,
        placement: Placement { window, workspace },
    }
}
