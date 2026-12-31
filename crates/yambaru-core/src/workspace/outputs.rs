use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::{Desktop, Error, Head, Kind, Subscription, Workspace, label, remember};
use crate::{OutputId, WorkspaceId};

/// Persistent, resolved display identity. For indistinguishable hardware the
/// caller supplies a distinct configured alias for each physical display.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SavedOutput {
    hardware: Rc<str>,
    alias: Option<Rc<str>>,
}

impl SavedOutput {
    pub fn new(hardware: &str, alias: Option<&str>) -> Self {
        Self {
            hardware: Rc::from(hardware),
            alias: alias.map(Rc::from),
        }
    }

    pub fn hardware(&self) -> &str {
        &self.hardware
    }

    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }
}

impl Workspace {
    fn empty(affinity: SavedOutput, kind: Kind) -> Self {
        Self {
            output: None,
            affinity,
            kind,
            name: None,
            subscriptions: BTreeMap::new(),
            homes: 0,
            reasons: BTreeMap::new(),
            last_join: 0,
            order: Vec::new(),
            focus: Vec::new(),
            hidden: BTreeSet::new(),
        }
    }

    fn persistent(&self) -> bool {
        self.homes != 0
            || self.name.is_some()
            || self
                .subscriptions
                .values()
                .any(|mode| *mode == Subscription::Saved)
    }
}

impl Head {
    fn tail(&self) -> WorkspaceId {
        *self.list.last().expect("every list ends in a tail")
    }

    fn recover_focus(&mut self) {
        if self.history.is_empty() {
            self.history.push(self.list[0]);
        }
    }

    fn remove(&mut self, workspace: WorkspaceId) {
        self.list.retain(|&id| id != workspace);
        self.history.retain(|&id| id != workspace);
        self.recover_focus();
    }
}

impl Desktop {
    pub fn saved(&self, output: OutputId) -> Option<&SavedOutput> {
        Some(&self.outputs.get(&output)?.saved)
    }

    pub fn affinity(&self, workspace: WorkspaceId) -> Option<&SavedOutput> {
        Some(&self.spaces.get(&workspace)?.affinity)
    }

    pub fn name(&self, workspace: WorkspaceId) -> Option<&str> {
        self.spaces.get(&workspace)?.name.as_deref()
    }

    /// The current host, not necessarily the saved affinity. None while
    /// detached.
    pub fn output(&self, workspace: WorkspaceId) -> Option<OutputId> {
        self.spaces.get(&workspace)?.output
    }

    pub fn list(&self, output: OutputId) -> Option<&[WorkspaceId]> {
        Some(&self.outputs.get(&output)?.list)
    }

    pub fn active(&self, output: OutputId) -> Option<WorkspaceId> {
        self.outputs.get(&output)?.history.last().copied()
    }

    pub fn previous(&self, output: OutputId) -> Option<WorkspaceId> {
        self.outputs
            .get(&output)?
            .history
            .iter()
            .rev()
            .nth(1)
            .copied()
    }

    pub fn activate(&mut self, output: OutputId, workspace: WorkspaceId) -> Result<(), Error> {
        let head = self.outputs.get_mut(&output).ok_or(Error::Output(output))?;
        let space = self
            .spaces
            .get(&workspace)
            .ok_or(Error::Workspace(workspace))?;
        if space.output != Some(output) {
            return Err(Error::WrongOutput(workspace));
        }
        let previous = head.history.last().copied();
        remember(&mut head.history, workspace);
        if let Some(previous) = previous.filter(|&id| id != workspace) {
            self.leave(previous);
        }
        Ok(())
    }

    /// Visit this display's scratch workspace or return to the last other
    /// live workspace. If all previous destinations retired, use the tail.
    pub fn toggle_scratch_workspace(&mut self, output: OutputId) -> Result<WorkspaceId, Error> {
        let head = self.outputs.get(&output).ok_or(Error::Output(output))?;
        let scratch = head.list.iter().copied().find(|id| {
            let space = &self.spaces[id];
            space.kind == Kind::Scratch && space.affinity == head.saved
        });
        let target = match scratch {
            Some(id) if self.active(output) == Some(id) => {
                self.previous(output).unwrap_or_else(|| head.tail())
            }
            Some(id) => id,
            None => self.insert_empty(Some(output), Kind::Scratch)?,
        };
        self.activate(output, target)?;
        Ok(target)
    }

