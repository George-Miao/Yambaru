use std::mem;

use super::{Desktop, Error, Window, remember};
use crate::{Placement, WindowId, WorkspaceId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HomeSlot {
    // Only the original home can accept a first-map replacement. The
    // scene also checks that this membership has never acquired a tile.
    Initial,
    Independent,
    Terminal(WindowId),
    Child(WindowId),
}

impl Window {
    pub(super) fn replaced(&self, workspace: WorkspaceId) -> bool {
        self.home == workspace && matches!(self.slot, HomeSlot::Terminal(_))
    }
}

impl Desktop {
    /// The live terminal whose home slot this child occupies. Neither
    /// window's other placements participate in the replacement.
    pub fn terminal_for(&self, child: WindowId) -> Option<WindowId> {
        match self.windows.get(&child)?.slot {
            HomeSlot::Child(terminal) => Some(terminal),
            _ => None,
        }
    }

    /// The child currently occupying this terminal's home slot, if any.
    /// Tagged copies of the terminal keep their own placements.
    pub fn replacement_for(&self, terminal: WindowId) -> Option<WindowId> {
        match self.windows.get(&terminal)?.slot {
            HomeSlot::Terminal(child) => Some(child),
            _ => None,
        }
    }

    pub(crate) fn replaced(&self, p: Placement) -> bool {
        self.windows
            .get(&p.window)
            .is_some_and(|w| w.replaced(p.workspace))
    }

    pub(crate) fn independent_home(&self, p: Placement) -> bool {
        self.windows.get(&p.window).is_some_and(|window| {
            window.home == p.workspace
                && matches!(window.slot, HomeSlot::Initial | HomeSlot::Independent)
                && window.pad.is_none()
                && !self
                    .sticky
                    .values()
                    .any(|group| group.contains_key(&p.window))
        })
    }

    pub(crate) fn pair_terminal(&mut self, source: Placement, child: WindowId) -> bool {
        let Placement {
            window: terminal,
            workspace,
        } = source;
        let target = Placement {
            window: child,
            workspace,
        };
        if child == terminal
            || !self.independent_home(target)
            || self.windows[&child].slot != HomeSlot::Initial
            || !self.is_visible(target)
        {
            return false;
        }
        self.windows.get_mut(&terminal).unwrap().slot = HomeSlot::Terminal(child);
        self.windows.get_mut(&child).unwrap().slot = HomeSlot::Child(terminal);
        remember(&mut self.spaces.get_mut(&workspace).unwrap().focus, child);
        true
    }

    /// End the pairing before removing either home. A failed move must
    /// never reach here. The surviving window keeps its own local history.
    pub(super) fn release_home(&mut self, id: WindowId) -> Result<bool, Error> {
        let window = self.windows.get_mut(&id).ok_or(Error::Window(id))?;
        let home = window.home;
        let slot = mem::replace(&mut window.slot, HomeSlot::Independent);
        let peer = match slot {
            HomeSlot::Initial | HomeSlot::Independent => return Ok(false),
            HomeSlot::Terminal(child) => child,
            HomeSlot::Child(terminal) => terminal,
        };
        // The terminal may outrank the active member in the saved history
        // even though the child was hidden or minimized before it left.
        let focus = match slot {
            HomeSlot::Child(terminal) => self
                .focused(home)
                .map(|current| if current == id { terminal } else { current }),
            _ => None,
        };
        self.windows.get_mut(&peer).expect("paired home").slot = HomeSlot::Independent;
        if let Some(window) = focus
            && self.focused(home) != focus
            && self.allows(Placement {
                window,
                workspace: home,
            })
        {
            remember(&mut self.spaces.get_mut(&home).unwrap().focus, window);
        }
        Ok(true)
    }
}
