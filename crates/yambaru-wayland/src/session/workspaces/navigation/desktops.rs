use yambaru_core::navigation::Action;
use yambaru_core::{OutputId, Subscription, WorkspaceId};

use super::{Shortcut, State};

impl State {
    pub(super) fn workspace_action(&mut self, action: Shortcut) {
        let Some(lab) = self.workspaces.as_ref() else {
            return;
        };
        let Some(output) = self.shortcut_output() else {
            return;
        };
        let Some(shown) = lab.displayed.get(&output) else {
            return;
        };
        let desktop = lab.scene.desktop();
        let active = shown.workspace;
        if desktop.active(output) != Some(active)
            || lab.pending_focus.is_some()
            || lab.reveal.is_some()
            || lab.follow.is_some()
        {
            return;
        }
        if action == Shortcut::ToggleScratchWorkspace {
            // Unlike a step, a temporary workspace is local to the keyboard
            // display even when other heads follow its ordinary switches.
            let desktop = self.workspaces.as_mut().unwrap().scene.desktop_mut();
            if let Ok(next) = desktop.toggle_scratch_workspace(output) {
                self.schedule_workspace_focus(next, None);
                self.navigation_changed();
            }
            return;
        }
        if let Shortcut::ToggleWorkspaceSubscription(name) = action {
            self.toggle_subscription(output, active, &name);
            return;
        }
        let list = desktop.list(output).expect("active keyboard output");
        let workspace = match action {
            Shortcut::MoveWorkspaceUp | Shortcut::MoveWorkspaceDown => {
                let index = list.iter().position(|&id| id == active).unwrap();
                let step = if action == Shortcut::MoveWorkspaceUp {
                    -1
                } else {
                    1
                };
                let desktop = self.workspaces.as_mut().unwrap().scene.desktop_mut();
                // The tail can neither move nor be displaced by its neighbor.
                if let Some(index) = index.checked_add_signed(step)
                    && desktop.move_workspace(active, output, index).is_ok()
                {
                    self.navigation_changed();
                }
                return;
            }
            Shortcut::FocusWorkspace(number)
            | Shortcut::MoveToWorkspace(number)
            | Shortcut::MoveColumnToWorkspace(number) => {
                let index = usize::from(number.get()) - 1;
                Some(list[index.min(list.len() - 1)])
            }
            Shortcut::MoveColumnToPreviousWorkspace => self.adjacent_workspace(output, -1),
            Shortcut::MoveColumnToNextWorkspace => self.adjacent_workspace(output, 1),
            _ => unreachable!("workspace action"),
        };
        let Some(workspace) = workspace else {
            return;
        };
        if matches!(action, Shortcut::FocusWorkspace(_)) {
            if workspace != active {
                self.settle(Some(Action::Activate { output, workspace }));
            } else if self
                .workspaces
                .as_mut()
                .unwrap()
                .activate_peers(output, workspace)
            {
                // A local move or reload can leave a peer out of step. Do
                // not reset the initiating head's keyboard to resync it.
                self.navigation_changed();
            }
            return;
        }
        if workspace == active {
            return;
        }
        let Some(from) = self.window_source() else {
            return;
        };
        let lab = self.workspaces.as_deref_mut().unwrap();
        let moved = if matches!(action, Shortcut::MoveToWorkspace(_)) {
            lab.scene.move_home(from, workspace)
        } else {
            if !lab.current_head(output) {
                return;
            }
            let tiles = &lab.displayed[&output].targets.tiles;
            lab.scene.move_column(from, workspace, |target| {
                tiles.iter().any(|(view, ..)| view.target == target)
                    && lab.clients[&lab.members[&target.placement.window]].mapped_root()
            })
        };
        if let Some(placement) = moved {
            self.follow_workspace_move(placement);
            self.navigation_changed();
        }
    }

    fn toggle_subscription(&mut self, output: OutputId, workspace: WorkspaceId, name: &str) {
        if self.layer_focused() || self.popup_grab.is_some() {
            return;
        }
        let owner = self.focused_target();
        let desktop = self.workspaces.as_mut().unwrap().scene.desktop_mut();
        let change = if desktop
            .subscriptions(workspace)
            .any(|(tag, mode)| tag == name && mode == Subscription::Saved)
        {
            desktop.unsubscribe(workspace, name)
        } else {
            desktop.subscribe(workspace, name, Subscription::Saved)
        };
        if change.is_err() {
            return;
        }
        // Removing the last saved subscription can retire the workspace
        // itself. Only the successor's presentation can restore the seat.
        let next = desktop.active(output).expect("active keyboard output");
        if next != workspace || owner.is_none_or(|target| !desktop.is_member(target.placement)) {
            self.schedule_workspace_focus(next, None);
        }
        self.navigation_changed();
    }
}