    fn leave(&mut self, workspace: WorkspaceId) {
        self.dismiss_on(workspace);
        if self.spaces[&workspace].kind == Kind::Scratch {
            self.prune(workspace);
        }
    }

    pub(crate) fn sleeping(&self) -> bool {
        self.sleeping
    }

    pub fn set_sleeping(&mut self, sleeping: bool) {
        self.sleeping = sleeping;
    }

    /// Reclaim a display's group, preserving the relative order of both the
    /// departing and the remaining workspaces. The live generation is fresh.
    pub fn connect(&mut self, saved: SavedOutput) -> Result<OutputId, Error> {
        label(saved.hardware())?;
        if let Some(alias) = saved.alias() {
            label(alias)?;
        }
        if self.outputs.values().any(|head| head.saved == saved) {
            return Err(Error::DuplicateOutput);
        }
        self.output_ids.check()?;
        if self.detached.is_none() {
            self.space_ids.check()?;
        }
        let output = self.output_ids.issue();
        let head = if let Some(mut head) = self.detached.take() {
            if head.saved != saved {
                // History is oldest first. Restore the entire returning group
                // in MRU order before giving the borrowed tail its new
                // affinity.
                head.history
                    .sort_by_key(|id| self.spaces[id].affinity == saved);
                let tail = head.tail();
                self.spaces.get_mut(&tail).expect("live tail").affinity = saved.clone();
                head.saved = saved;
            }
            head
        } else {
            let mut head = Head {
                saved,
                list: Vec::new(),
                history: Vec::new(),
            };
            for host in self.outputs.values_mut() {
                let returns = |id: &mut WorkspaceId| self.spaces[id].affinity == head.saved;
                head.list.extend(host.list.extract_if(.., returns));
                head.history.extend(host.history.extract_if(.., returns));
                host.recover_focus();
            }
            let tail = self.space_ids.issue();
            self.spaces
                .insert(tail, Workspace::empty(head.saved.clone(), Kind::Ordinary));
            head.list.push(tail);
            head.recover_focus();
            head
        };
        if self
            .summoned()
            .is_some_and(|p| head.list.contains(&p.workspace))
        {
            self.dismiss();
        }
        let new = self.sticky.get(&head.saved);
        for id in &head.list {
            let space = self.spaces.get_mut(id).expect("live workspace");
            let old = space
                .output
                .and_then(|host| self.sticky.get(&self.outputs[&host].saved));
            space.rehost(Some(output), old, new);
        }
        self.outputs.insert(output, head);
        Ok(output)
    }

    /// Fold the departing group before the first survivor's tail without
    /// stealing focus. The final head instead stays intact without a target.
    pub fn disconnect(&mut self, output: OutputId) -> Result<(), Error> {
        let active = self.active(output).ok_or(Error::Output(output))?;
        self.leave(active);
        let mut lost = self.outputs.remove(&output).expect("live output");
        self.output_ids.release(output);
        let old = self.sticky.get(&lost.saved);
        let Some((&survivor, host)) = self.outputs.first_key_value() else {
            for id in &lost.list {
                self.spaces
                    .get_mut(id)
                    .expect("live workspace")
                    .rehost(None, old, None);
            }
            self.detached = Some(lost);
            return Ok(());
        };
        let tail = lost.list.pop().expect("departing tail");
        lost.history.retain(|&id| id != tail);
        let new = self.sticky.get(&host.saved);
        for id in &lost.list {
            self.spaces
                .get_mut(id)
                .expect("live workspace")
                .rehost(Some(survivor), old, new);
        }
        let index = host.list.len() - 1;
        let host = self.outputs.get_mut(&survivor).expect("surviving head");
        host.list.splice(index..index, lost.list);
        host.history.splice(..0, lost.history);
        self.discard(tail);
        Ok(())
    }

