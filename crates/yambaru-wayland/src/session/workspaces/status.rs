//! Read-only presentation evidence alongside `Session::workspace_scene` policy.

use yambaru_core::control::{Lifetime, Role, Target};
use yambaru_core::layout::{Layer, Mode};
use yambaru_core::navigation::Preview;
use yambaru_core::{OutputId, WorkspaceId};

use super::{Session, Workspaces, top};
use crate::PlacementEffect;

impl Workspaces {
    pub(in crate::session) fn keyboard_display(&self) -> Option<usize> {
        let output = self.keyboard_output?;
        let (workspace, _, false) = self.view(output)? else {
            return None;
        };
        if self.scene.desktop().active(output) != Some(workspace) || self.parked.contains(&output) {
            return None;
        }
        self.heads
            .iter()
            .find_map(|(&head, (id, _))| (*id == output).then_some(head))
    }

    fn keyboard_head(&self) -> Option<OutputId> {
        // An overview can take navigation on a different head without
        // transferring the client's keyboard resource. Wait for its receipt.
        self.displayed
            .iter()
            .find_map(|(&output, shown)| {
                matches!(shown.preview, Some(Preview::Overview { .. })).then_some(output)
            })
            .or(self.keyboard_output)
    }

    pub(in crate::session::workspaces) fn view(
        &self,
        output: OutputId,
    ) -> Option<(WorkspaceId, Mode, bool)> {
        let shown = self.displayed.get(&output)?;
        if self.scene.desktop().output(shown.workspace) != Some(output) {
            return None;
        }
        Some((
            shown.workspace,
            shown.targets.layout?,
            matches!(shown.preview, Some(Preview::Overview { .. })),
        ))
    }

    pub(in crate::session::workspaces) fn current_head(&self, output: OutputId) -> bool {
        self.displayed
            .get(&output)
            .and_then(|shown| shown.targets.head.as_ref())
            .is_some_and(|head| head.current(&self.scene))
    }

    /// Axis-sensitive input must agree with both policy and the last flip.
    pub(in crate::session::workspaces) fn current_mode(&self, output: OutputId) -> Option<Mode> {
        let (workspace, mode, _) = self.view(output)?;
        let layout = self.scene.layout(workspace)?;
        let current = match mode {
            Mode::Split => self.current_head(output),
            Mode::Master | Mode::Deck => self.displayed[&output]
                .targets
                .head
                .as_ref()?
                .same_partition(layout),
            _ => layout.mode() == mode,
        };
        current.then_some(mode)
    }

    /// A divider change can arrive on the first animation frame, before
    /// the tiles reach their final positions. Do not navigate that solve.
    pub(in crate::session::workspaces) fn navigation_mode(&self, output: OutputId) -> Option<Mode> {
        let mode = self.current_mode(output)?;
        if matches!(mode, Mode::Split | Mode::Master | Mode::Deck)
            && self.displayed[&output]
                .targets
                .tiles
                .iter()
                .any(|(view, fit, _)| {
                    fit.slot() != view.slot
                        || self
                            .scene
                            .control()
                            .view(view.target)
                            .is_none_or(|live| live.slot != view.slot || live.clip != view.clip)
                })
        {
            return None;
        }
        Some(mode)
    }

    pub(in crate::session::workspaces) fn presented_tile(
        &self,
        target: Target,
    ) -> Option<(Lifetime, Role, Layer)> {
        let tiles = &self.displayed.get(&target.output)?.targets.tiles;
        let (_, _, tile) = tiles.iter().find(|(view, ..)| view.target == target)?;
        tile.as_ref()?.presented()
    }

    pub(in crate::session::workspaces) fn displayed_tab(
        &self,
        target: Target,
    ) -> Option<(u32, u32)> {
        let targets = &self.displayed.get(&target.output)?.targets;
        if !targets.has_tabs {
            return None;
        }
        let (view, ..) = targets
            .tiles
            .iter()
            .find(|(view, ..)| view.target == target)?;
        let tab = view.tab?;
        self.displayed_role(target).map(|_| tab)
    }

    pub(in crate::session::workspaces) fn displayed_role(&self, target: Target) -> Option<Role> {
        let shown = self.displayed.get(&target.output)?;
        if shown.workspace != target.placement.workspace
            || shown.targets.layout.is_none()
            || shown.preview.is_some()
            || shown.targets.is_passive()
        {
            return None;
        }
        let member = self.members.get(&target.placement.window)?;
        self.clients[member].surface()?.displayed_role(
            self.scene.desktop(),
            self.scene.control(),
            target,
        )
    }
}

impl Session {
    /// Workspace, layout and overview from the last successful flip. An
    /// unpresented head or a destination no longer on that head has no view.
    pub fn displayed_workspace(&self, output: OutputId) -> Option<(WorkspaceId, Mode, bool)> {
        self.state.workspaces.as_ref()?.view(output)
    }

    /// Canonical placement on the confirmed image. Passive navigation and
    /// drag previews retain the previous input layers but do not present them.
    pub fn displayed_role(&self, target: Target) -> Option<Role> {
        self.state.workspaces.as_ref()?.displayed_role(target)
    }

    /// One-based position and count from the accepted frame. A proposed
    /// selection, a passive preview or a stale membership is not a tab receipt.
    pub fn displayed_tab(&self, target: Target) -> Option<(u32, u32)> {
        self.state.workspaces.as_ref()?.displayed_tab(target)
    }

    /// Applied rule at first map, not a description of the current layout.
    /// A dialog or popup may share the root's target but not its receipt.
    pub fn focused_initial_placement(&self) -> Option<PlacementEffect> {
        self.placement_receipt().map(|(_, _, effect)| effect)
    }

    /// Compare across dispatch only while an explicit reply carrying a
    /// receipt is pending. Equal effects need not belong to the same root.
    pub fn initial_placement_owner(&self) -> Option<(Target, u64)> {
        if self.native_status().is_some_and(|status| !status.active) {
            return None;
        }
        let (target, revision, _) = self.placement_receipt()?;
        Some((target, revision))
    }

    fn placement_receipt(&self) -> Option<(Target, u64, PlacementEffect)> {
        if self.locked() {
            return None;
        }
        let target = self.workspace_keyboard()?.1?;
        let lab = self.state.workspaces.as_ref()?;
        let client = &lab.clients[lab.members.get(&target.placement.window)?];
        let effect = client.initial_placement()?;
        if self.state.keyboard.current_focus().as_ref()? != top(&client.window).wl_surface()
            || self.state.transient_window(&client.window)
            || self.state.private_window(&client.window)
        {
            return None;
        }
        Some((target, lab.focus_revision, effect))
    }

    /// Confirmed keyboard output and, when visible, its focused controller.
    /// An empty workspace or overview need not have a focused placement.
    pub fn workspace_keyboard(&self) -> Option<(OutputId, Option<Target>)> {
        if !self.state.keyboard_active {
            return None;
        }
        let output = self.state.workspaces.as_ref()?.keyboard_head()?;
        self.displayed_workspace(output)?;
        let focused = self.state.focused_target().filter(|target| {
            target.output == output
                && self.displayed_role(*target) == Some(Role::Owner)
                && self
                    .state
                    .focused()
                    .and_then(|window| self.state.visible_owner(window))
                    == Some(output)
        });
        Some((output, focused))
    }
}
