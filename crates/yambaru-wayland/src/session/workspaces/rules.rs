//! Placement is a first-map decision. Appearance follows the applied app ID
//! and can change on reload without making another placement decision.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use yambaru_color::style::Style;
use yambaru_core::control::Lifetime;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::{OutputId, WindowId, WorkspaceId};

use super::super::shell::{key, top};
use super::super::{app, server};
use super::{Focus, Policy, Session, State, Workspaces, invalid};

/// Resolved styles for exact XDG app IDs. A match is cosmetic only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppearanceRules(BTreeMap<String, Style>);

impl AppearanceRules {
    pub fn try_insert(&mut self, app_id: String, style: Style) -> io::Result<()> {
        if !super::valid_selector(&app_id) {
            return Err(invalid("invalid appearance application ID"));
        }
        if style.opacity == 0 {
            return Err(invalid("window opacity must be in 1..=255"));
        }
        if self.0.len() >= 64 {
            return Err(invalid("at most 64 appearance rules are supported"));
        }
        let Entry::Vacant(entry) = self.0.entry(app_id) else {
            return Err(invalid("duplicate appearance application ID"));
        };
        entry.insert(style);
        Ok(())
    }

    pub(super) fn matched(&self, window: &Window) -> Option<Style> {
        if self.0.is_empty() {
            return None;
        }
        app::committed(window, |id| self.0.get(id).copied())
    }
}

/// Exact, untrusted XDG app IDs. These never confer activation or privileges.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlacementRules(BTreeMap<String, InitialPlacement>);

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InitialPlacement {
    pub output: Option<String>,
    pub new_workspace: bool,
    pub floating: bool,
}

impl PlacementRules {
    pub fn try_insert(&mut self, app_id: String, placement: InitialPlacement) -> io::Result<()> {
        if !super::valid_selector(&app_id) {
            return Err(invalid("invalid placement application ID"));
        }
        if let Some(output) = &placement.output {
            if !super::valid_selector(output) {
                return Err(invalid("invalid placement output"));
            }
        } else if !placement.new_workspace && !placement.floating {
            return Err(invalid("a placement rule needs at least one effect"));
        }
        if self.0.len() >= 64 {
            return Err(invalid("at most 64 placement rules are supported"));
        }
        let Entry::Vacant(entry) = self.0.entry(app_id) else {
            return Err(invalid("duplicate placement application ID"));
        };
        entry.insert(placement);
        Ok(())
    }
}

impl Session {
    /// Replace the table for future desktop maps. Existing roles are untouched.
    pub fn install_placement_rules(&mut self, rules: PlacementRules) {
        if let Some(lab) = &mut self.state.workspaces
            && lab.policy == Policy::Desktop
        {
            lab.rules = rules;
        }
    }
}

