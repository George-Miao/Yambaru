use smithay::utils::Serial;
use yambaru_core::scene::Visit;
use yambaru_core::{OutputId, WindowId};

use super::super::dialog::Anchor;
use super::{Focus, Recent, Release, State, Workspaces, matches_app};

// A solve can retire the selection or change a shared surface's owner. Neither
// is permission to focus a neighbor, even if its frame has already arrived.
pub(in crate::session::workspaces) struct Switch {
    visit: Visit,
    source: OutputId,
    origin: Option<WindowId>,
    enter: Option<Serial>,
    app_id: Option<String>,
    lease: Option<Release>,
    presented: bool,
}

impl Workspaces {
    pub(super) fn accept(&mut self, anchor: Anchor, recent: Recent, lease: Option<Release>) {
        let choice = recent.choices[recent.selected];
        if anchor
            .origin
            .is_some_and(|from| from.target() == choice.target())
        {
            return;
        }
        if let Some(visit) = self.scene.choose(choice) {
            self.focus_revision += 1;
            self.pending_focus = Some(Focus::Switch(Box::new(Switch {
                visit,
                source: anchor.output,
                origin: anchor.origin.map(|from| from.target().placement.window),
                enter: anchor.enter,
                app_id: recent.app_id,
                lease,
                presented: false,
            })));
        }
    }

    pub(in crate::session::workspaces) fn cancel_switch(&mut self) -> bool {
        let Some(Focus::Switch(switch)) = self
            .pending_focus
            .take_if(|focus| matches!(focus, Focus::Switch(_)))
        else {
            return false;
        };
        self.scene.cancel_visit(switch.visit);
        self.focus_revision += 1;
        true
    }
}

impl Switch {
    pub(in crate::session::workspaces) fn current(
        &self,
        lab: &Workspaces,
        enter: Option<Serial>,
    ) -> bool {
        let choice = self.visit.choice();
        let target = choice.target();
        self.enter == enter
            && lab.displayed.contains_key(&self.source)
            && lab.scene.desktop().active(target.output) == Some(target.placement.workspace)
            && lab.current_choice(choice, self.app_id.as_deref())
            && self.origin.is_none_or(|id| {
                lab.recent_client(id)
                    .is_some_and(|client| matches_app(client, self.app_id.as_deref()))
            })
    }
}

impl State {
    // Give a shared surface the chosen control projection before painting it.
    pub(in crate::session::workspaces) fn resolve_switch(&mut self) {
        let lab = self.workspaces.as_mut().unwrap();
        if let Some(Focus::Switch(switch)) = &mut lab.pending_focus
            && !lab.scene.project_visit(&mut switch.visit)
        {
            self.cancel_dialog();
        }
    }

    pub(in crate::session::workspaces) fn confirm_switch(
        &mut self,
        output: OutputId,
        revision: u64,
    ) {
        self.reconcile_dialog();
        if self.navigation_unsettled() {
            return;
        }
        let lab = self.workspaces.as_mut().unwrap();
        let Some(Focus::Switch(switch)) = &mut lab.pending_focus else {
            return;
        };
        if switch.visit.choice().target().output != output || lab.focus_revision != revision {
            return;
        }
        // A DRM completion can precede a queued unplug or pointer grab. Only
        // virtual seats have no later input drain to wait for.
        switch.presented = true;
        if switch.lease.is_none() {
            self.enter_switch();
        }
    }

    pub(in crate::session) fn switch_release(&self) -> Option<Release> {
        match &self.workspaces.as_ref()?.pending_focus {
            Some(Focus::Switch(switch)) if switch.presented => switch.lease,
            _ => None,
        }
    }

    pub(in crate::session) fn enter_switch(&mut self) {
        self.reconcile_dialog();
        let lab = self.workspaces.as_ref().unwrap();
        let Some(Focus::Switch(switch)) = &lab.pending_focus else {
            return;
        };
        let target = switch.visit.choice().target();
        if !self.navigation_unsettled()
            && lab
                .displayed
                .get(&target.output)
                .is_some_and(|frame| frame.focus_revision == lab.focus_revision)
            && lab.scene.control().owner(target.placement.window) == Some(target)
            && let Some(window) = self.presented_window(target, None)
        {
            self.workspaces.as_mut().unwrap().pending_focus = None;
            self.focus(Some(&window));
            self.dirty = true;
        } else {
            self.cancel_dialog();
        }
    }
}
