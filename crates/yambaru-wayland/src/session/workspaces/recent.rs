//! A switch is a frozen family order, not a sequence of focus changes.
//! Both a live Alt release and a receipt for that exact row are needed.

use std::collections::BTreeMap;
use std::time::Instant;

use smithay::reexports::wayland_server::Resource;
use smithay::utils::Serial;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use yambaru_core::control::Lifetime;
use yambaru_core::scene::{Choice, WindowScope};
use yambaru_core::{OutputId, WindowId, WorkspaceId};

pub(super) use self::switch::Switch;
use super::navigation::{KEY_DOWN, KEY_UP};
use super::{Client, Focus, State, Workspaces, app};
use crate::native::Release;
use crate::session::REFRESH;
use crate::session::keyboard::Modifiers;
use crate::session::shell::{mapped, top};

mod switch;

const TAB: u32 = 15;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Mark {
    serial: u64,
    pub(super) painted: bool,
}

#[derive(Clone, Copy)]
enum Stage {
    Browsing,
    Checking(Instant, Release),
    AwaitingFrame(Release),
    Released(Option<Release>),
}

pub(super) struct Recent {
    output: OutputId,
    workspace: WorkspaceId,
    focus_revision: u64,
    enter: Option<Serial>,
    origin: Option<Lifetime>,
    app_id: Option<String>,
    opening: u32,
    choices: Vec<Choice>,
    rows: Vec<String>,
    selected: usize,
    stage: Stage,
}

fn matches_app(client: &Client, id: Option<&str>) -> bool {
    id.is_none_or(|id| app::committed(&client.window, |name| Some(name == id)) == Some(true))
}

fn append(row: &mut String, field: &str, limit: usize) {
    let mut chars = field.chars().take(limit).filter(|&c| {
        !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    if let Some(first) = chars.find(|c| !c.is_whitespace()) {
        row.push_str("  ");
        row.push(first);
        row.extend(chars);
    }
}

impl Workspaces {
    fn recent_client(&self, id: WindowId) -> Option<&Client> {
        self.clients.get(self.members.get(&id)?).filter(|client| {
            let surface = top(&client.window).wl_surface();
            client.mapped_root() && surface.is_alive() && mapped(surface)
        })
    }

    fn current_choice(&self, choice: Choice, app_id: Option<&str>) -> bool {
        !self.parked.contains(&choice.target().output)
            && self.scene.choice_current(choice)
            && self
                .recent_client(choice.target().placement.window)
                .is_some_and(|root| matches_app(root, app_id))
    }

    fn recent_order(
        &self,
        focus: Option<WindowId>,
        app_id: Option<&str>,
    ) -> impl Iterator<Item = WindowId> {
        let mut order = Vec::with_capacity(self.members.len());
        for (&id, key) in &self.members {
            let client = &self.clients[key];
            if client.mapped_root() && matches_app(client, app_id) {
                order.push((Some(id) == focus, client.last_focus, id));
            }
        }
        order.sort_unstable();
        order.into_iter().rev().map(|(_, _, id)| id)
    }

    // Resolve ordinals once, not on every frame or while traversing choices.
    fn recent_labels(&self, choices: &[Choice]) -> Vec<String> {
        let desktop = self.scene.desktop();
        let mut locations = BTreeMap::new();
        for (head, &(output, _)) in self.heads.values().enumerate() {
            let spaces = desktop.list(output).expect("connected output");
            for (number, &id) in spaces.iter().enumerate() {
                locations.insert(id, (head + 1, number + 1));
            }
        }
        choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                let target = choice.target();
                let (head, space) = locations[&target.placement.workspace];
                let root = &self.clients[&self.members[&target.placement.window]].window;
                let mut row = if self.heads.len() == 1 {
                    format!("{space}")
                } else {
                    format!("{head}:{space}")
                };
                let prefix = row.len();
                with_states(top(root).wl_surface(), |data| {
                    if let Some(application) = app::current(data) {
                        append(&mut row, &application.id, 30);
                    }
                    if let Some(role) = data.data_map.get::<XdgToplevelSurfaceData>()
                        && let Some(title) = &role.lock().unwrap().title
                    {
                        append(&mut row, title, 48);
                    }
                });
                if row.len() == prefix {
                    row.push_str("  Window ");
                    row.push_str(&(index + 1).to_string());
                }
                row
            })
            .collect()
    }

    pub(super) fn recent_mark(&self, output: OutputId) -> Option<Mark> {
        self.recent
            .as_ref()
            .filter(|r| r.output == output)
            .map(|_| Mark {
                serial: self.recent_serial,
                painted: false,
            })
    }
}

