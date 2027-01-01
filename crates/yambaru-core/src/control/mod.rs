//! One interaction target per visible window. Reconcile a complete scene after
//! each desktop or layout change, before routing input against that scene.
//! Popups and dialogs use the parent's target, never a separate controller.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use crate::geometry::{Rect, Scale, Size};
use crate::{Desktop, OutputId, Placement, WindowId, WorkspaceId};

/// Input and grabs refer to a placement on a particular output generation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Target {
    pub placement: Placement,
    pub output: OutputId,
}

/// Identity of the output's preferred color description, not a color transform.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ColorKey(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Content {
    /// Request an initial or usable buffer. No input or output membership.
    Provisional,
    /// Committed content whose fitted projection intersects the clip.
    Mapped,
}

/// A solved slot and its clip in logical coordinates. Omit fully clipped
/// content rather than treating it as provisional. Fitting belongs to
/// presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct View {
    pub target: Target,
    pub content: Content,
    /// One-based position and group size for the visible tab only.
    pub tab: Option<(u32, u32)>,
    pub slot: Rect,
    pub clip: Rect,
    pub scale: Scale,
    pub color: ColorKey,
}

impl View {
    fn feedback(&self) -> Feedback {
        Feedback {
            target: self.target,
            size: self.slot.size,
            scale: self.scale,
            color: self.color,
        }
    }

    pub(crate) fn clipped(mut self, desktop: &Desktop) -> Option<Self> {
        let Target { placement, output } = self.target;
        if desktop.output(placement.workspace) != Some(output) || !desktop.is_visible(placement) {
            return None;
        }
        self.clip = self.slot.intersection(self.clip)?;
        let pixels = self.scale.pixels(self.clip);
        (pixels.left < pixels.right && pixels.top < pixels.bottom).then_some(self)
    }
}

