use super::{Scene, WorkspaceLayout};
use crate::control::{Content, Lifetime, View};
use crate::layout::Mapping;
use crate::{Desktop, Placement, WindowId, WorkspaceId};

impl Scene {
    /// Check the solved home owner. The seat must separately verify the
    /// focused client and its presentation both at launch and at first map.
    pub fn can_replace_terminal(&self, from: Lifetime) -> bool {
        let p = from.target().placement;
        self.control.grab().is_none()
            && self.anchored(from)
            && self.desktop.independent_home(p)
            && !self.covered(p)
            && self.layout(p.workspace).is_some_and(|layout| {
                layout.placement(p.window).is_some_and(|tile| tile.visible)
                    && matches!(layout.mapping(p.window), Mapping::Surface(Some(_)))
            })
    }

    /// Admit an independent first map after `Desktop::open`, before its
    /// first layout synchronization. The first solve releases the loan if
    /// the child's actual pixels cannot be shown. Selection grants no input.
    pub fn replace_terminal(&mut self, from: Lifetime, child: WindowId) -> bool {
        let source = from.target().placement;
        let workspace = source.workspace;
        let target = Placement {
            window: child,
            workspace,
        };
        if !self.can_replace_terminal(from)
            || self
                .desktop
                .joined(target)
                .is_none_or(|join| join <= self.layouts[&workspace].last_join)
            || self
                .layouts
                .values()
                .any(|state| state.layout.placement(child).is_some())
            || !self.desktop.pair_terminal(source, child)
        {
            return false;
        }
        let state = self.layouts.get_mut(&workspace).unwrap();
        state.sync_members(&self.desktop, workspace);
        state.admission = Some(child);
        self.revealing = None;
        self.control.command();
        true
    }
}

impl WorkspaceLayout {
    // First-map validation runs once, after the strip has had a chance
    // to reveal the fitted content. Later pans can hide it normally.
    pub(super) fn reject_clipped(
        &mut self,
        desktop: &mut Desktop,
        workspace: WorkspaceId,
        views: &[View],
    ) -> Option<[WindowId; 2]> {
        let child = self.admission.take()?;
        let terminal = desktop.terminal_for(child)?;
        if desktop.home(child) != Some(workspace)
            || desktop.focused(workspace) != Some(child)
            || views.iter().any(|view| {
                view.target.placement.window == child
                    && view.content == Content::Mapped
                    && view.clipped(desktop).is_some()
            })
        {
            return None;
        }

        // The ordinary client survives. Retire just its borrowed tile and
        // project both memberships before publishing any control changes.
        desktop.cancel_replacement(child);
        self.sync_members(desktop, workspace);
        Some([terminal, child])
    }
}
