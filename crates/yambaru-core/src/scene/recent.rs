use std::collections::BTreeMap;

use super::Scene;
use crate::control::{Lifetime, Target, Transfer};
use crate::{OutputId, Placement, WindowId, WorkspaceId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowScope {
    Global,
    Output,
    Workspace,
    App,
}

/// One uninterrupted placement, even when it has no mapped view on screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Choice {
    target: Target,
    joined: u64,
}

impl Choice {
    pub fn target(self) -> Target {
        self.target
    }
}

/// Reversible reveal. Keep this until the chosen placement is presented;
/// dropping it commits the new workspace without changing seat ownership.
#[derive(Debug)]
pub struct Visit {
    choice: Choice,
    origin: WorkspaceId,
    previous: Option<WindowId>,
    summoned: Option<WindowId>,
    promoted: Option<(Lifetime, u64)>,
}

impl Visit {
    pub fn choice(&self) -> Choice {
        self.choice
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Rank {
    Owner,
    Local,
    Visible,
    Home,
    Inactive,
}

impl Scene {
    fn admits_switch(&self) -> bool {
        !self.desktop.sleeping() && self.control.grab().is_none() && !self.control.has_consumed()
    }

    /// The caller supplies mapped families, most recent first, filtered by
    /// application for `App`. Rank active workspaces before inactive ones
    /// even when the tile needs a pan or a tab change to become visible.
    pub fn choices(
        &self,
        scope: WindowScope,
        output: OutputId,
        order: impl IntoIterator<Item = WindowId>,
        available: impl Fn(OutputId) -> bool,
    ) -> Vec<Choice> {
        let Some(local) = self.desktop.active(output) else {
            return Vec::new();
        };
        if !self.admits_switch() {
            return Vec::new();
        }

        // Visit each resident once. Equal ranks break by workspace ID,
        // independent of the order in which the family acquired its tags.
        let mut best = BTreeMap::new();
        for workspace in self.desktop.workspaces() {
            let Some(host) = self.desktop.output(workspace) else {
                continue;
            };
            if !available(host) {
                continue;
            }
            match scope {
                WindowScope::Workspace if workspace != local => continue,
                WindowScope::Output if host != output => continue,
                _ => {}
            }
            let active = self.desktop.active(host) == Some(workspace);
            for window in self.desktop.eligible(workspace) {
                let placement = Placement { window, workspace };
                if self.covered(placement) {
                    continue;
                }
                let target = Target {
                    placement,
                    output: host,
                };
                let rank = if active && self.controls_choice(target) {
                    Rank::Owner
                } else if workspace == local {
                    Rank::Local
                } else if active {
                    Rank::Visible
                } else if self.desktop.home(window) == Some(workspace) {
                    Rank::Home
                } else {
                    Rank::Inactive
                };
                let candidate = (rank, target);
                best.entry(window)
                    .and_modify(|current| *current = candidate.min(*current))
                    .or_insert(candidate);
            }
        }
        order
            .into_iter()
            .filter_map(|window| {
                let (_, target) = best.remove(&window)?;
                let joined = self
                    .desktop
                    .joined(target.placement)
                    .expect("eligible member");
                Some(Choice { target, joined })
            })
            .collect()
    }

    fn controls_choice(&self, target: Target) -> bool {
        self.control.owner(target.placement.window) == Some(target)
            && self
                .control
                .lifetime(target)
                .is_some_and(|view| view.member(&self.desktop))
    }

    pub fn choice_current(&self, choice: Choice) -> bool {
        let Target { placement, output } = choice.target;
        self.admits_switch()
            && self.desktop.output(placement.workspace) == Some(output)
            && self.desktop.joined(placement) == Some(choice.joined)
            && self.desktop.allows(placement)
            && !self.covered(placement)
    }

    /// Reveal only. The caller must resolve the target after solve and wait
    /// for presentation before transferring keyboard control.
    pub fn choose(&mut self, choice: Choice) -> Option<Visit> {
        if !self.choice_current(choice) {
            return None;
        }
        let Target { placement, output } = choice.target;
        let origin = self.desktop.active(output)?;
        let previous = self.desktop.focused(placement.workspace);
        let summoned = self
            .desktop
            .summoned()
            .filter(|p| p.workspace == origin && origin != placement.workspace)
            .map(|p| p.window);
        if origin != placement.workspace {
            self.desktop
                .activate(output, placement.workspace)
                .expect("validated workspace host");
        }
        self.focus(placement).expect("eligible member");
        self.control.command();
        Some(Visit {
            choice,
            origin,
            previous,
            summoned,
            promoted: None,
        })
    }

    /// Resolve the shared projection after layout, before rendering. The
    /// caller still owns the keyboard until presentation is confirmed.
    pub fn project_visit(&mut self, visit: &mut Visit) -> bool {
        let target = visit.choice.target;
        if !self.choice_current(visit.choice) || !self.desktop.is_visible(target.placement) {
            return false;
        }
        let Some(owner) = self.control.owner(target.placement.window) else {
            return false;
        };
        if owner == target {
            return true;
        }
        let Some(previous) = self.control.lifetime(owner) else {
            return false;
        };
        if visit.promoted.is_some() || self.control.keyboard(target) != Transfer::Applied {
            return false;
        }
        visit.promoted = Some((previous, self.control.serial()));
        true
    }

    /// Revert only the display and selection changed by this visit. A newer
    /// workspace activation, a moved workspace or a new summoning wins.
    pub fn cancel_visit(&mut self, visit: Visit) {
        let Target { placement, output } = visit.choice.target;
        if let Some((previous, serial)) = visit.promoted
            && self.control.serial() == serial
            && self.control.grab().is_none()
            && self.control.owner(placement.window) == Some(visit.choice.target)
            && previous.current(&self.desktop)
            && self.control.lifetime(previous.target()) == Some(previous)
        {
            self.control.keyboard(previous.target());
        }
        let workspace = placement.workspace;
        if self.desktop.active(output) == Some(workspace) {
            if workspace != visit.origin && self.desktop.output(visit.origin) == Some(output) {
                self.desktop
                    .activate(output, visit.origin)
                    .expect("original workspace");
            }
            if self.desktop.focused(workspace) == Some(placement.window)
                && let Some(window) = visit.previous
            {
                let _ = self.focus(Placement { window, workspace });
            }
        }
        if self.desktop.active(output) == Some(visit.origin)
            && self.desktop.summoned().is_none()
            && let Some(window) = visit.summoned
            && let Some(restored) = self.desktop.summon(visit.origin, false, Some(window))
        {
            self.focus(restored).expect("restored scratchpad");
        }
    }
}