fn step(index: usize, len: usize, reverse: bool) -> usize {
    if reverse {
        index.checked_sub(1).unwrap_or(len - 1)
    } else {
        (index + 1) % len
    }
}

impl State {
    pub(super) fn open_recent(&mut self, scope: WindowScope, opening: u32) {
        if !self.desktop() || !self.shell_ready() || self.layer_focused() {
            return;
        }
        let Some(output) = self.shortcut_output() else {
            return;
        };
        let lab = self.workspaces.as_ref().unwrap();
        if lab.pending_focus.is_some() || lab.follow.is_some() || lab.reveal.is_some() {
            return;
        }
        let target = self.focused_target();
        let focus = target.map(|t| t.placement.window);
        let app_id = if scope == WindowScope::App {
            let Some(id) = focus.and_then(|id| lab.recent_client(id)).and_then(|root| {
                app::committed(&root.window, |app| (!app.is_empty()).then(|| app.clone()))
            }) else {
                return;
            };
            Some(id)
        } else {
            None
        };
        let choices = lab.scene.choices(
            scope,
            output,
            lab.recent_order(focus, app_id.as_deref()),
            |id| !lab.parked.contains(&id),
        );
        let current = choices
            .iter()
            .position(|c| Some(c.target().placement.window) == focus);
        if choices.len() <= usize::from(current.is_some()) {
            return;
        }
        let reverse = self.keyboard.modifier_state().shift;
        let selected = match current {
            Some(index) => step(index, choices.len(), reverse),
            None if reverse => choices.len() - 1,
            None => 0,
        };
        let recent = Recent {
            output,
            workspace: lab.displayed[&output].workspace,
            focus_revision: lab.focus_revision,
            enter: self.keyboard.last_enter(),
            origin: target.and_then(|t| lab.scene.control().lifetime(t)),
            app_id,
            opening,
            rows: lab.recent_labels(&choices),
            choices,
            selected,
            stage: Stage::Browsing,
        };
        let lab = self.workspaces.as_mut().unwrap();
        lab.recent_serial += 1;
        lab.recent = Some(recent);
        self.navigation_changed();
    }

    pub(super) fn recent_rows(&self) -> (usize, &[String]) {
        let recent = self
            .workspaces
            .as_ref()
            .unwrap()
            .recent
            .as_ref()
            .expect("current switcher frame");
        (recent.selected, &recent.rows)
    }

    pub(super) fn recent_key(&mut self, code: u32, modifiers: Option<Modifiers>) -> bool {
        let Some(lab) = self.workspaces.as_mut() else {
            return false;
        };
        let Some(recent) = &mut lab.recent else {
            return false;
        };
        if let Some(mods) = modifiers
            && mods.alt
            && matches!(recent.stage, Stage::Browsing)
        {
            let reverse = match code {
                _ if code == recent.opening || code == TAB => mods.shift,
                LEFT | KEY_UP => true,
                RIGHT | KEY_DOWN => false,
                _ => return true,
            };
            recent.selected = step(recent.selected, recent.choices.len(), reverse);
            lab.recent_serial += 1;
            self.dirty = true;
        }
        true
    }

    pub(in crate::session) fn park_workspace(&mut self, id: usize) {
        if let Some(lab) = &mut self.workspaces
            && let Some(&(output, _)) = lab.heads.get(&id)
        {
            let retiring = lab.keyboard_output == Some(output);
            lab.parked.insert(output);
            lab.displayed.remove(&output);
            self.reconcile_recent();
            if retiring {
                self.retire_workspace_focus(id);
                let lab = self.workspaces.as_mut().unwrap();
                lab.keyboard_output = None;
                // Unlike an unplug, a parked output can still be a member
                // and even the control owner. Do not wait for its receipt.
                lab.pending_focus = Some(Focus::Survivor(None));
                self.dirty = true;
            }
        }
    }

    pub(in crate::session) fn cancel_recent(&mut self) {
        if let Some(lab) = &mut self.workspaces
            && (lab.recent.take().is_some() || lab.cancel_switch())
        {
            self.navigation_changed();
        }
    }

