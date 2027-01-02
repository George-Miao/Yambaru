//! Seat ownership for the opt-in workspace session. Navigation only proposes a
//! preview; release or explicit confirmation is the sole layout edit.

use smithay::backend::input::AxisSource;
use smithay::input::pointer::AxisFrame;
use yambaru_core::control::{Lifetime, Role, Target};
use yambaru_core::drag::Kind as Drag;
use yambaru_core::geometry::Zoom;
use yambaru_core::layout::{ColumnEdit, Direction, Expansion, Layer, MasterEdit, Mode, SplitEdit};
use yambaru_core::navigation::{Action, Axis, Kind, Preview};
use yambaru_core::scene::ScratchChange;
use yambaru_core::{OutputId, Placement, WorkspaceId};

use super::State;
use crate::native::{Gesture, Owner, Phase};
use crate::session::cast::Selection;
use crate::session::keyboard::{Action as Shortcut, ESC, Gate, Modifiers, Request, Scope};
use crate::session::scene::mapped_under;
use crate::session::shell::top;

mod columns;
mod desktops;
mod touch;

const KEY_ENTER: u32 = 28;
pub(super) const KEY_UP: u32 = 103;
pub(super) const KEY_DOWN: u32 = 108;
const BTN_LEFT: u32 = 0x110;

// Physical digits, independent of layout, shift state, Num Lock and IME.
fn digit(code: u32) -> Option<u8> {
    Some(match code {
        2..=10 => (code - 1) as u8,
        11 | 82 => 0,
        71..=73 => (code - 64) as u8,
        75..=77 => (code - 71) as u8,
        79..=81 => (code - 78) as u8,
        _ => return None,
    })
}

#[derive(Default)]
pub(super) struct Input {
    gestures: Vec<(u64, Gesture)>,
    touch: Option<touch::Sequence>,
}

impl Input {
    pub(super) fn retire_touch(&mut self, head: usize) {
        self.touch.take_if(|seq| seq.head == head);
    }
}

impl State {
    // A hot-unplug is not a seat reset. Keep consumed edges, Smithay
    // modifiers and captures on other heads intact through their releases.
    pub(in crate::session) fn retire_workspace_input(&mut self, head: usize) {
        let lab = self.workspaces.as_mut().expect("workspace output");
        lab.input.retire_touch(head);
        let output = lab.heads[&head].0;
        self.drag_unplugged(output);
        if self.heads.len() == 1 {
            self.workspaces.as_mut().unwrap().input.gestures.clear();
            self.finish_scroll(self.time());
            self.scroll.streams.retire_navigation();
        }
        if self
            .focused_target()
            .is_some_and(|target| target.output == output)
        {
            self.trigger = None;
        }
        if let Some(id) = self.transfer.grab
            && id.output() == output
        {
            // Disarm before refocus or another event can use the old serial.
            self.lost_grab(id);
        } else if self.dragging()
            && self.transfer.hover.is_some()
            && self.pointer_output() == Some(output)
        {
            // Revoke the destination's offer before the cursor is clamped
            // onto a survivor. The remaining releases only drain the grab.
            self.cancel_transfer(self.time());
        }
    }

    pub(in crate::session) fn captured(&self) -> bool {
        self.grabbed() || self.other_capture()
    }