/// Non-identifying map-time facts, not a claim that a frame was displayed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlacementEffect {
    pub output: PlacementOutput,
    pub workspace: PlacementWorkspace,
    pub floating: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlacementOutput {
    Default,
    Matched,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlacementWorkspace {
    Current,
    ReusedEmpty,
    New,
}

// An applied buffer may predate the first connected head. Keep only resolved
// choices: no selector, app ID, reload lookup or delayed grant of focus.
pub(super) struct Decision {
    preferred: Option<OutputId>,
    output: PlacementOutput,
    new_workspace: bool,
    floating: Option<Size>,
    pinned: bool,
    disclose: bool,
}

pub(super) enum Initial {
    Waiting(Decision),
    Applied(PlacementEffect),
}

impl Workspaces {
    pub(super) fn placement_origin(&self) -> Option<(OutputId, WorkspaceId)> {
        let output = self
            .keyboard_output
            .or_else(|| self.displayed.keys().next().copied())?;
        let shown = self.displayed.get(&output)?;
        (self.scene.desktop().active(output) == Some(shown.workspace)
            && shown.preview.is_none()
            && !shown.targets.is_passive())
        .then_some((output, shown.workspace))
    }

    pub(super) fn place_initial(
        &mut self,
        id: WindowId,
        decision: Decision,
    ) -> Option<(OutputId, WorkspaceId, PlacementWorkspace)> {
        let desktop = self.scene.desktop();
        let home = desktop.home(id)?;
        let ordinary = desktop.output(home)?;
        let preferred = decision
            .preferred
            .filter(|output| desktop.active(*output).is_some());
        let output = preferred.unwrap_or(ordinary);
        let active = desktop.active(output)?;
        let current = if preferred.is_some() {
            self.displayed
                .get(&output)
                .map(|shown| shown.workspace)
                .filter(|workspace| desktop.output(*workspace) == Some(output))
                .unwrap_or(active)
        } else {
            home
        };
        let (workspace, selection) = if !decision.new_workspace {
            (current, PlacementWorkspace::Current)
        } else if !desktop.members(active).any(|other| other != id) {
            // The ordinary provisional configure may itself have consumed
            // the displayed tail. It isn't a second occupant.
            (active, PlacementWorkspace::ReusedEmpty)
        } else {
            (*desktop.list(output)?.last()?, PlacementWorkspace::New)
        };
        let area = self
            .heads
            .values()
            .find(|(head, _)| *head == output)?
            .1
            .area;
        let source_visible = ordinary != output && desktop.active(ordinary) == Some(home);
        let desktop = self.scene.desktop_mut();
        // On identity exhaustion, move_home leaves the ordinary membership
        // intact. Never switch or publish a receipt for a rejected move.
        desktop.move_home(id, workspace).ok()?;
        if source_visible && desktop.output(home).is_none() {
            // The provisional configure was the only occupant of an empty
            // workspace. Don't reveal an older workspace on the source head.
            let tail = *desktop.list(ordinary)?.last()?;
            desktop.activate(ordinary, tail).expect("live source tail");
        }
        let floating = if let Some(size) = decision.floating {
            let layout = self.scene.layout_mut(workspace).expect("live home");
            if let Some(work) = layout.work(area) {
                let width = size.width().min(work.size.width());
                let height = size.height().min(work.size.height());
                let bounds = Rect {
                    origin: Point {
                        x: ((work.size.width() - width) / 2) as i32,
                        y: ((work.size.height() - height) / 2) as i32,
                    },
                    size: Size::new(width, height).unwrap(),
                };
                if decision.pinned {
                    layout.set_pinned_bounds(id, bounds)
                } else {
                    layout.set_float_bounds(id, Some(bounds))
                }
            } else {
                false
            }
        } else {
            false
        };
        if decision.disclose {
            let effect = PlacementEffect {
                output: if decision.preferred.is_some() && preferred.is_none() {
                    PlacementOutput::Unavailable
                } else {
                    decision.output
                },
                workspace: selection,
                floating,
            };
            self.clients.get_mut(&self.members[&id]).unwrap().initial =
                Some(Initial::Applied(effect));
        }
        Some((output, workspace, selection))
    }
}

impl State {
    // Solving the outgoing workspace can already have withdrawn the owner
    // from Control. The displayed layer still identifies the uninterrupted
    // placement; Focus::Target rechecks its lifetime and owner at the flip.
    fn resident(&self, output: OutputId, workspace: WorkspaceId) -> Option<Lifetime> {
        let lab = self.workspaces.as_ref()?;
        let shown = lab.displayed.get(&output)?;
        let window = self.focused()?;
        if lab.keyboard_output != Some(output)
            || shown.workspace != workspace
            || shown.preview.is_some()
            || shown.targets.is_passive()
            || !self.modal_allows(window)
        {
            return None;
        }
        let family = lab.family(window)?;
        self.layers.iter().find_map(|layer| {
            let lifetime = layer.lifetime?;
            let target = lifetime.target();
            (layer.window == *window
                && target.output == output
                && target.placement.workspace == workspace
                && target.placement.window == family
                && lab.displayed_role(target).is_some())
            .then_some(lifetime)
        })
    }

    fn retarget_placement(&mut self, output: OutputId, source: WorkspaceId) {
        let lab = self.workspaces.as_ref().unwrap();
        let desktop = lab.scene.desktop();
        if desktop.output(source).is_some() {
            return;
        }
        let next = desktop.active(output).expect("connected source");
        let request = match lab.pending_focus {
            Some(Focus::Workspace(..)) => Some(
                self.resident(output, next)
                    .map_or(Focus::Workspace(output, next, None), Focus::Target),
            ),
            Some(Focus::Replacement(..)) => {
                (lab.keyboard_output.is_none() && lab.reveal.is_none() && lab.follow.is_none())
                    .then_some(Focus::Replacement(output, next))
            }
            _ => return,
        };
        let lab = self.workspaces.as_mut().unwrap();
        lab.focus_revision += 1;
        lab.pending_focus = request;
    }

    // Return true only for the ordinary map-focus path. An eligible switch
    // instead leaves restoration to the normal confirmed workspace receipt.
    pub(in crate::session) fn place_initial(&mut self, window: &Window, may_focus: bool) -> bool {
        let role = top(window);
        let peer = role.wl_surface().client();
        let chooser = peer.as_ref().is_some_and(server::is_portal_chooser);
        if !chooser && self.claim_direct_launch(window, may_focus) {
            return false;
        }
        let lab = self.workspaces.as_ref().unwrap();
        // A sibling can still match its own placement rule. It cannot
        // turn a single launch into two simultaneous focus requests.
        let may_focus = may_focus
            && !peer
                .as_ref()
                .is_some_and(|client| lab.launches.claimed(client));
        // Keep approval visible without displacing a Monocle or expanded
        // source. Only an admitted chooser connection gets this placement.
        let placement = if chooser {
            &InitialPlacement {
                floating: true,
                new_workspace: false,
                output: None,
            }
        } else {
            if lab.rules.0.is_empty()
                || role.parent().is_some()
                || !peer.as_ref().is_some_and(server::is_ordinary)
            {
                return may_focus;
            }
            let Some(rule) = app::committed(window, |id| lab.rules.0.get(id)) else {
                return may_focus;
            };
            rule
        };
        let preferred = placement.output.as_deref().and_then(|name| {
            let desktop = lab.scene.desktop();
            desktop.outputs().find(|&output| {
                desktop
                    .saved(output)
                    .is_some_and(|saved| saved.hardware() == name)
            })
        });
        let client = &lab.clients[&key(window)];
        let decision = Decision {
            preferred,
            output: match (&placement.output, preferred) {
                (None, _) => PlacementOutput::Default,
                (_, Some(_)) => PlacementOutput::Matched,
                _ => PlacementOutput::Unavailable,
            },
            new_workspace: placement.new_workspace,
            floating: placement.floating.then(|| client.committed_size()),
            pinned: chooser,
            disclose: !self.private_window(window),
        };
        let Some(id) = client
            .family()
            .filter(|_| client.surface().is_some() && !lab.heads.is_empty())
        else {
            self.workspaces
                .as_mut()
                .unwrap()
                .clients
                .get_mut(&key(window))
                .unwrap()
                .initial = Some(Initial::Waiting(decision));
            return false;
        };
        // Relocation can retire the only provisional member's workspace
        // even on the same head: a named output prefers its displayed page.
        let desktop = lab.scene.desktop();
        let pending = match lab.pending_focus {
            Some(Focus::Workspace(output, source, _) | Focus::Replacement(output, source))
                if desktop.active(output) == Some(source) && desktop.home(id) == Some(source) =>
            {
                Some((output, source))
            }
            _ => None,
        };
        let origin = lab.placement_origin();
        let registered = client.origin;
        let entitled = may_focus && self.shell_ready();
        let Some((output, workspace, selection)) = self
            .workspaces
            .as_mut()
            .unwrap()
            .place_initial(id, decision)
        else {
            return false;
        };
        if let Some((output, source)) = pending {
            self.retarget_placement(output, source);
        }
        let Some((head, active)) = origin else {
            return false;
        };
        if !entitled || head != output {
            return false;
        }
        if workspace == active {
            // The first head may have presented between configure and map.
            // No switch is needed to focus an ordinary map already on it.
            return registered.is_none() || registered == origin;
        }
        if selection == PlacementWorkspace::New && registered == origin {
            self.activate_workspace(output, workspace);
        }
        false
    }
}
