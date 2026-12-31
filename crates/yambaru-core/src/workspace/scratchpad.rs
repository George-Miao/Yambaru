use std::sync::Arc;

use super::Desktop;
use crate::geometry::Rect;
use crate::{Placement, WindowId, WorkspaceId};

/// The front of the pool is the only entry that can own a temporary
/// membership. Ordinary reasons and their placement lifetimes stay intact.
#[derive(Debug)]
pub(super) struct Pad {
    pub(super) workspace: Option<WorkspaceId>,
    name: Option<Arc<str>>,
    bounds: Rect,
}

impl Desktop {
    pub fn has_scratchpads(&self) -> bool {
        !self.pool.is_empty()
    }

    pub fn is_scratchpad(&self, id: WindowId) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|window| window.pad.is_some())
    }

    /// Only a stored window owns a name. Releasing or closing it also
    /// retires the name, even if another window reuses its slot.
    pub fn named_scratchpad(&self, name: &str) -> Option<WindowId> {
        self.pool.iter().copied().find(|id| {
            self.windows[id]
                .pad
                .as_ref()
                .is_some_and(|pad| pad.name.as_deref() == Some(name))
        })
    }

    pub fn summoned(&self) -> Option<Placement> {
        let window = *self.pool.front()?;
        let workspace = self.windows[&window].pad.as_ref()?.workspace?;
        Some(Placement { window, workspace })
    }

    pub(crate) fn scratchpad(&self, workspace: WorkspaceId) -> Option<(WindowId, Rect)> {
        let p = self.summoned().filter(|p| p.workspace == workspace)?;
        Some((p.window, self.windows[&p.window].pad.as_ref()?.bounds))
    }

    pub(crate) fn resize_scratchpad(&mut self, p: Placement, bounds: Rect) {
        assert_eq!(self.summoned(), Some(p));
        self.windows
            .get_mut(&p.window)
            .unwrap()
            .pad
            .as_mut()
            .unwrap()
            .bounds = bounds;
    }

    pub(crate) fn stash(&mut self, id: WindowId, bounds: Rect) {
        self.dismiss();
        self.store_scratchpad(id, None, bounds);
    }

    pub(crate) fn store_scratchpad(&mut self, id: WindowId, name: Option<Arc<str>>, bounds: Rect) {
        // A late first buffer must not displace a different summoned pad.
        let index = usize::from(self.summoned().is_some());
        let window = self.windows.get_mut(&id).expect("live scratchpad");
        assert!(window.pad.is_none());
        window.pad = Some(Pad {
            workspace: None,
            name,
            bounds,
        });
        self.pool.insert(index, id);
    }

    pub(crate) fn release_scratchpad(&mut self) {
        let id = self.summoned().expect("shown scratchpad").window;
        self.dismiss();
        self.pool.pop_front();
        self.windows.get_mut(&id).unwrap().pad = None;
    }

    /// Pick before dismissing. A blocked destination or cycling a single
    /// entry must not make the current pad disappear. A local hide applies
    /// even if this window last appeared here for a different reason.
    pub(crate) fn summon(
        &mut self,
        workspace: WorkspaceId,
        cycle: bool,
        target: Option<WindowId>,
    ) -> Option<Placement> {
        let space = self.visible_space(workspace)?;
        let skip = usize::from(cycle && self.summoned().is_some_and(|p| p.workspace == workspace));
        let (index, &window) = self.pool.iter().enumerate().skip(skip).find(|&(_, &id)| {
            let placement = Placement {
                window: id,
                workspace,
            };
            target.is_none_or(|window| window == id) && !space.hides(placement, &self.windows[&id])
        })?;
        self.dismiss();
        self.pool.rotate_left(index);
        self.windows
            .get_mut(&window)
            .unwrap()
            .pad
            .as_mut()
            .unwrap()
            .workspace = Some(workspace);
        self.spaces.get_mut(&workspace).unwrap().add(window);
        Some(Placement { window, workspace })
    }

    pub(crate) fn dismiss(&mut self) {
        let Some(Placement { window, workspace }) = self.summoned() else {
            return;
        };
        self.windows
            .get_mut(&window)
            .unwrap()
            .pad
            .as_mut()
            .unwrap()
            .workspace = None;
        self.spaces.get_mut(&workspace).unwrap().remove(window);
    }

    pub(super) fn dismiss_on(&mut self, workspace: WorkspaceId) {
        if self.summoned().is_some_and(|p| p.workspace == workspace) {
            self.dismiss();
        }
    }
}
