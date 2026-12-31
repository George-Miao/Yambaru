use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::rc::Rc;

use super::{
    Desktop, Error, HomeSlot, Membership, Sticky, Subscription, Window, Workspace, label, remember,
};
use crate::geometry::Rect;
use crate::{OutputId, Placement, WindowId, WorkspaceId};

fn next_join(last: &mut u64) -> u64 {
    *last = last
        .checked_add(1)
        .expect("workspace join serial exhausted");
    *last
}

impl Workspace {
    pub(super) fn add(&mut self, window: WindowId) {
        self.reasons
            .entry(window)
            .and_modify(|member| member.count += 1)
            .or_insert_with(|| {
                let joined = next_join(&mut self.last_join);
                self.order.push(window);
                Membership {
                    count: 1,
                    joined,
                    slot_join: joined,
                }
            });
    }

    // A surviving membership gets an ordinary tile, never a second
    // occupant of the borrowed slot. Local hides and tags survive.
    fn retire_slot(&mut self, window: WindowId) {
        if let Some(member) = self.reasons.get_mut(&window) {
            member.slot_join = next_join(&mut self.last_join);
        }
    }

    fn remove_reason(&mut self, window: WindowId) -> bool {
        let member = self.reasons.get_mut(&window).expect("matched placement");
        member.count -= 1;
        if member.count != 0 {
            return false;
        }
        self.reasons.remove(&window);
        true
    }

    fn forget(&mut self, window: WindowId) {
        self.order.retain(|&id| id != window);
        self.focus.retain(|&id| id != window);
    }

    pub(super) fn remove(&mut self, window: WindowId) {
        if self.remove_reason(window) {
            self.forget(window);
        }
    }

    /// Sticky reasons follow the current host, not the saved affinity of
    /// a workspace borrowed after unplug. Never inherit a donor's overlay.
    pub(super) fn rehost(
        &mut self,
        output: Option<OutputId>,
        old: Option<&Sticky>,
        new: Option<&Sticky>,
    ) {
        if let Some(old) = old {
            let mut removed = false;
            for &window in old.keys() {
                removed |= self.remove_reason(window);
            }
            if removed {
                self.retain_members();
            }
        }
        self.output = output;
        if let Some(new) = new {
            for &window in new.keys() {
                self.add(window);
            }
        }
    }

    fn retain_members(&mut self) {
        self.order.retain(|id| self.reasons.contains_key(id));
        self.focus.retain(|id| self.reasons.contains_key(id));
    }

    pub(super) fn hides(&self, p: Placement, window: &Window) -> bool {
        window.hidden || self.hidden.contains(&p.window) || window.replaced(p.workspace)
    }

    fn allows(&self, p: Placement, window: &Window) -> bool {
        window.minimized.is_none()
            && window
                .pad
                .as_ref()
                .is_none_or(|pad| pad.workspace == Some(p.workspace))
            && !self.hides(p, window)
    }
}

impl Desktop {
    pub fn home(&self, window: WindowId) -> Option<WorkspaceId> {
        Some(self.windows.get(&window)?.home)
    }

    fn sticky_bounds(&self, placement: Placement) -> Option<Rect> {
        if self.sticky.is_empty() {
            return None;
        }
        let saved = self.saved(self.output(placement.workspace)?)?;
        self.sticky.get(saved)?.get(&placement.window).copied()
    }

    pub fn is_sticky(&self, placement: Placement) -> bool {
        self.sticky_bounds(placement).is_some()
    }

    /// Seed only newly materialized sticky-only placements. Homes and
    /// matching tags retain their normal tiling behavior and local bounds.
    pub(crate) fn sticky_seed(&self, placement: Placement) -> Option<Rect> {
        let bounds = self.sticky_bounds(placement)?;
        (self.spaces[&placement.workspace].reasons[&placement.window].count == 1).then_some(bounds)
    }

    pub(crate) fn set_sticky(&mut self, p: Placement, bounds: Option<Rect>) -> Result<(), Error> {
        let output = self
            .member(p)?
            .output
            .ok_or(Error::WrongOutput(p.workspace))?;
        if self.is_sticky(p) == bounds.is_some() {
            return Ok(());
        }
        let head = &self.outputs[&output];
        if let Some(request) = bounds {
            self.sticky
                .entry(head.saved.clone())
                .or_default()
                .insert(p.window, request);
            for id in &head.list {
                self.spaces.get_mut(id).unwrap().add(p.window);
            }
        } else {
            let group = self.sticky.get_mut(&head.saved).expect("sticky output");
            group.remove(&p.window);
            if group.is_empty() {
                self.sticky.remove(&head.saved);
            }
            for id in &head.list {
                self.spaces.get_mut(id).unwrap().remove(p.window);
            }
        }
        Ok(())
    }

