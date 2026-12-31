//! A switch is a frozen family order, not a sequence of focus changes.
//! Both a live Alt release and a receipt for that exact row are needed.

use std::collections::BTreeMap;
use std::time::Instant;

use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use yambaru_core::WindowId;
use yambaru_core::scene::{Choice, WindowScope};

pub(super) use self::switch::Switch;
use super::dialog::{Dialog, Page};
use super::navigation::{KEY_DOWN, KEY_UP};
use super::{Client, Focus, State, Workspaces};
use crate::native::Release;
use crate::session::keyboard::Modifiers;
use crate::session::shell::{mapped, top};
use crate::session::{REFRESH, app};

mod switch;

const TAB: u32 = 15;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;

#[derive(Clone, Copy)]
enum Stage {
    Browsing,
    Checking(Instant, Release),
    AwaitingFrame(Release),
    Released(Option<Release>),
}

pub(super) struct Recent {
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

impl Recent {
    pub(super) fn selection(&self) -> Option<(WindowId, usize, usize)> {
        if !matches!(self.stage, Stage::Browsing) {
            return None;
        }
        let selected = self.choices[self.selected].target().placement.window;
        Some((selected, self.selected + 1, self.choices.len()))
    }

    pub(super) fn current(&self, lab: &Workspaces) -> bool {
        self.choices
            .iter()
            .all(|&choice| lab.current_choice(choice, self.app_id.as_deref()))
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
                        append(&mut row, application.selector(), 30);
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

    fn recent(&self) -> Option<&Recent> {
        match &self.dialog.as_ref()?.page {
            Page::Windows(recent) => Some(recent),
            Page::Help(_) | Page::Commands(_) => None,
        }
    }

    fn recent_mut(&mut self) -> Option<&mut Recent> {
        match &mut self.dialog.as_mut()?.page {
            Page::Windows(recent) => Some(recent),
            Page::Help(_) | Page::Commands(_) => None,
        }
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
        let Some(anchor) = self.dialog_anchor() else {
            return;
        };
        let output = anchor.output;
        let lab = self.workspaces.as_ref().unwrap();
        let focus = self.focused_target().map(|t| t.placement.window);
        let app_id = if scope == WindowScope::App {
            let Some(id) = focus.and_then(|id| lab.recent_client(id)).and_then(|root| {
                app::committed(&root.window, |app| {
                    (!app.is_empty()).then(|| app.to_owned())
                })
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
            app_id,
            opening,
            rows: lab.recent_labels(&choices),
            choices,
            selected,
            stage: Stage::Browsing,
        };
        self.open_dialog(anchor, Page::Windows(recent));
    }

    pub(super) fn recent_rows(&self) -> (usize, &[String]) {
        let recent = self
            .workspaces
            .as_ref()
            .unwrap()
            .recent()
            .expect("current switcher frame");
        (recent.selected, &recent.rows)
    }

    pub(super) fn recent_key(&mut self, code: u32, modifiers: Option<Modifiers>) -> bool {
        let Some(lab) = self.workspaces.as_mut() else {
            return false;
        };
        let Some(recent) = lab.recent_mut() else {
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
            lab.dialog_serial += 1;
            self.dirty = true;
        }
        true
    }

    pub(in crate::session) fn park_workspace(&mut self, id: usize) {
        self.absolute_output_lost(id);
        if let Some(lab) = &mut self.workspaces
            && let Some(&(output, _)) = lab.heads.get(&id)
        {
            // The keyboard can be waiting for this head's first frame,
            // not just owned by its last one. A parked controller stays in
            // the scene but can never service that outstanding request.
            let retiring = lab.keyboard_output == Some(output)
                || lab.arrival(id).is_some()
                || matches!(lab.pending_focus,Some(Focus::Survivor(Some(window)))
                    if lab.scene.control().owner(window).is_some_and(|target|target.output==output));
            lab.parked.insert(output);
            lab.followers.remove(&output);
            lab.displayed.remove(&output);
            lab.withheld.remove(&output);
            self.reconcile_dialog();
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

    pub(in crate::session) fn browsing_recent(&self) -> bool {
        self.workspaces
            .as_ref()
            .and_then(|lab| lab.recent())
            .is_some_and(|r| matches!(r.stage, Stage::Browsing))
    }

    pub(in crate::session) fn release_recent(&mut self, terminal: Option<Release>, now: Instant) {
        let lab = self.workspaces.as_mut().expect("switcher");
        let recent = lab.recent_mut().expect("Alt was held");
        if let Some(source) = terminal {
            recent.stage = Stage::Checking(now + REFRESH, source);
        } else {
            self.authorize_recent(None);
        }
    }

    pub(in crate::session) fn recent_release(&self) -> Option<(Instant, Release)> {
        match self.workspaces.as_ref()?.recent()?.stage {
            Stage::Checking(due, source) => Some((due, source)),
            _ => None,
        }
    }

    pub(in crate::session) fn authorize_recent(&mut self, lease: Option<Release>) {
        let lab = self.workspaces.as_mut().expect("switcher");
        let output = lab.dialog.as_ref().expect("Alt release").anchor.output;
        if let Some(source) = lease
            && lab
                .displayed
                .get(&output)
                .and_then(|frame| frame.targets.dialog)
                .is_none_or(|shown| shown.serial != lab.dialog_serial)
        {
            // A validated release is not a durable permit. Native flips can
            // run before a queued device removal in the next input drain.
            lab.recent_mut().unwrap().stage = Stage::AwaitingFrame(source);
            return;
        }
        lab.recent_mut().unwrap().stage = Stage::Released(lease);
        self.confirm_dialog(output);
    }

    // Release and presentation can arrive in either order. A queued older
    // selection, a failed submission or a covered row grants no authority.
    pub(super) fn confirm_recent(&mut self) {
        let lab = self.workspaces.as_ref().unwrap();
        let lease = match lab.recent().unwrap().stage {
            Stage::AwaitingFrame(source) => {
                let lab = self.workspaces.as_mut().unwrap();
                lab.recent_mut().unwrap().stage = Stage::Checking(Instant::now(), source);
                return;
            }
            Stage::Released(lease) => lease,
            Stage::Browsing | Stage::Checking(..) => return,
        };
        self.reconcile_dialog();
        let lab = self.workspaces.as_mut().unwrap();
        let Some(Dialog {
            anchor,
            page: Page::Windows(recent),
        }) = lab.dialog.take()
        else {
            return;
        };
        lab.accept(anchor, recent, lease);
        self.navigation_changed();
    }
}