/// The sole client-facing size, preferred scale and color for a window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Feedback {
    pub target: Target,
    pub size: Size,
    pub scale: Scale,
    pub color: ColorKey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Owner,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Transfer {
    Applied,
    Deferred,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Click {
    Forward,
    Consume,
    Reject,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Grab {
    Pointer,
    Drag,
    Modal,
    /// The active strip, not a window under the pointer.
    Pan,
}

/// An old completion cannot end a later grab, even on the same target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GrabId {
    window: Option<WindowId>,
    workspace: WorkspaceId,
    output: OutputId,
    kind: Grab,
    serial: u64,
}

impl GrabId {
    pub fn target(self) -> Option<Target> {
        Some(Target {
            placement: Placement {
                window: self.window?,
                workspace: self.workspace,
            },
            output: self.output,
        })
    }

    pub fn workspace(self) -> WorkspaceId {
        self.workspace
    }

    pub fn output(self) -> OutputId {
        self.output
    }

    pub fn kind(self) -> Grab {
        self.kind
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    Cancelled(GrabId),
    Leave(WindowId, OutputId),
    Enter(WindowId, OutputId),
}

/// A mapped target in one uninterrupted membership. Compare this to the
/// token on a presented layer before routing a hit after a batched change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lifetime {
    target: Target,
    joined: u64,
}

impl Lifetime {
    pub fn target(self) -> Target {
        self.target
    }

    /// A page can be painted while inactive, but not after suppression,
    /// removal or reassignment. This token never grants input by itself.
    pub fn eligible(desktop: &Desktop, target: Target) -> Option<Self> {
        let placement = target.placement;
        if desktop.output(placement.workspace) != Some(target.output) || !desktop.allows(placement)
        {
            return None;
        }
        Some(Self {
            target,
            joined: desktop.joined(placement)?,
        })
    }

    /// The same uninterrupted placement, possibly on a replacement output.
    /// This does not authorize input: check the current owner and its
    /// presentation separately.
    pub fn same_membership(self, other: Self) -> bool {
        self.target.placement == other.target.placement && self.joined == other.joined
    }

    /// A hidden placement can still be the same member after output
    /// replacement. Membership by itself never authorizes interaction.
    pub fn still_joined(self, desktop: &Desktop) -> bool {
        desktop.joined(self.target.placement) == Some(self.joined)
    }

    /// Identity behind a borrowed home, even while its output is unplugged.
    /// The output here is historical: only a fresh owner frame grants input.
    pub fn covered_terminal(self, desktop: &Desktop) -> Option<Self> {
        let Target {
            output,
            mut placement,
        } = self.target;
        if !self.still_joined(desktop)
            || desktop.home(placement.window) != Some(placement.workspace)
        {
            return None;
        }
        placement.window = desktop.terminal_for(placement.window)?;
        Some(Self {
            target: Target { output, placement },
            joined: desktop.joined(placement)?,
        })
    }

    pub(crate) fn member(self, desktop: &Desktop) -> bool {
        let Target { placement, output } = self.target;
        desktop.output(placement.workspace) == Some(output) && self.still_joined(desktop)
    }

    pub(crate) fn current(self, desktop: &Desktop) -> bool {
        self.member(desktop) && desktop.is_visible(self.target.placement)
    }
}

#[derive(Debug)]
struct Projection {
    view: View,
    joined: u64,
    seen: bool,
}

#[derive(Debug, Default)]
struct Window {
    owner: Option<Target>,
    // Seat selection lasts exactly as long as this uninterrupted owner.
    selected: bool,
    provisional: Option<Feedback>,
    // Mark views as they arrive, then sweep unseen outputs. A workspace change
    // on the same output must not cause a spurious leave/enter pair.
    views: BTreeMap<OutputId, Projection>,
    recent: Vec<(WorkspaceId, u64)>,

    // An automatically promoted copy yields to the same home slot when
    // the viewer leaves. Explicit control of the copy ends this preference.
    displaced: Option<(WorkspaceId, u64)>,
}

impl Window {
    fn view(&self, target: Target) -> Option<&View> {
        let view = &self.views.get(&target.output)?.view;
        (view.target == target).then_some(view)
    }

    fn select(&mut self, target: Target) {
        self.owner = Some(target);
        let workspace = target.placement.workspace;
        self.recent.retain(|&(id, _)| id != workspace);
        self.recent
            .push((workspace, self.views[&target.output].joined));
    }

    fn rank(&self, target: Target, home: WorkspaceId) -> (bool, usize, WorkspaceId) {
        let workspace = target.placement.workspace;
        let age = self
            .recent
            .iter()
            .rev()
            .position(|&(id, _)| id == workspace);
        (workspace != home, age.unwrap_or(usize::MAX), workspace)
    }

    fn propose(&mut self, view: View, home: WorkspaceId) {
        if self
            .provisional
            .is_none_or(|current| self.rank(view.target, home) < self.rank(current.target, home))
        {
            self.provisional = Some(view.feedback());
        }
    }

    fn elect(&mut self, desktop: &Desktop, window: WindowId, home: WorkspaceId) {
        if let Some((workspace, slot)) = self.displaced
            && desktop.replacement_for(window).is_none()
        {
            let source = Placement { window, workspace };
            if home != workspace
                || desktop.slot_join(source) != Some(slot)
                || desktop.focused(home) != Some(window)
            {
                self.displaced = None;
            } else if let Some(output) = desktop.output(home)
                && self
                    .view(Target {
                        placement: source,
                        output,
                    })
                    .is_some()
            {
                // Re-run the ordinary home-first election only when the
                // returning placement can paint, possibly on a new head.
                self.displaced = None;
                self.owner = None;
            }
        }
        if let Some(owner) = self.owner {
            if self.view(owner).is_some() {
                return;
            }
            if desktop.replaced(owner.placement) {
                self.displaced = desktop.slot_join(owner.placement).map(|slot| (home, slot));
            }
        }
        self.owner = None;
        self.selected = false;
        let best = self
            .views
            .values()
            .map(|projection| projection.view.target)
            .min_by_key(|&target| self.rank(target, home));
        if let Some(target) = best {
            self.select(target);
        }
    }
}

/// Do not replay an approval if either the requested placement or the
/// controller it would displace has been retired.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Request {
    destination: Lifetime,
    owner: Lifetime,
}

#[derive(Debug)]
struct Capture {
    id: GrabId,
    pending: Option<Request>,
}

/// Control policy for one seat. Consumed buttons outlive their original target.
#[derive(Debug, Default)]
pub struct Control {
    windows: BTreeMap<WindowId, Window>,
    consumed: BTreeSet<u32>,
    grab: Option<Capture>,
    serial: u64,
}

impl Control {
    /// Replace all views. Output changes include previews, independent of which
    /// view controls the client. Resolve a lost grab before selecting
    /// successors.
    pub fn reconcile(
        &mut self,
        desktop: &Desktop,
        views: impl IntoIterator<Item = View>,
    ) -> Vec<Change> {
        // Only a scene solve has enough pre-cull evidence to carry a reveal.
        self.command();
        self.reconcile_scene(desktop, views)
    }