    pub(super) fn reconcile_recent(&mut self) {
        let Some(lab) = self.workspaces.as_ref() else {
            return;
        };
        if lab.recent.is_none() && !matches!(lab.pending_focus, Some(Focus::Switch(_))) {
            return;
        }
        if self.locked()
            || !self.keyboard_active
            || self.layer_focused()
            || self.captured()
            || self.drag_active()
            || self.workspace_modal()
            || self.picking()
            || lab.scene.control().grab().is_some()
            || lab.scene.control().has_consumed()
        {
            self.cancel_recent();
            return;
        }
        if let Some(Focus::Switch(switch)) = &lab.pending_focus {
            if !switch.current(lab, self.keyboard.last_enter()) {
                self.cancel_recent();
            }
            return;
        }
        let r = lab.recent.as_ref().unwrap();
        let origin = self
            .focused_target()
            .and_then(|t| lab.scene.control().lifetime(t));
        if lab.focus_revision != r.focus_revision
            || self.keyboard.last_enter() != r.enter
            || origin != r.origin
            || lab.pending_focus.is_some()
            || lab.follow.is_some()
            || lab.reveal.is_some()
            || lab
                .displayed
                .get(&r.output)
                .is_none_or(|d| d.workspace != r.workspace)
            || lab.scene.desktop().active(r.output) != Some(r.workspace)
            || r.choices
                .iter()
                .any(|&choice| !lab.current_choice(choice, r.app_id.as_deref()))
        {
            self.cancel_recent();
        }
    }

    pub(in crate::session) fn browsing_recent(&self) -> bool {
        self.workspaces
            .as_ref()
            .and_then(|lab| lab.recent.as_ref())
            .is_some_and(|r| matches!(r.stage, Stage::Browsing))
    }

    pub(in crate::session) fn release_recent(&mut self, terminal: Option<Release>, now: Instant) {
        let lab = self.workspaces.as_mut().expect("switcher");
        let recent = lab.recent.as_mut().expect("Alt was held");
        if let Some(source) = terminal {
            recent.stage = Stage::Checking(now + REFRESH, source);
        } else {
            self.authorize_recent(None);
        }
    }

    pub(in crate::session) fn recent_release(&self) -> Option<(Instant, Release)> {
        match self.workspaces.as_ref()?.recent.as_ref()?.stage {
            Stage::Checking(due, source) => Some((due, source)),
            _ => None,
        }
    }

    pub(in crate::session) fn authorize_recent(&mut self, lease: Option<Release>) {
        let lab = self.workspaces.as_mut().expect("switcher");
        let recent = lab.recent.as_mut().expect("Alt release");
        let output = recent.output;
        if let Some(source) = lease
            && lab
                .displayed
                .get(&output)
                .and_then(|frame| frame.targets.recent)
                .is_none_or(|shown| shown.serial != lab.recent_serial)
        {
            // A validated release is not a durable permit. Native flips can
            // run before a queued device removal in the next input drain.
            recent.stage = Stage::AwaitingFrame(source);
            return;
        }
        recent.stage = Stage::Released(lease);
        self.confirm_recent(output);
    }

    // Release and presentation can arrive in either order. A queued older
    // selection, a failed submission or a covered row grants no authority.
    pub(super) fn confirm_recent(&mut self, output: OutputId) {
        let lab = self.workspaces.as_ref().unwrap();
        let shown = lab
            .displayed
            .get(&output)
            .and_then(|frame| frame.targets.recent);
        let wanted = lab.recent_mark(output);
        if shown.map(|m| m.serial) != wanted.map(|m| m.serial) {
            self.dirty = true;
            return;
        }
        let Some(mark) = shown else { return };
        if !mark.painted {
            self.cancel_recent();
            return;
        }
        let lease = match lab.recent.as_ref().unwrap().stage {
            Stage::AwaitingFrame(source) => {
                let lab = self.workspaces.as_mut().unwrap();
                lab.recent.as_mut().unwrap().stage = Stage::Checking(Instant::now(), source);
                return;
            }
            Stage::Released(lease) => lease,
            Stage::Browsing | Stage::Checking(..) => return,
        };
        self.reconcile_recent();
        let lab = self.workspaces.as_mut().unwrap();
        let Some(recent) = lab.recent.take() else {
            return;
        };
        lab.accept(recent, lease);
        self.navigation_changed();
    }
}