    /// Explicit shares in label order, independent of current subscribers.
    pub fn tags(&self, window: WindowId) -> impl Iterator<Item = &str> {
        self.windows
            .get(&window)
            .into_iter()
            .flat_map(|window| window.tags.iter().map(AsRef::as_ref))
    }

    /// All current subscriptions in label order, including unmatched views.
    pub fn subscriptions(
        &self,
        workspace: WorkspaceId,
    ) -> impl Iterator<Item = (&str, Subscription)> {
        self.subscription_keys(workspace)
            .map(|(tag, mode)| (tag.as_ref(), mode))
    }

    /// Delayed presentation can retain a label without copying the string.
    pub(crate) fn subscription_keys(
        &self,
        workspace: WorkspaceId,
    ) -> impl Iterator<Item = (&Rc<str>, Subscription)> {
        self.spaces
            .get(&workspace)
            .into_iter()
            .flat_map(|space| space.subscriptions.iter().map(|(tag, &mode)| (tag, mode)))
    }

    /// Attention belongs to the live window, not to any one of its placements.
    pub fn urgent(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|window| window.urgent)
    }

    /// Record a request for attention. Only the seat adapter can confirm actual
    /// keyboard focus and clear it; local workspace focus is not confirmation.
    pub fn set_urgent(&mut self, id: WindowId, urgent: bool) -> Result<(), Error> {
        self.window(id)?.urgent = urgent;
        Ok(())
    }

    /// All placements, in insertion order, including suppressed references.
    pub fn members(&self, workspace: WorkspaceId) -> impl Iterator<Item = WindowId> + '_ {
        self.spaces
            .get(&workspace)
            .into_iter()
            .flat_map(|space| space.order.iter().copied())
    }

    pub fn is_member(&self, placement: Placement) -> bool {
        self.joined(placement).is_some()
    }

    /// Stable across suppression and overlapping membership reasons, unlike
    /// leaving and rejoining the same workspace between two policy solves.
    pub(crate) fn joined(&self, placement: Placement) -> Option<u64> {
        let space = self.spaces.get(&placement.workspace)?;
        Some(space.reasons.get(&placement.window)?.joined)
    }

    pub(crate) fn slot_join(&self, placement: Placement) -> Option<u64> {
        let space = self.spaces.get(&placement.workspace)?;
        Some(space.reasons.get(&placement.window)?.slot_join)
    }

    pub(crate) fn last_join(&self, workspace: WorkspaceId) -> u64 {
        self.spaces[&workspace].last_join
    }

    /// Would this pair pass suppression if it were a member? Local hides can
    /// outlive a tag match. This checks neither output visibility nor sleep.
    pub(crate) fn allows(&self, p: Placement) -> bool {
        let Some(space) = self.spaces.get(&p.workspace) else {
            return false;
        };
        self.windows
            .get(&p.window)
            .is_some_and(|window| space.allows(p, window))
    }

    /// Local layout candidates, whether or not the workspace is on screen.
    pub fn eligible(&self, workspace: WorkspaceId) -> impl Iterator<Item = WindowId> + '_ {
        self.spaces
            .get(&workspace)
            .into_iter()
            .flat_map(move |space| {
                space.order.iter().copied().filter(move |&window| {
                    space.allows(Placement { workspace, window }, &self.windows[&window])
                })
            })
    }

    /// Candidates for presentation on active, awake outputs. A layout may
    /// further clip a candidate out of the presented frame.
    pub fn visible(&self) -> impl Iterator<Item = Placement> + '_ {
        self.outputs()
            .filter(|_| !self.sleeping())
            .filter_map(|id| self.active(id))
            .flat_map(|workspace| {
                self.eligible(workspace)
                    .map(move |window| Placement { window, workspace })
            })
    }

    pub(super) fn visible_space(&self, workspace: WorkspaceId) -> Option<&Workspace> {
        let space = self.spaces.get(&workspace)?;
        (!self.sleeping() && self.active(space.output?) == Some(workspace)).then_some(space)
    }

    pub fn is_visible(&self, p: Placement) -> bool {
        self.visible_space(p.workspace).is_some_and(|space| {
            space.reasons.contains_key(&p.window) && space.allows(p, &self.windows[&p.window])
        })
    }

    pub fn open(&mut self, home: WorkspaceId) -> Result<WindowId, Error> {
        self.window_ids.check()?;
        self.consume_tail(home)?;
        let id = self.window_ids.issue();
        self.windows.insert(
            id,
            Window {
                home,
                slot: HomeSlot::Initial,
                tags: BTreeSet::new(),
                minimized: None,
                pad: None,
                hidden: false,
                urgent: false,
            },
        );
        let space = self.spaces.get_mut(&home).expect("validated home");
        space.homes += 1;
        space.add(id);
        Ok(id)
    }

    /// Move only the home contribution. Neither tags nor local hide decisions
    /// follow it.
    pub fn move_home(&mut self, window: WindowId, home: WorkspaceId) -> Result<(), Error> {
        let old = self.window(window)?.home;
        if old == home {
            return Ok(());
        }
        self.consume_tail(home)?;
        let paired = self.release_home(window)?;
        self.windows
            .get_mut(&window)
            .expect("validated window")
            .home = home;
        let from = self.spaces.get_mut(&old).expect("live home");
        from.homes -= 1;
        from.remove(window);
        if paired {
            from.retire_slot(window);
        }
        let to = self.spaces.get_mut(&home).expect("validated home");
        to.homes += 1;
        to.add(window);
        self.prune(old);
        Ok(())
    }

    pub(crate) fn cancel_replacement(&mut self, child: WindowId) {
        let home = self.windows[&child].home;
        self.release_home(child).expect("live replacement");
        self.spaces.get_mut(&home).unwrap().retire_slot(child);
    }

    /// Remove every reference, even local hides whose tag no longer matches.
    pub fn close(&mut self, window: WindowId) -> Result<(), Error> {
        self.release_home(window)?;
        let closed = self.windows.remove(&window).expect("validated window");
        self.window_ids.release(window);
        if closed.pad.is_some() {
            self.pool.retain(|&id| id != window);
        }
        self.sticky.retain(|_, windows| {
            windows.remove(&window);
            !windows.is_empty()
        });
        for tag in closed.tags {
            self.tags
                .get_mut(&tag)
                .expect("indexed tag")
                .windows
                .remove(&window);
            self.prune_tag(&tag);
        }
        for space in self.spaces.values_mut() {
            space.hidden.remove(&window);
            if space.reasons.remove(&window).is_some() {
                space.forget(window);
            }
        }
        self.spaces.get_mut(&closed.home).expect("live home").homes -= 1;
        self.prune(closed.home);
        Ok(())
    }

    fn tag(&mut self, name: &str) -> Rc<str> {
        if let Some((key, _)) = self.tags.get_key_value(name) {
            return Rc::clone(key);
        }
        let key = Rc::from(name);
        self.tags.insert(Rc::clone(&key), Default::default());
        key
    }

    fn prune_tag(&mut self, name: &str) {
        let tag = &self.tags[name];
        if tag.windows.is_empty() && tag.subscribers.is_empty() {
            self.tags.remove(name);
        }
    }

    pub fn share(&mut self, window: WindowId, name: &str) -> Result<(), Error> {
        label(name)?;
        if self.window(window)?.tags.contains(name) {
            return Ok(());
        }
        let key = self.tag(name);
        self.windows
            .get_mut(&window)
            .expect("validated window")
            .tags
            .insert(key);
        let tag = self.tags.get_mut(name).expect("indexed tag");
        tag.windows.insert(window);
        for id in &tag.subscribers {
            self.spaces
                .get_mut(id)
                .expect("live subscriber")
                .add(window);
        }
        Ok(())
    }

    pub fn unshare(&mut self, window: WindowId, name: &str) -> Result<(), Error> {
        label(name)?;
        if !self.window(window)?.tags.remove(name) {
            return Ok(());
        }
        let tag = self.tags.get_mut(name).expect("indexed tag");
        tag.windows.remove(&window);
        for id in &tag.subscribers {
            self.spaces
                .get_mut(id)
                .expect("live subscriber")
                .remove(window);
        }
        self.prune_tag(name);
        Ok(())
    }

    /// Set or replace the lifetime of this subscription. New matches append
    /// in stable window ID order, without disturbing existing placements.
    pub fn subscribe(
        &mut self,
        workspace: WorkspaceId,
        name: &str,
        mode: Subscription,
    ) -> Result<(), Error> {
        label(name)?;
        if mode == Subscription::Saved {
            self.consume_tail(workspace)?;
        }
        if let Some(old) = self.space(workspace)?.subscriptions.get_mut(name) {
            let demoted = *old == Subscription::Saved && mode == Subscription::Temporary;
            *old = mode;
            if demoted {
                self.prune(workspace);
            }
            return Ok(());
        }
        let key = self.tag(name);
        let tag = self.tags.get_mut(name).expect("indexed tag");
        tag.subscribers.insert(workspace);
        let space = self
            .spaces
            .get_mut(&workspace)
            .expect("validated workspace");
        space.subscriptions.insert(key, mode);
        for &window in &tag.windows {
            space.add(window);
        }
        Ok(())
    }

    pub fn unsubscribe(&mut self, workspace: WorkspaceId, name: &str) -> Result<(), Error> {
        label(name)?;
        let space = self.space(workspace)?;
        let Some(mode) = space.subscriptions.remove(name) else {
            return Ok(());
        };
        let space = self
            .spaces
            .get_mut(&workspace)
            .expect("validated workspace");
        let tag = self.tags.get_mut(name).expect("indexed tag");
        tag.subscribers.remove(&workspace);
        let mut removed = false;
        for &window in &tag.windows {
            removed |= space.remove_reason(window);
        }
        if removed {
            space.retain_members();
        }
        self.prune_tag(name);
        if mode == Subscription::Saved {
            self.prune(workspace);
        }
        Ok(())
    }

    pub(super) fn discard(&mut self, id: WorkspaceId) {
        self.dismiss_on(id);
        let space = self.spaces.remove(&id).expect("live workspace");
        debug_assert_eq!(space.homes, 0);
        self.space_ids.release(id);
        for tag in space.subscriptions.into_keys() {
            self.tags
                .get_mut(&tag)
                .expect("indexed tag")
                .subscribers
                .remove(&id);
            self.prune_tag(&tag);
        }
    }

    fn member(&mut self, p: Placement) -> Result<&mut Workspace, Error> {
        self.window(p.window)?;
        let space = self.space(p.workspace)?;
        if !space.reasons.contains_key(&p.window) {
            return Err(Error::NotMember(p));
        }
        Ok(space)
    }

    /// Hide only this reference, even if its membership reasons later change.
    pub fn hide(&mut self, p: Placement) -> Result<(), Error> {
        self.member(p)?.hidden.insert(p.window);
        if self.summoned() == Some(p) {
            self.dismiss();
        }
        Ok(())
    }

    pub fn unhide(&mut self, p: Placement) -> Result<(), Error> {
        self.window(p.window)?;
        self.space(p.workspace)?.hidden.remove(&p.window);
        Ok(())
    }

    pub fn set_hidden(&mut self, id: WindowId, hidden: bool) -> Result<(), Error> {
        self.window(id)?.hidden = hidden;
        if hidden && self.summoned().is_some_and(|p| p.window == id) {
            self.dismiss();
        }
        Ok(())
    }

    pub fn is_minimized(&self, window: WindowId) -> bool {
        self.windows
            .get(&window)
            .is_some_and(|window| window.minimized.is_some())
    }

    /// Includes minimized windows on inactive or detached workspaces.
    pub fn has_minimized(&self) -> bool {
        self.windows
            .values()
            .any(|window| window.minimized.is_some())
    }

    /// The serial belongs to the live window, independent of local focus and
    /// membership changes. Repeating a request does not move it up the stack.
    pub fn set_minimized(&mut self, id: WindowId, minimized: bool) -> Result<(), Error> {
        let window = self.windows.get_mut(&id).ok_or(Error::Window(id))?;
        if let Some(pad) = &window.pad {
            if minimized && pad.workspace.is_some() {
                self.dismiss();
            }
            return Ok(());
        }
        if !minimized {
            window.minimized = None;
        } else if window.minimized.is_none() {
            self.last_minimize = self.last_minimize.checked_add(1).ok_or(Error::Exhausted)?;
            window.minimized = NonZeroU64::new(self.last_minimize);
        }
        Ok(())
    }

    pub(crate) fn restorable(&self, workspace: WorkspaceId) -> Option<Placement> {
        let space = self.visible_space(workspace)?;
        let (_, window) = space
            .order
            .iter()
            .filter_map(|&id| {
                let window = &self.windows[&id];
                let serial = window.minimized?;
                let placement = Placement {
                    window: id,
                    workspace,
                };
                (!space.hides(placement, window)).then_some((serial, id))
            })
            .max()?;
        Some(Placement { window, workspace })
    }

    /// Remember local focus without switching outputs or transferring control.
    pub fn focus(&mut self, p: Placement) -> Result<(), Error> {
        self.member(p)?;
        let space = self
            .spaces
            .get_mut(&p.workspace)
            .expect("validated workspace");
        if !space.allows(p, &self.windows[&p.window]) {
            return Err(Error::Suppressed(p));
        }
        remember(&mut space.focus, p.window);
        Ok(())
    }

    pub fn focused(&self, workspace: WorkspaceId) -> Option<WindowId> {
        let space = self.spaces.get(&workspace)?;
        space
            .focus
            .iter()
            .rev()
            .chain(&space.order)
            .copied()
            .find(|&window| space.allows(Placement { workspace, window }, &self.windows[&window]))
    }
}