    pub(crate) fn reconcile_scene(
        &mut self,
        desktop: &Desktop,
        views: impl IntoIterator<Item = View>,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        for (&window, state) in &mut self.windows {
            state.provisional = None;
            state.recent.retain(|&(workspace, joined)| {
                desktop.joined(Placement { window, workspace }) == Some(joined)
            });
            state.owner = state.owner.filter(|target| {
                state
                    .recent
                    .last()
                    .is_some_and(|&(workspace, _)| workspace == target.placement.workspace)
            });
        }
        for view in views {
            let Some(view) = view.clipped(desktop) else {
                continue;
            };
            let Target { placement, output } = view.target;
            let window = self.windows.entry(placement.window).or_default();
            if view.content == Content::Provisional {
                if let Some(home) = desktop.home(placement.window) {
                    window.propose(view, home);
                }
                continue;
            }
            let projection = Projection {
                view,
                joined: desktop
                    .joined(placement)
                    .expect("visible placement is a member"),
                seen: true,
            };
            if window.views.insert(output, projection).is_none() {
                changes.push(Change::Enter(placement.window, output));
            }
        }
        for (&id, window) in &mut self.windows {
            window.views.retain(|&output, projection| {
                if mem::take(&mut projection.seen) {
                    return true;
                }
                changes.push(Change::Leave(id, output));
                false
            });
        }

        if let Some(mut grab) = self.grab.take() {
            let live = match grab.id.target() {
                Some(target) => self.role(target) == Some(Role::Owner),
                None => {
                    !desktop.sleeping() && desktop.active(grab.id.output) == Some(grab.id.workspace)
                }
            };
            if live {
                grab.pending = grab
                    .pending
                    .filter(|request| self.request(request.destination.target) == Some(*request));
                self.grab = Some(grab);
            } else {
                changes.insert(0, Change::Cancelled(grab.id));
            }
        }
        self.windows.retain(|&window, state| {
            let Some(home) = desktop.home(window) else {
                return false;
            };
            state.elect(desktop, window, home);
            state.provisional.is_some() || !state.recent.is_empty()
        });
        changes
    }

    /// A failed solve also invalidates a background grab, even though an
    /// empty set of mapped views can be valid for an empty workspace.
    pub(crate) fn withdraw(&mut self, desktop: &Desktop) -> Vec<Change> {
        let grab = self.grab.take();
        let mut changes = self.reconcile(desktop, []);
        if let Some(grab) = grab {
            changes.insert(0, Change::Cancelled(grab.id));
        }
        changes
    }

    pub fn owner(&self, window: WindowId) -> Option<Target> {
        self.windows.get(&window)?.owner
    }

    /// Only a mapped owner drives feedback. Without a mapped view a size
    /// proposal can request a usable buffer, but grants no interaction rights.
    pub fn feedback(&self, window: WindowId) -> Option<Feedback> {
        let state = self.windows.get(&window)?;
        match state.owner {
            Some(target) => state.view(target).map(View::feedback),
            None => state.provisional,
        }
    }

    pub fn view(&self, target: Target) -> Option<View> {
        self.windows
            .get(&target.placement.window)?
            .view(target)
            .copied()
    }

    pub fn lifetime(&self, target: Target) -> Option<Lifetime> {
        let window = self.windows.get(&target.placement.window)?;
        let projection = window.views.get(&target.output)?;
        (projection.view.target == target).then_some(Lifetime {
            target,
            joined: projection.joined,
        })
    }

    /// An explicit transfer can use the fit of an already presented copy.
    /// Automatic re-election, even of that same copy, cannot reuse it.
    pub fn selected(&self, member: Lifetime) -> bool {
        let target = member.target;
        self.windows
            .get(&target.placement.window)
            .is_some_and(|state| {
                state.selected
                    && state.owner == Some(target)
                    && state.recent.last() == Some(&(target.placement.workspace, member.joined))
            })
    }

    pub fn role(&self, target: Target) -> Option<Role> {
        let state = self.windows.get(&target.placement.window)?;
        state.view(target)?;
        Some(if state.owner == Some(target) {
            Role::Owner
        } else {
            Role::Preview
        })
    }

    pub fn outputs(&self, window: WindowId) -> impl Iterator<Item = OutputId> {
        self.windows
            .get(&window)
            .into_iter()
            .flat_map(|state| state.views.keys().copied())
    }

    /// A seat command supersedes pending focus. Automatic owner election is
    /// not a command, even when it promotes a preview on another head.
    pub(crate) fn command(&mut self) {
        self.serial = self.serial.checked_add(1).expect("seat serial exhausted");
    }