    fn other_capture(&self) -> bool {
        self.layer_grabbed()
            || self.layer_exclusive()
            || self.keyboard.is_grabbed()
            || self.pointer_constrained()
            || self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| !grab.has_ended())
    }

    pub(super) fn shell_ready(&self) -> bool {
        !self.locked()
            && self.workspaces.as_ref().is_some_and(|lab| {
                !lab.displayed.is_empty()
                    && !self.navigation_blocked()
                    && self.keyboard_active
                    && !self.captured()
                    && !self.workspace_modal()
                    && lab.input.gestures.is_empty()
                    && !self.scroll.streams.owned()
                    && lab.scene.control().grab().is_none()
                    && !lab.scene.control().has_consumed()
            })
    }

    fn navigation_output(&self) -> Option<OutputId> {
        if !self.shell_ready() {
            return None;
        }
        let lab = self.workspaces.as_ref()?;
        self.pointer_output()
            .or_else(|| Some(self.focused_target()?.output))
            .filter(|output| !lab.followers.contains(output))
    }

    pub(super) fn pointed_head(&self) -> Option<(OutputId, &smithay::output::Output)> {
        let lab = self.workspaces.as_ref()?;
        if !self.pointer_inside {
            return None;
        }
        let output = self
            .space
            .output_under(self.pointer.current_location())
            .next()?;
        let head = self.heads.iter().find(|head| head.output == *output)?;
        Some((lab.heads.get(&head.id)?.0, &head.output))
    }

    pub(in crate::session) fn pointer_output(&self) -> Option<OutputId> {
        self.pointed_head().map(|(id, _)| id)
    }

    pub(in crate::session) fn reconcile_navigation(&mut self) {
        self.reconcile_dialog();
        if !self
            .workspaces
            .as_ref()
            .is_some_and(|lab| lab.navigation.active())
        {
            return;
        }
        // An implicit press above the preview keeps its own release but
        // must not cancel navigation. It still blocks starting a new one.
        if (self.grabbed() && !self.holding_above_layer())
            || self.other_capture()
            || self.workspace_modal()
            || !self.keyboard_active
        {
            self.cancel_navigation();
            return;
        }
        let lab = self.workspaces.as_mut().unwrap();
        lab.navigation.reconcile(lab.scene.desktop());
        if !lab.navigation.active() {
            self.navigation_changed();
        }
    }

    pub(in crate::session) fn retire_navigation_device(&mut self, device: u64) {
        self.cancel_dialog();
        if let Some(lab) = &mut self.workspaces
            && lab.navigation.active()
        {
            lab.navigation.remove_device(device);
            if !lab.navigation.active() {
                self.navigation_changed();
            }
        }
    }

    pub(in crate::session) fn cancel_navigation(&mut self) {
        self.cancel_dialog();
        if let Some(lab) = &mut self.workspaces
            && lab.navigation.active()
        {
            lab.navigation.cancel();
            self.navigation_changed();
        }
    }

    pub(in crate::session) fn reset_navigation_input(&mut self) {
        if let Some(lab) = &mut self.workspaces {
            lab.input = Input::default();
            self.cancel_navigation();
        }
    }

    pub(super) fn open_overview(&mut self, output: OutputId) {
        let lab = self.workspaces.as_mut().expect("workspace overview");
        if lab.navigation.overview(lab.scene.desktop(), output, true) {
            self.navigation_changed();
        }
    }

    pub(super) fn navigation_changed(&mut self) {
        // Escape, keyboard selection and another pointing device invalidate
        // the pending touch, even if the next card has the same number.
        let lab = self.workspaces.as_mut().unwrap();
        lab.input.touch = None;
        lab.motion_pending = None;
        lab.swipe = Default::default();
        self.sync_absolute();
        self.suppress_shortcuts();
        self.invalidate_activation();
        self.trigger = None;
        self.dirty = true;
        self.refocus();
    }

    pub(super) fn activate_workspace(&mut self, output: OutputId, workspace: WorkspaceId) {
        let lab = self.workspaces.as_mut().expect("workspace navigation");
        lab.scene
            .desktop_mut()
            .activate(output, workspace)
            .expect("reconciled workspace");
        self.schedule_workspace_focus(workspace, None);
        self.navigation_changed();
    }

    pub(super) fn settle(&mut self, action: Option<Action>) {
        let lab = self.workspaces.as_mut().expect("workspace navigation");
        match action {
            Some(Action::Pan {
                workspace, delta, ..
            }) => {
                if let Some(layout) = lab.scene.layout_mut(workspace) {
                    layout.pan(delta);
                }
            }
            Some(Action::Activate { output, workspace }) => {
                let changed = lab.activate_peers(output, workspace);
                if lab.scene.desktop().active(output) != Some(workspace) {
                    return self.activate_workspace(output, workspace);
                }
                // A pinch can confirm the current card while another
                // display has the keyboard. If that page is leaving, only
                // the overview owner's closing frame can replace its focus.
                if changed
                    && lab
                        .keyboard_output
                        .is_some_and(|id| lab.followers.contains(&id))
                {
                    self.schedule_workspace_focus(workspace, None);
                }
            }
            None => {}
        }
        self.navigation_changed();
    }

    fn confirm(&mut self, card: Option<WorkspaceId>) {
        let lab = self.workspaces.as_mut().expect("workspace navigation");
        let action = lab.navigation.confirm(lab.scene.desktop(), card);
        self.settle(action);
    }

    pub(in crate::session) fn navigation_gesture(
        &mut self,
        device: u64,
        gesture: Gesture,
        phase: Phase,
    ) {
        let kind = match gesture {
            Gesture::Swipe => Kind::Swipe,
            Gesture::Pinch => Kind::Pinch,
            Gesture::Hold => return,
        };
        if phase == Phase::Begin {
            let Some(output) = self.navigation_output() else {
                return;
            };
            let lab = self.workspaces.as_mut().unwrap();
            let Some(mode) = lab.current_mode(output) else {
                return;
            };
            let axis = if mode == Mode::Vertical {
                Axis::Vertical
            } else {
                Axis::Horizontal
            };
            if lab
                .navigation
                .begin(lab.scene.desktop(), output, device, kind, axis, true)
                .is_some()
            {
                self.navigation_changed();
            }
            return;
        }
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        let Some(seq) = lab.navigation.sequence() else {
            return;
        };
        if seq.device() != device || seq.kind() != kind {
            return;
        }
        let desktop = lab.scene.desktop();
        match phase {
            Phase::Begin => unreachable!(),
            Phase::Update { delta, scale, .. } => {
                let before = lab.navigation.preview();
                let offset = lab.navigation.switch_offset();
                match kind {
                    Kind::Swipe => {
                        lab.navigation.swipe(desktop, seq, delta.0, delta.1);
                        if before.is_none()
                            && let Some(origin) = lab.navigation.swipe_origin()
                            && let Some(output) = desktop.output(origin)
                            && let Some(shown) =
                                lab.displayed.get(&output).filter(|d| d.workspace == origin)
                            && let Some((axis, neighbor, offset)) =
                                shown.picture.interrupted_slide()
                            && desktop.output(neighbor) == Some(output)
                        {
                            lab.navigation.catch_slide(seq, axis, neighbor, offset);
                        }
                    }
                    Kind::Pinch => lab.navigation.pinch(desktop, seq, scale),
                }
                let preview = lab.navigation.preview();
                if let Some(Preview::Pan { workspace, .. }) = preview
                    && !lab
                        .scene
                        .layout(workspace)
                        .is_some_and(|layout| layout.mode().is_strip())
                {
                    lab.navigation.cancel();
                }
                if !lab.navigation.active() {
                    self.navigation_changed();
                } else if before != preview
                    || (matches!(preview, Some(Preview::Switch { .. }))
                        && offset != lab.navigation.switch_offset())
                {
                    // Within this sequence the output, origin and axis are
                    // fixed. Crossing the origin can change the second page.
                    match (before, preview) {
                        (Some(Preview::Pan { .. }), Some(Preview::Pan { output, .. })) => {
                            lab.motion_pending = Some(output);
                        }
                        (
                            Some(Preview::Switch { destination: a, .. }),
                            Some(Preview::Switch {
                                destination: b,
                                output,
                                ..
                            }),
                        ) if a == b => lab.motion_pending = Some(output),
                        _ => self.navigation_changed(),
                    }
                }
            }
            Phase::End { cancelled } => {
                let action = lab.navigation.end(desktop, seq, cancelled);
                self.settle(action);
            }
        }
    }

    // A suppressed client sequence must not resume halfway through when an
    // overview closes. Native routing fixes device and owner at begin.
    pub(in crate::session) fn forward_gesture(
        &mut self,
        device: u64,
        kind: Gesture,
        phase: Phase,
    ) -> bool {
        let Some(lab) = &mut self.workspaces else {
            return true;
        };
        let gestures = &mut lab.input.gestures;
        let id = (device, kind);
        match phase {
            Phase::Begin if !gestures.contains(&id) => {
                if lab.displayed.is_empty() || self.navigation_blocked() || self.drag_active() {
                    return false;
                }
                self.suppress_shortcuts();
                self.workspaces.as_mut().unwrap().input.gestures.push(id);
                true
            }
            Phase::Begin => false,
            Phase::Update { .. } => gestures.contains(&id),
            Phase::End { .. } => {
                let Some(index) = gestures.iter().position(|pair| *pair == id) else {
                    return false;
                };
                gestures.swap_remove(index);
                true
            }
        }
    }

    pub(in crate::session) fn navigation_axis(&mut self, device: u64, axis: &AxisFrame) -> bool {
        if axis.source == Some(AxisSource::Wheel)
            && matches!(self.drag_kind(), Some(Drag::Move | Drag::Share))
        {
            let (x, y) = axis.axis;
            let delta = if y != 0. { y } else { x };
            if delta != 0. && self.scroll_shelf(delta) {
                return true;
            }
        }
        let blocked = self.navigation_blocked() || self.drag_active();
        if axis.source != Some(AxisSource::Finger) {
            return blocked;
        }
        let route = if self
            .workspaces
            .as_ref()
            .is_some_and(|lab| lab.displayed.is_empty())
        {
            None
        } else if blocked {
            Some(Owner::Navigation)
        } else {
            Some(Owner::Client)
        };
        match self.finger_route(device, axis, route) {
            Some(Owner::Client) => return false,
            None => return true,
            Some(Owner::Navigation) => {}
        }
        let lab = self.workspaces.as_mut().expect("workspace navigation");
        let before = lab.navigation.preview();
        if matches!(before, Some(Preview::Overview { .. })) {
            lab.navigation.browse(lab.scene.desktop(), axis.axis.1);
            if before != lab.navigation.preview() {
                self.navigation_changed();
            }
        }
        true
    }

    pub(in crate::session) fn keyboard_gate(&self, inhibited: bool) -> Gate {
        if !self.keyboard_active || self.locked() {
            return Gate::Block;
        }
        if self.picker_blocks() {
            return Gate::BlockedDesktop;
        }
        if self.layer_exclusive() || (self.layer_grabbed() && self.layer_focused()) {
            if self.dialog_blocks() {
                return Gate::BlockedDesktop;
            }
            // Preserve the compositor's emergency lock chord even when the
            // displayed shell owns every other keyboard command.
            return if self.desktop() {
                Gate::InhibitedDesktop
            } else {
                Gate::Inhibited
            };
        }
        let dragging = self.drag_active();
        let pad = self
            .workspaces
            .as_ref()
            .is_some_and(|lab| lab.pending_pad().is_some());
        if dragging
            || pad
            || self
                .workspaces
                .as_ref()
                .is_some_and(|lab| lab.displayed.is_empty())
            || self.navigation_blocked()
            || self.workspace_keyboard_blocked()
        {
            // Never reopen ordinary input just to recognize a second press.
            if pad && !inhibited && !dragging && self.desktop() && self.shell_ready() {
                Gate::Scratchpad
            } else if self.desktop() {
                Gate::BlockedDesktop
            } else {
                Gate::Block
            }
        } else if inhibited {
            if self.desktop() {
                Gate::InhibitedDesktop
            } else {
                Gate::Inhibited
            }
        } else if self.workspaces.is_none() {
            if self.captured() {
                Gate::Guarded(Scope::Plain)
            } else {
                Gate::Open(Scope::Plain)
            }
        } else {
            let scope = if self.desktop() {
                Scope::Desktop
            } else {
                Scope::Workspace
            };
            if self.shell_ready() {
                Gate::Open(scope)
            } else {
                Gate::Guarded(scope)
            }
        }
    }

    // Only the first down of a blocked pair can cancel or confirm a preview.
    pub(in crate::session) fn navigation_key(
        &mut self,
        device: u64,
        code: u32,
        modifiers: Option<Modifiers>,
    ) {
        if self.picker_key(code) {
            return;
        }
        if self.drag_active() {
            if code == ESC {
                self.cancel_drag();
            }
            return;
        }
        if code == ESC {
            self.cancel_navigation();
            return;
        }
        self.reconcile_navigation();
        if self.mode_key(code, modifiers)
            || self.help_key(code, modifiers)
            || self.recent_key(code, modifiers)
        {
            return;
        }
        let Some(lab) = self.workspaces.as_deref_mut() else {
            return;
        };
        if matches!(code, KEY_UP | KEY_DOWN) {
            if modifiers == Some(Modifiers::default())
                && let Some(before @ Preview::Overview { output, .. }) = lab.navigation.preview()
                && let Some(shown) = lab.displayed.get(&output).and_then(|d| d.targets.labels)
            {
                lab.navigation
                    .step(lab.scene.desktop(), shown, code == KEY_DOWN);
                if lab.navigation.preview() != Some(before) {
                    self.navigation_changed();
                }
            }
            return;
        }
        let Some(cards) = lab.shown_cards() else {
            return;
        };
        if code == KEY_ENTER {
            self.confirm(None);
        } else if cards.numbered
            && let Some(digit) = digit(code)
            && let Some(card) =
                lab.navigation
                    .jump(lab.scene.desktop(), cards.labels, device, digit)
        {
            self.confirm(Some(card));
        }
    }

    // A keyboard command follows the presented owner, not a pointer parked
    // on another head. The empty tail and an untouched seat have no owner.
    pub(super) fn shortcut_output(&self) -> Option<OutputId> {
        let lab = self.workspaces.as_ref()?;
        self.focused_target()
            .map(|target| target.output)
            .or(lab.keyboard_output)
            .or_else(|| self.pointer_output())
            .filter(|id| lab.displayed.contains_key(id))
            .or_else(|| lab.displayed.keys().next().copied())
            .filter(|id| !lab.followers.contains(id))
    }

    fn adjacent_workspace(&self, output: OutputId, step: isize) -> Option<WorkspaceId> {
        let desktop = self.workspaces.as_ref()?.scene.desktop();
        let list = desktop.list(output)?;
        let active = desktop.active(output)?;
        let index = list.iter().position(|&id| id == active)?;
        list.get(index.checked_add_signed(step)?).copied()
    }

    pub(super) fn step_workspace(&mut self, step: isize) {
        if let Some(output) = self.shortcut_output()
            && let Some(workspace) = self.adjacent_workspace(output, step)
        {
            self.settle(Some(Action::Activate { output, workspace }));
        }
    }

    // A popup can resolve to its parent and a promoted preview can still
    // be on screen. Require the live keyboard resource and presented owner.
    pub(in crate::session) fn window_source(&self) -> Option<Lifetime> {
        if self.window_focus_pending() {
            return None;
        }
        self.presented_window_source()
    }

    pub(in crate::session) fn window_focus_pending(&self) -> bool {
        self.workspaces
            .as_ref()
            .is_some_and(|lab| lab.pending_focus.is_some())
    }

    // A pending ordinary map has not earned the keyboard yet. It can
    // suspend an existing grant, never authorize a new one.
    pub(in crate::session) fn presented_window_source(&self) -> Option<Lifetime> {
        let lab = self.workspaces.as_ref()?;
        if self.popup_grab.is_some()
            || !matches!(lab.pending_focus, None | Some(super::Focus::Window(_)))
            || lab.reveal.is_some()
            || lab.follow.is_some()
        {
            return None;
        }
        let surface = self.keyboard.current_focus()?;
        let root = top(self.focused()?).wl_surface();
        if &surface != root || !mapped_under(&surface, root) {
            return None;
        }
        let from = self.activation_source(&surface)?;
        let target = from.target();
        (lab.keyboard_output == Some(target.output)
            && lab.displayed_role(target) == Some(Role::Owner))
        .then_some(from)
    }

    // An attached dialog can travel with its family, but it has no layout
    // slot or independent XDG expansion state to toggle.
    pub(super) fn shortcut_source(&self) -> Option<Lifetime> {
        let from = self.window_source()?;
        let lab = self.workspaces.as_ref()?;
        (lab.members.get(&from.target().placement.window) == Some(&self.focus_id()?))
            .then_some(from)
    }

    fn shortcut_target(&self) -> Option<Target> {
        self.shortcut_source().map(|source| source.target())
    }

    pub(in crate::session) fn minimize_focused(&mut self) {
        let Some(from) = self.window_source() else {
            return;
        };
        let lab = self.workspaces.as_mut().unwrap();
        let can_restore = if lab
            .scene
            .desktop()
            .is_scratchpad(from.target().placement.window)
        {
            self.keys.can_recover_scratchpad()
        } else {
            self.keys.can_restore_minimized()
        };
        if can_restore && lab.scene.minimize(from) {
            // Preserve the confirmed keyboard head even if this was its
            // last window. Never redirect input before the replacement flip.
            self.schedule_workspace_focus(from.target().placement.workspace, None);
            self.navigation_changed();
        }
    }

    fn restore_minimized(&mut self) {
        let Some(output) = self.shortcut_output() else {
            return;
        };
        let lab = self.workspaces.as_mut().unwrap();
        if lab.pending_focus.is_some() || lab.reveal.is_some() || lab.follow.is_some() {
            return;
        }
        let workspace = lab.displayed[&output].workspace;
        if let Some(placement) = lab.scene.restore_minimized(workspace) {
            // As with a move, wait for the solve to find a live placement,
            // then require presentation before granting the keyboard.
            lab.follow = Some(Target { output, placement });
            self.navigation_changed();
        }
    }

    pub(in crate::session) fn accepts_pad(&self, action: &Shortcut) -> bool {
        let Some(lab) = &self.workspaces else {
            return false;
        };
        let Some(pad) = lab.pending_pad() else {
            // A blocked modifier may outlive presentation of the recall.
            return true;
        };
        let target = pad.placement;
        self.shortcut_output() == Some(pad.output)
            && lab.displayed[&pad.output].workspace == target.workspace
            && match action {
                Shortcut::ToggleScratchpad => true,
                Shortcut::Scratchpad { name, .. } => {
                    lab.scene.desktop().named_scratchpad(name) == Some(target.window)
                }
                _ => false,
            }
    }

    fn toggle_scratchpad(&mut self, action: Shortcut) {
        let Some(output) = self.shortcut_output() else {
            return;
        };
        let lab = self.workspaces.as_mut().unwrap();
        let workspace = lab.displayed[&output].workspace;
        let shown = lab.scene.desktop().summoned();
        if let Some(super::Focus::Workspace(_, _, Some(window))) = lab.pending_focus {
            let pad = Placement { workspace, window };
            if lab.follow.is_none() && lab.reveal.is_none() && lab.scene.recall_scratchpad(pad) {
                // A queued hide may still present, but its fallback cannot
                // supersede the newer request.
                lab.focus_revision += 1;
                lab.pending_focus = None;
                lab.follow = Some(Target {
                    output,
                    placement: pad,
                });
                self.navigation_changed();
            }
            return;
        }
        // A second press can cancel a proposed summon, but cannot
        // supersede a pending switch or another window's focus request.
        if lab.reveal.is_some()
            || lab.follow.is_some_and(|target| Some(target.placement) != shown)
            || lab.pending_focus.as_ref().is_some_and(|focus| {
                !matches!(focus, super::Focus::Target(from) if Some(from.target().placement) == shown)
            })
        {
            return;
        }
        let change = match action {
            Shortcut::Scratchpad { name, command } => {
                let change = lab.scene.toggle_named_scratchpad(workspace, &name);
                if change.is_none() && lab.scene.desktop().named_scratchpad(&name).is_none() {
                    self.launch_scratchpad(name, command, output, workspace);
                    return;
                }
                change
            }
            Shortcut::ToggleScratchpad => lab.scene.toggle_scratchpad(workspace, false),
            Shortcut::CycleScratchpad => lab.scene.toggle_scratchpad(workspace, true),
            _ => unreachable!("scratchpad action"),
        };
        match change {
            Some(ScratchChange::Hidden) => {
                self.schedule_workspace_focus(workspace, shown.map(|p| p.window))
            }
            Some(ScratchChange::Shown(placement)) => {
                lab.follow = Some(Target { output, placement });
            }
            None => return,
        }
        self.navigation_changed();
    }

    fn edit_column(&mut self, edit: ColumnEdit) {
        let Some(from) = self.shortcut_source() else {
            return;
        };
        let lab = self.workspaces.as_deref_mut().unwrap();
        if lab.current_mode(from.target().output).is_some()
            && lab.scene.edit_column(from, edit, |id| {
                lab.clients[&lab.members[&id]].mapped_root()
            })
        {
            self.navigation_changed();
        }
    }

    fn edit_master(&mut self, edit: MasterEdit) {
        let Some(from) = self.shortcut_source() else {
            return;
        };
        let lab = self.workspaces.as_deref_mut().unwrap();
        let output = from.target().output;
        if !matches!(lab.navigation_mode(output), Some(Mode::Master | Mode::Deck))
            || lab.presented_tile(from.target()) != Some((from, Role::Owner, Layer::Tile))
        {
            return;
        }
        let (_, head) = lab
            .heads
            .values()
            .find(|(id, _)| *id == output)
            .expect("presented head");
        // A covered Deck tab is still a live member of the stack. Its
        // absence from the painted tile list must not alter the count.
        if lab.scene.edit_master(from, edit, head.area, |id| {
            lab.clients[&lab.members[&id]].mapped_root()
        }) {
            self.navigation_changed();
        }
    }

    fn edit_split(&mut self, edit: SplitEdit) {
        let Some(from) = self.shortcut_source() else {
            return;
        };
        let lab = self.workspaces.as_deref_mut().unwrap();
        let output = from.target().output;
        if lab.navigation_mode(output) != Some(Mode::Split) {
            return;
        }
        let tiles = &lab.displayed[&output].targets.tiles;
        if lab.scene.edit_split(from, edit, |id| {
            tiles
                .iter()
                .any(|(view, ..)| view.target.placement.window == id)
                && lab.clients[&lab.members[&id]].mapped_root()
        }) {
            self.navigation_changed();
        }
    }

    fn switch_focus_layer(&mut self) {
        if self.workspace_modal() {
            return;
        }
        let Some(owner) = self.window_source().map(|from| from.target()) else {
            return;
        };
        let lab = self.workspaces.as_ref().unwrap();
        let Some(layout) = lab.scene.layout(owner.placement.workspace) else {
            return;
        };
        let floating = |target: Target| {
            layout
                .placement(target.placement.window)
                .map(|p| p.float_bounds().is_some())
        };
        let Some(current) = floating(owner) else {
            return;
        };
        let other = lab
            .scene
            .views(owner.output)
            .rev()
            .map(|view| view.target)
            .find(|&target| {
                target.placement.workspace == owner.placement.workspace
                    && floating(target) == Some(!current)
                    && lab.displayed_role(target).is_some()
                    && self.presented_window(target, None).is_some()
            });
        if let Some(target) = other {
            self.take_control(target);
        }
    }

    fn toggle_layer(&mut self, shortcut: Shortcut) {
        let Some(from) = self.shortcut_source() else {
            return;
        };
        let target = from.target();
        let lab = self.workspaces.as_mut().unwrap();
        let Placement { window, workspace } = target.placement;
        let (_, head) = lab
            .heads
            .values()
            .find(|(id, _)| *id == target.output)
            .expect("presented output");
        let size = lab.clients[&lab.members[&window]].committed_size();
        if shortcut == Shortcut::Stash {
            if self.keys.can_recover_scratchpad() && lab.scene.stash(from, head.area, size) {
                self.schedule_workspace_focus(workspace, None);
                self.navigation_changed();
            }
            return;
        }
        let changed = if shortcut == Shortcut::ToggleSticky {
            lab.scene.toggle_sticky(from, head.area, size)
        } else {
            let layout = lab.scene.layout_mut(workspace).expect("owner workspace");
            match shortcut {
                Shortcut::ToggleFloating => layout.toggle_floating(window, head.area, size),
                Shortcut::ToggleAlwaysOnTop => layout.toggle_always_on_top(window, head.area, size),
                _ => unreachable!(),
            }
        };
        if changed {
            if !lab.scene.desktop().is_member(target.placement)
                || lab.scene.covered(target.placement)
            {
                // Removing the sticky reason or unpinning over fullscreen
                // can leave the old keyboard resource without a visible slot.
                self.schedule_workspace_focus(workspace, None);
            }
            self.navigation_changed();
        }
    }

    fn toggle_window_tag(&mut self, name: &str) {
        let Some(target) = self.shortcut_target() else {
            return;
        };
        let Placement { window, workspace } = target.placement;
        let desktop = self.workspaces.as_mut().unwrap().scene.desktop_mut();
        let change = if desktop.tags(window).any(|tag| tag == name) {
            desktop.unshare(window, name)
        } else {
            desktop.share(window, name)
        };
        if change.is_err() {
            return;
        }
        if !desktop.is_member(target.placement) {
            self.schedule_workspace_focus(workspace, None);
        }
        self.navigation_changed();
    }

    fn toggle_simulated_fullscreen(&mut self) {
        let Some(target) = self.shortcut_target() else {
            return;
        };
        let Placement { window, workspace } = target.placement;
        let lab = self.workspaces.as_mut().unwrap();
        let layout = lab.scene.layout_mut(workspace).expect("owner workspace");
        if layout.set_simulated_fullscreen(window, !layout.simulated_fullscreen(window)) {
            self.navigation_changed();
        }
    }

    fn toggle_expansion(&mut self, kind: Expansion) {
        if let Some(target) = self.shortcut_target()
            && self
                .workspaces
                .as_mut()
                .unwrap()
                .toggle_expansion(target.placement, kind)
        {
            self.navigation_changed();
        }
    }

    fn move_focused(&mut self, step: isize) {
        if let Some(from) = self.window_source()
            && let Some(workspace) = self.adjacent_workspace(from.target().output, step)
            && let Some(placement) = self
                .workspaces
                .as_mut()
                .unwrap()
                .scene
                .move_home(from, workspace)
        {
            self.follow_workspace_move(placement);
            self.navigation_changed();
        }
    }

    pub(in crate::session) fn shortcut(&mut self, action: Shortcut, press: Option<u32>) {
        if !action.edits_window()
            && !matches!(
                action,
                Shortcut::NextLayout
                    | Shortcut::Overview
                    | Shortcut::ShortcutHelp
                    | Shortcut::EnterMode(_)
                    | Shortcut::StopSharing
                    | Shortcut::StopGlobalShortcuts
                    | Shortcut::GlobalShortcut { .. }
                    | Shortcut::SwitchWindow(_)
            )
        {
            self.invalidate_activation();
            self.trigger = None;
        }
        match action {
            Shortcut::ZoomIn => self.adjust_zoom(Zoom::increased),
            Shortcut::ZoomOut => self.adjust_zoom(Zoom::decreased),
            Shortcut::ResetZoom => self.adjust_zoom(|_| Zoom::default()),
            Shortcut::ShortcutHelp => self.open_help(),
            Shortcut::EnterMode(name) => self.open_mode(&name),
            Shortcut::SwitchWindow(scope) => {
                self.open_recent(scope, press.expect("press-only window switcher"))
            }
            Shortcut::Overview => {
                let output = if self.desktop() {
                    self.shortcut_output()
                } else {
                    self.navigation_output()
                };
                if let Some(output) = output {
                    self.open_overview(output);
                }
            }
            Shortcut::NextLayout => {
                self.keyboard
                    .clone()
                    .with_xkb_state(self, |mut ctx| ctx.cycle_next_layout());
                self.ime_modifiers(self.keyboard.modifier_state());
            }
            Shortcut::FocusUp => self.focus_direction(Direction::Up, None),
            Shortcut::FocusLeft => self.focus_direction(Direction::Left, None),
            Shortcut::FocusRight => self.focus_direction(Direction::Right, None),
            Shortcut::FocusDown => self.focus_direction(Direction::Down, None),
            Shortcut::FocusUpOrPreviousWorkspace => self.focus_direction(Direction::Up, Some(-1)),
            Shortcut::FocusDownOrNextWorkspace => self.focus_direction(Direction::Down, Some(1)),
            Shortcut::SwitchFocusLayer => self.switch_focus_layer(),
            action @ (Shortcut::MoveColumnLeft
            | Shortcut::MoveColumnRight
            | Shortcut::MoveColumnToFirst
            | Shortcut::MoveColumnToLast
            | Shortcut::FocusColumnFirst
            | Shortcut::FocusColumnLast
            | Shortcut::MoveWindowUpOrToPreviousWorkspace
            | Shortcut::MoveWindowDownOrToNextWorkspace
            | Shortcut::CenterColumn
            | Shortcut::CenterVisibleColumns
            | Shortcut::DecreaseColumnWidth
            | Shortcut::IncreaseColumnWidth
            | Shortcut::DecreaseWindowHeight
            | Shortcut::IncreaseWindowHeight
            | Shortcut::ConsumeOrExpelLeft
            | Shortcut::ConsumeOrExpelRight) => self.arrange_column(action),
            Shortcut::ToggleWindowTag(name) => self.toggle_window_tag(&name),
            action @ (Shortcut::FocusWorkspace(_)
            | Shortcut::ToggleScratchWorkspace
            | Shortcut::ToggleWorkspaceSubscription(_)
            | Shortcut::MoveToWorkspace(_)
            | Shortcut::MoveColumnToWorkspace(_)
            | Shortcut::MoveColumnToPreviousWorkspace
            | Shortcut::MoveColumnToNextWorkspace
            | Shortcut::MoveWorkspaceUp
            | Shortcut::MoveWorkspaceDown) => self.workspace_action(action),
            Shortcut::Close => self.close_focused(),
            Shortcut::Lock => {
                self.request_lock();
            }
            Shortcut::StopSharing => self.stop_sharing(),
            Shortcut::StopGlobalShortcuts => self.revoke_global_shortcuts(),
            Shortcut::AssistWindow { app_id, command } => {
                if press.is_some() {
                    self.arm_assistance(app_id, command);
                }
            }
            Shortcut::GlobalShortcut { app_id, name } => {
                if let Some(code) = press {
                    self.global_press(&app_id, &name, code);
                }
            }
            Shortcut::SwitchSharing => self.switch_sharing(),
            Shortcut::TogglePresentation => {
                if self.shortcut_output().is_some() {
                    self.set_presenting(!self.idle.presenting);
                }
            }
            Shortcut::Screenshot => {
                if let Some(output) = self.shortcut_output() {
                    self.start_picker(output);
                }
            }
            Shortcut::ScreenshotOutput => {
                if let Some(output) = self.shortcut_output() {
                    self.screenshot(Selection::Output(output), false);
                }
            }
            Shortcut::ScreenshotWindow => {
                if let Some(target) = self.shortcut_target() {
                    self.screenshot(Selection::Window(target), false);
                }
            }
            Shortcut::Quit => {
                if self.shortcut_output().is_some() {
                    self.keys.request(Request::Quit);
                }
            }
            Shortcut::ReplaceTerminal { app_id, command } => {
                self.launch_terminal_child(app_id, command)
            }
            Shortcut::Spawn(argv) => {
                if self.shortcut_output().is_some() {
                    self.keys.request(Request::Spawn(argv));
                }
            }
            Shortcut::ToggleLayout
            | Shortcut::ToggleDeck
            | Shortcut::ToggleGrid
            | Shortcut::ToggleSplit
            | Shortcut::ToggleMonocle
            | Shortcut::ToggleVertical => {
                if let Some(output) = self.shortcut_output() {
                    let owner = self.focused_target();
                    let lab = self.workspaces.as_mut().unwrap();
                    let workspace = lab.displayed[&output].workspace;
                    let layout = lab.scene.layout_mut(workspace).expect("active workspace");
                    let previous = layout.mode();
                    layout.toggle_mode(match action {
                        Shortcut::ToggleDeck => Mode::Deck,
                        Shortcut::ToggleGrid => Mode::Grid,
                        Shortcut::ToggleSplit => Mode::Split,
                        Shortcut::ToggleMonocle => Mode::Monocle,
                        Shortcut::ToggleVertical => Mode::Vertical,
                        _ => previous,
                    });
                    // A restored tab may hide the old owner. Only a
                    // successful flip can transfer focus to its replacement.
                    if let Some(owner) = owner.filter(|t| t.placement.workspace == workspace) {
                        layout.resume(owner.placement.window);
                    }
                    self.dirty = true;
                }
            }
            action @ (Shortcut::ToggleFloating
            | Shortcut::ToggleAlwaysOnTop
            | Shortcut::ToggleSticky
            | Shortcut::Stash) => self.toggle_layer(action),
            action @ (Shortcut::ToggleScratchpad
            | Shortcut::CycleScratchpad
            | Shortcut::Scratchpad { .. }) => self.toggle_scratchpad(action),
            Shortcut::StackLeft => self.edit_column(ColumnEdit::StackLeft),
            Shortcut::Unstack => self.edit_column(ColumnEdit::Unstack),
            Shortcut::ToggleTabs => self.edit_column(ColumnEdit::ToggleTabs),
            Shortcut::CycleWidth => self.edit_column(ColumnEdit::CycleWidth),
            Shortcut::ToggleFit => self.edit_column(ColumnEdit::ToggleFit),
            Shortcut::CycleHeight => self.edit_column(ColumnEdit::CycleHeight),
            Shortcut::ResetHeight => self.edit_column(ColumnEdit::ResetHeight),
            Shortcut::IncreaseMasterCount => self.edit_master(MasterEdit::IncreaseCount),
            Shortcut::DecreaseMasterCount => self.edit_master(MasterEdit::DecreaseCount),
            Shortcut::CycleMasterWidth => self.edit_master(MasterEdit::CycleWidth),
            Shortcut::RotateSplit => self.edit_split(SplitEdit::Rotate),
            Shortcut::CycleSplit => self.edit_split(SplitEdit::CycleRatio),
            Shortcut::ToggleMaximized => self.toggle_expansion(Expansion::Maximized),
            Shortcut::ToggleFullscreen => self.toggle_expansion(Expansion::Fullscreen),
            Shortcut::ToggleSimulatedFullscreen => self.toggle_simulated_fullscreen(),
            Shortcut::Minimize => self.minimize_focused(),
            Shortcut::RestoreMinimized => self.restore_minimized(),
            Shortcut::PreviousWorkspace => self.step_workspace(-1),
            Shortcut::NextWorkspace => self.step_workspace(1),
            Shortcut::MoveToPreviousWorkspace => self.move_focused(-1),
            Shortcut::MoveToNextWorkspace => self.move_focused(1),
        }
    }

    pub(in crate::session) fn navigation_press(&mut self, code: u32) -> bool {
        // A dark seat has no background to click. Consume both edges but
        // preserve the pending keyboard handoff to the next visible head.
        let Some(lab) = &self.workspaces else {
            return false;
        };
        if self.drag_active()
            || self.grabbed()
            || self.keyboard.is_grabbed()
            || (!lab.displayed.is_empty()
                && (lab.followers.is_empty()
                    || !self
                        .pointer_output()
                        .is_some_and(|output| lab.followers.contains(&output)))
                && (!self.navigation_blocked() || self.layer_over_navigation()))
        {
            return false;
        }
        let control = self.control_mut().expect("workspace navigation");
        if !control.consumed(code) {
            control.consume(code);
            self.cancel_menu();
            self.trigger = None;
            if code == BTN_LEFT
                && self.pointer_inside
                && let Some(card) = self.card_at(self.pointer.current_location())
            {
                self.confirm(Some(card));
            }
        }
        true
    }
}
