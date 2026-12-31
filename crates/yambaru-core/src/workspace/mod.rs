use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::num::NonZeroU64;
use std::rc::Rc;

use crate::geometry::Rect;
use crate::id::Ids;
use crate::{OutputId, Placement, WindowId, WorkspaceId};

mod membership;
mod outputs;
mod scratchpad;
mod terminal;

#[cfg(test)]
mod tests;

pub use outputs::SavedOutput;
use scratchpad::Pad;
use terminal::HomeSlot;

/// A temporary view participates in matching but never keeps a destination
/// alive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Subscription {
    Temporary,
    Saved,
}

/// A rejected action has no effect, including on the next allocated identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Window(WindowId),
    Workspace(WorkspaceId),
    Output(OutputId),
    NotMember(Placement),
    Suppressed(Placement),
    WrongOutput(WorkspaceId),
    DuplicateOutput,
    EmptyLabel,
    Tail,
    Index(usize),
    Exhausted,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Window(id) => write!(f, "unknown window {id:?}"),
            Self::Workspace(id) => write!(f, "unknown workspace {id:?}"),
            Self::Output(id) => write!(f, "unknown output {id:?}"),
            Self::NotMember(p) => write!(f, "no such placement {p:?}"),
            Self::Suppressed(p) => write!(f, "cannot focus suppressed placement {p:?}"),
            Self::WrongOutput(id) => write!(f, "{id:?} is not on that output"),
            Self::DuplicateOutput => f.write_str("output already present; use distinct aliases"),
            Self::EmptyLabel => f.write_str("blank name, tag or display identity"),
            Self::Tail => f.write_str("the empty tail cannot move"),
            Self::Index(index) => write!(f, "invalid insertion position {index}"),
            Self::Exhausted => f.write_str("no more identity slots"),
        }
    }
}

impl std::error::Error for Error {}

fn label(text: &str) -> Result<(), Error> {
    if text.trim().is_empty() {
        return Err(Error::EmptyLabel);
    }
    Ok(())
}

fn remember<T: Eq>(history: &mut Vec<T>, id: T) {
    history.retain(|old| *old != id);
    history.push(id);
}

/// Ordered destinations, membership and local focus for one session. All ID
/// lookups compare the complete key, including epoch and generation.
#[derive(Debug)]
pub struct Desktop {
    window_ids: Ids<WindowId>,
    space_ids: Ids<WorkspaceId>,
    output_ids: Ids<OutputId>,
    windows: BTreeMap<WindowId, Window>,
    last_minimize: u64,
    spaces: BTreeMap<WorkspaceId, Workspace>,
    tags: BTreeMap<Rc<str>, Tag>,
    sticky: BTreeMap<SavedOutput, Sticky>,
    pool: VecDeque<WindowId>,
    outputs: BTreeMap<OutputId, Head>,
    detached: Option<Head>,
    sleeping: bool,
}

#[derive(Debug)]
struct Window {
    home: WorkspaceId,
    slot: HomeSlot,
    tags: BTreeSet<Rc<str>>,
    minimized: Option<NonZeroU64>,
    pad: Option<Pad>,
    hidden: bool,
    urgent: bool,
}

#[derive(Debug, Default)]
struct Tag {
    windows: BTreeSet<WindowId>,
    subscribers: BTreeSet<WorkspaceId>,
}

// First floating request for new copies. Existing placements keep their
// own geometry and order, even when another reason for membership appears.
type Sticky = BTreeMap<WindowId, Rect>;

#[derive(Debug)]
struct Membership {
    count: usize,
    joined: u64,

    // A tag can outlive the borrowed home slot without losing membership.
    slot_join: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Ordinary,

    // Belongs to the saved display even while another head hosts it.
    Scratch,
}

#[derive(Debug)]
struct Workspace {
    output: Option<OutputId>,
    affinity: SavedOutput,
    kind: Kind,
    name: Option<Box<str>>,
    subscriptions: BTreeMap<Rc<str>, Subscription>,
    homes: usize,

    // Home, shared tags, sticky and summoned states contribute separate
    // reasons. Only transitions across zero retire a placement.
    reasons: BTreeMap<WindowId, Membership>,
    last_join: u64,
    order: Vec<WindowId>,
    focus: Vec<WindowId>,
    hidden: BTreeSet<WindowId>,
}

#[derive(Debug)]
struct Head {
    saved: SavedOutput,
    list: Vec<WorkspaceId>,
    history: Vec<WorkspaceId>,
}

impl Desktop {
    pub fn new(epoch: u64) -> Self {
        Self {
            window_ids: Ids::new(epoch),
            space_ids: Ids::new(epoch),
            output_ids: Ids::new(epoch),
            windows: BTreeMap::new(),
            last_minimize: 0,
            spaces: BTreeMap::new(),
            tags: BTreeMap::new(),
            sticky: BTreeMap::new(),
            pool: VecDeque::new(),
            outputs: BTreeMap::new(),
            detached: None,
            sleeping: false,
        }
    }

    pub fn windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.windows.keys().copied()
    }

    /// All destinations, including detached ones. Use `list` for display order.
    pub fn workspaces(&self) -> impl Iterator<Item = WorkspaceId> + '_ {
        self.spaces.keys().copied()
    }

    pub fn outputs(&self) -> impl Iterator<Item = OutputId> + '_ {
        self.outputs.keys().copied()
    }

    fn window(&mut self, id: WindowId) -> Result<&mut Window, Error> {
        self.windows.get_mut(&id).ok_or(Error::Window(id))
    }

    fn space(&mut self, id: WorkspaceId) -> Result<&mut Workspace, Error> {
        self.spaces.get_mut(&id).ok_or(Error::Workspace(id))
    }
}