    fn claim(&mut self, window: WindowId) {
        self.windows
            .get_mut(&window)
            .expect("mapped target")
            .displaced = None;
    }

    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }

    fn request(&self, target: Target) -> Option<Request> {
        Some(Request {
            destination: self.lifetime(target)?,
            owner: self.lifetime(self.owner(target.placement.window)?)?,
        })
    }

    /// Only refocusing the captured target withdraws the deferred request.
    /// Another window's owner is still a keyboard transfer. A strip pan has
    /// no client anchor, so it cannot authorize a deferred transfer.
    pub fn keyboard(&mut self, target: Target) -> Transfer {
        if let Some(id) = self.grab() {
            let Some(anchor) = id.target() else {
                return Transfer::Rejected;
            };
            let Some(request) = self.request(target) else {
                return Transfer::Rejected;
            };
            let grab = self.grab.as_mut().unwrap();
            grab.pending = (anchor != target).then_some(request);
            return if grab.pending.is_some() {
                Transfer::Deferred
            } else {
                Transfer::Applied
            };
        }
        let Some(state) = self.windows.get_mut(&target.placement.window) else {
            return Transfer::Rejected;
        };
        if state.view(target).is_none() {
            return Transfer::Rejected;
        }
        state.displaced = None;
        state.selected = true;
        if state.owner != Some(target) {
            state.select(target);
        }
        self.command();
        Transfer::Applied
    }

    /// Pair a compositor-only press (e.g. on the background) with its release.
    /// Call only when no client owns this button.
    pub fn consume(&mut self, button: u32) {
        self.consumed.insert(button);
    }

    /// A new shell gesture must wait for every compositor-owned release.
    pub fn has_consumed(&self) -> bool {
        !self.consumed.is_empty()
    }

    /// Filter duplicate downs even when there is no longer a hit target.
    pub fn consumed(&self, button: u32) -> bool {
        self.consumed.contains(&button)
    }

    /// Only for full seat cancellation, when old presses will never be
    /// released. Losing a target must preserve the paired release.
    pub fn clear_consumed(&mut self) {
        self.consumed.clear();
    }

    /// Route a hit on the presented surface. A preview click is never replayed,
    /// including repeated presses after the preview has become interactive.
    pub fn press(&mut self, target: Target, button: u32) -> Click {
        if self.consumed(button) {
            return Click::Consume;
        }
        match self.role(target) {
            None => Click::Reject,
            Some(Role::Owner) => {
                self.claim(target.placement.window);
                self.command();
                Click::Forward
            }
            Some(Role::Preview) => {
                self.consume(button);
                self.keyboard(target);
                Click::Consume
            }
        }
    }

    /// A release belongs to the button, not to the current hit or window.
    pub fn release(&mut self, button: u32) -> Click {
        if self.consumed.remove(&button) {
            Click::Consume
        } else {
            Click::Forward
        }
    }

    pub fn grab(&self) -> Option<GrabId> {
        Some(self.grab.as_ref()?.id)
    }

    pub fn begin_grab(&mut self, target: Target, kind: Grab) -> Option<GrabId> {
        if kind == Grab::Pan || self.role(target) != Some(Role::Owner) {
            return None;
        }
        self.capture(
            Some(target.placement.window),
            target.placement.workspace,
            target.output,
            kind,
        )
    }

    pub fn begin_pan(&mut self, desktop: &Desktop, output: OutputId) -> Option<GrabId> {
        if desktop.sleeping() {
            return None;
        }
        self.capture(None, desktop.active(output)?, output, Grab::Pan)
    }

    fn capture(
        &mut self,
        window: Option<WindowId>,
        workspace: WorkspaceId,
        output: OutputId,
        kind: Grab,
    ) -> Option<GrabId> {
        if self.grab.is_some() {
            return None;
        }
        if let Some(window) = window {
            self.claim(window);
        }
        self.command();
        let id = GrabId {
            window,
            workspace,
            output,
            kind,
            serial: self.serial,
        };
        self.grab = Some(Capture { id, pending: None });
        Some(id)
    }

    /// Destination to focus only if ending the current grab applies a transfer.
    pub fn pending(&self) -> Option<Target> {
        Some(self.grab.as_ref()?.pending?.destination.target)
    }

    /// Apply a still-visible deferred request once. A stale completion or a
    /// grab without a pending transfer has no transfer result.
    pub fn end_grab(&mut self, id: GrabId) -> Option<Transfer> {
        if self.grab.as_ref()?.id != id {
            return None;
        }
        let request = self.grab.take()?.pending?;
        Some(self.keyboard(request.destination.target))
    }
}

#[cfg(test)]
mod tests;
