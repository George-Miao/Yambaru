//! A desktop event always replaces the entire preceding snapshot. Revisions
//! belong to this stream alone; keys are meaningful only within its epoch.
//! Providers must stop at the first excess item and call
//! [`crate::Handle::reject_desktop`] rather than publishing a partial list.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

pub use crate::native::MAX_OUTPUTS;

/// Totals across all heads, including repeated memberships and labels.
pub const MAX_WORKSPACES: usize = 512;
pub const MAX_PLACEMENTS: usize = 2048;
/// Includes workspace subscriptions and tags on every placement.
pub const MAX_TAGS: usize = 4096;
/// UTF-8 bytes across all connectors, subscriptions and tags.
pub const MAX_BYTES: usize = 65536;
/// UTF-8 bytes per string.
pub const MAX_NAME: usize = 255;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    pub epoch: u64,
    pub revision: u64,
    pub state: Rc<State>,
}

/// A session-local output, workspace or window identity, scoped by its kind.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct Key {
    pub slot: u32,
    pub generation: u32,
}

/// An empty state also serves as a complete redaction.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct State {
    pub outputs: Vec<Output>,

    /// Confirmed keyboard output, never inferred from output order.
    pub keyboard: Option<Key>,

    /// Manual idle suppression, not a claim about application inhibitors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub presenting: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Output {
    pub key: Key,
    pub connector: String,

    /// Last confirmed presentation, absent until a workspace is visible.
    pub displayed: Option<View>,

    /// Policy order, including the empty tail. Not a visibility claim.
    pub workspaces: Vec<Workspace>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct View {
    pub workspace: Key,
    pub layout: Layout,
    pub overview: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    Scroll,
    Vertical,
    MasterStack,
    Grid,
    Monocle,
    Split,
    Deck,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Workspace {
    pub key: Key,

    /// Policy layout. Use [`View::layout`] for the displayed layout.
    pub layout: Layout,

    pub subscriptions: Vec<String>,
    pub placements: Vec<Placement>,
}

/// Ordered policy membership within a workspace. Visibility, control, focus
/// and tab position describe the confirmed view, never a pending transfer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Placement {
    pub window: Key,
    pub home: bool,
    pub tags: Vec<String>,
    pub urgent: bool,

    /// Policy state shared by all copies. The previous image can still be
    /// on screen until the replacement frame is presented.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minimized: bool,

    /// Workspace-local policy, independent of confirmed visibility.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always_on_top: bool,

    /// Membership across workspaces on this output, independent of home and
    /// tags.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sticky: bool,

    /// Pool membership shared by all copies, including the summoned one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratchpad: bool,

    /// The placement selected for summoning, not proof of presentation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summoned: bool,

    pub displayed: bool,
    pub controller: bool,
    pub focused: bool,

    /// Only the active placement in a displayed tabbed group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<Tab>,
}

/// One-based position among the group's mapped tiles.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Tab {
    pub position: u32,
    pub count: u32,
}

impl State {
    // Even at six JSON bytes per input byte, the strings leave over 630 KiB
    // for bounded arrays, keys and the reply envelope. Never serialize a
    // partial or internally inconsistent inventory.
    pub(crate) fn fits(&self) -> bool {
        if self.outputs.len() > MAX_OUTPUTS || self.presenting && self.outputs.is_empty() {
            return false;
        }
        let mut outputs = HashSet::new();
        let mut workspaces = HashSet::new();
        let mut windows = HashMap::<u32, Window>::new();
        let mut remaining = MAX_PLACEMENTS;
        let mut labels = Labels {
            tags: MAX_TAGS,
            bytes: MAX_BYTES,
        };
        let mut focused = false;
        let mut keyboard = None;
        for output in &self.outputs {
            if output.key.generation == 0
                || !outputs.insert(output.key.slot)
                || !labels.name(&output.connector)
                || output.workspaces.len() > MAX_WORKSPACES - workspaces.len()
            {
                return false;
            }
            let active = output.displayed.map(|view| view.workspace);
            // Strips may have several tabbed columns. A deck has only one
            // stack, even while a new layout is waiting for its first flip.
            let mut tabs = match output.displayed.map(|view| view.layout) {
                Some(Layout::Scroll | Layout::Vertical) => MAX_PLACEMENTS,
                Some(Layout::Deck) => 1,
                _ => 0,
            };
            if active.is_some() && self.keyboard == Some(output.key) {
                keyboard = self.keyboard;
            }
            let mut found = false;
            for workspace in &output.workspaces {
                if workspace.key.generation == 0
                    || !workspaces.insert(workspace.key.slot)
                    || !labels.take(&workspace.subscriptions)
                    || workspace.placements.len() > remaining
                {
                    return false;
                }
                remaining -= workspace.placements.len();
                let current = active == Some(workspace.key);
                found |= current;
                let visible = current && output.displayed.is_some_and(|view| !view.overview);
                for placement in &workspace.placements {
                    if let Some(tab) = placement.tab {
                        if !placement.displayed
                            || tabs == 0
                            || !(2..=MAX_PLACEMENTS as u32).contains(&tab.count)
                            || !(1..=tab.count).contains(&tab.position)
                        {
                            return false;
                        }
                        tabs -= 1;
                    }
                    if !labels.take(&placement.tags)
                        || placement.displayed && !visible
                        || placement.controller && !placement.displayed
                        || placement.focused
                            && (!placement.controller
                                || focused
                                || self.keyboard != Some(output.key))
                    {
                        return false;
                    }
                    focused |= placement.focused;
                    let window = windows.entry(placement.window.slot).or_default();
                    if !window.insert(workspace.key, placement) {
                        return false;
                    }
                }
            }
            if active.is_some() && !found {
                return false;
            }
        }
        keyboard == self.keyboard
    }
}

#[derive(Default)]
struct Window {
    generation: Option<u32>,
    last: Option<Key>,
    home: bool,
    controlled: bool,
}

impl Window {
    fn insert(&mut self, workspace: Key, placement: &Placement) -> bool {
        let generation = placement.window.generation;
        if generation == 0
            || *self.generation.get_or_insert(generation) != generation
            || self.last == Some(workspace)
            || self.home && placement.home
            || self.controlled && placement.controller
        {
            return false;
        }
        self.last = Some(workspace);
        self.home |= placement.home;
        self.controlled |= placement.controller;
        true
    }
}

struct Labels {
    tags: usize,
    bytes: usize,
}

impl Labels {
    fn name(&mut self, name: &str) -> bool {
        if name.len() > MAX_NAME || name.len() > self.bytes || name.trim().is_empty() {
            return false;
        }
        self.bytes -= name.len();
        true
    }

    fn take(&mut self, tags: &[String]) -> bool {
        if tags.len() > self.tags {
            return false;
        }
        self.tags -= tags.len();
        tags.iter().all(|tag| self.name(tag))
    }
}