    /// Move to a zero-based final index, before the destination's tail. Even
    /// reordering on a temporary host makes that host the new saved affinity.
    pub fn move_workspace(
        &mut self,
        id: WorkspaceId,
        output: OutputId,
        index: usize,
    ) -> Result<(), Error> {
        let source = self.space(id)?.output.ok_or(Error::Output(output))?;
        let target = self.outputs.get(&output).ok_or(Error::Output(output))?;
        if self.outputs[&source].tail() == id {
            return Err(Error::Tail);
        }
        if index >= target.list.len() - usize::from(source == output) {
            return Err(Error::Index(index));
        }
        if source != output {
            self.leave(id);
        }
        let target = &self.outputs[&output];
        let Some(space) = self.spaces.get_mut(&id) else {
            // Leaving an unused scratch workspace retired it.
            return Ok(());
        };
        if source != output {
            let old = self.sticky.get(&self.outputs[&source].saved);
            let new = self.sticky.get(&target.saved);
            space.rehost(Some(output), old, new);
        }
        if space.affinity != target.saved {
            space.kind = Kind::Ordinary;
            space.affinity = target.saved.clone();
        }
        let from = self.outputs.get_mut(&source).expect("live source");
        if source == output {
            from.list.retain(|&old| old != id);
            from.list.insert(index, id);
        } else {
            from.remove(id);
            self.outputs
                .get_mut(&output)
                .expect("validated destination")
                .list
                .insert(index, id);
        }
        Ok(())
    }

    pub fn move_before(&mut self, id: WorkspaceId, before: WorkspaceId) -> Result<(), Error> {
        let output = self
            .space(before)?
            .output
            .ok_or(Error::WrongOutput(before))?;
        let list = &self.outputs[&output].list;
        let index = list
            .iter()
            .take_while(|&&item| item != before)
            .filter(|&&item| item != id)
            .count();
        self.move_workspace(id, output, index)
    }

    pub fn rename(&mut self, workspace: WorkspaceId, name: Option<&str>) -> Result<(), Error> {
        if let Some(text) = name {
            label(text)?;
            self.consume_tail(workspace)?;
        }
        let space = self.space(workspace)?;
        if name.is_none() && space.name.is_none() {
            return Ok(());
        }
        space.name = name.map(Box::from);
        self.prune(workspace);
        Ok(())
    }

    fn host(&mut self, output: Option<OutputId>) -> &mut Head {
        match output {
            Some(id) => self.outputs.get_mut(&id).expect("live host"),
            None => self.detached.as_mut().expect("detached list"),
        }
    }

    fn insert_empty(&mut self, output: Option<OutputId>, kind: Kind) -> Result<WorkspaceId, Error> {
        self.space_ids.check()?;
        let id = self.space_ids.issue();
        let head = self.host(output);
        let mut space = Workspace::empty(head.saved.clone(), kind);
        match kind {
            Kind::Ordinary => head.list.push(id),
            Kind::Scratch => head.list.insert(head.list.len() - 1, id),
        }
        let sticky = output.and_then(|_| self.sticky.get(&space.affinity));
        space.rehost(output, None, sticky);
        self.spaces.insert(id, space);
        Ok(id)
    }

    // Only the actual tail needs a successor. A newly opened scratch
    // workspace also lacks permanent reasons, but already precedes a tail.
    pub(super) fn consume_tail(&mut self, id: WorkspaceId) -> Result<(), Error> {
        let output = self.space(id)?.output;
        if self.host(output).tail() == id {
            self.insert_empty(output, Kind::Ordinary)?;
        }
        Ok(())
    }

    pub(super) fn prune(&mut self, id: WorkspaceId) {
        let space = &self.spaces[&id];
        if space.persistent() {
            return;
        }
        let host = self.host(space.output);
        if host.tail() != id {
            host.remove(id);
            self.discard(id);
        }
    }
}
