//! A shell drag owns one Control grab and its initiating consumed button.
//! The compositor never sends a pointer press for this transaction.

use std::time::Instant;

use yambaru_core::OutputId;
use yambaru_core::control::{Grab, GrabId, Role};
use yambaru_core::drag::{Action, Drag, Kind, Preview, ResizeEdge, Sample};
use yambaru_core::layout::Layer;
use yambaru_core::scene::Scene;

use super::State;
use crate::session::layer::Band;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

// A click uses the compositor's resize grab. There is no timer delaying a
// single press: an eligible release remembers only its presented edge.
const DOUBLE_CLICK_MS: u32 = 400;
const CLICK_RADIUS: f64 = 4.;

#[derive(Default)]
pub(super) struct Interaction {
    active: Option<Active>,
    click: Option<Click>,
}

pub(in crate::session) struct ButtonPress {
    pub code: u32,
    device: u64,
    time: u32,
    previous: Option<Click>,
}

#[derive(PartialEq)]
enum Phase {
    First,
    Second,
    Interrupted,
}

struct Click {
    output: OutputId,
    edge: ResizeEdge,
    device: u64,
    time: u32,
    x: f64,
    y: f64,
    phase: Phase,
}

impl Click {
    fn near(&self, x: f64, y: f64) -> bool {
        (x - self.x).powi(2) + (y - self.y).powi(2) <= CLICK_RADIUS * CLICK_RADIUS
    }

    fn matches(&self, device: u64, time: u32, sample: Sample<'_>) -> bool {
        self.device == device
            && time.wrapping_sub(self.time) <= DOUBLE_CLICK_MS
            && self.near(sample.x, sample.y)
    }
}

impl ButtonPress {
    fn capture(&self, output: OutputId, edge: ResizeEdge, sample: Sample<'_>) -> Click {
        let double = self.previous.as_ref().is_some_and(|first| {
            first.output == output
                && first.matches(self.device, self.time, sample)
                && first.edge == edge
        });
        Click {
            output,
            edge,
            device: self.device,
            time: self.time,
            x: sample.x,
            y: sample.y,
            phase: if double { Phase::Second } else { Phase::First },
        }
    }
}

impl Interaction {
    // Only real motion outside the click radius can turn a held edge
    // into a resize drag. Other interruptions merely disarm the action.
    fn interrupt(&mut self) -> Option<Click> {
        if self.active.is_none() {
            return self.click.take();
        }
        if let Some(click) = &mut self.click {
            click.phase = Phase::Interrupted;
        }
        None
    }

    pub(super) fn retire_click(&mut self, output: OutputId) {
        if self
            .click
            .as_ref()
            .is_some_and(|click| click.output == output)
        {
            self.interrupt();
        }
    }
}

struct Active {
    id: GrabId,
    button: u32,
    kind: Kind,
    drag: Drag,
    preview: Preview,
}

impl State {
    // Take the prior click before anyone can consume this press. A client,
    // panel, second button or failed drag cannot leave it armed.
    pub(in crate::session) fn button_press(
        &mut self,
        code: u32,
        device: u64,
        time: u32,
    ) -> ButtonPress {
        let previous = self
            .workspaces
            .as_mut()
            .and_then(|lab| lab.interaction.interrupt());
        ButtonPress {
            code,
            device,
            time,
            previous,
        }
    }

    pub(in crate::session) fn clear_resize_click(&mut self) {
        if let Some(lab) = &mut self.workspaces {
            lab.interaction.interrupt();
        }
    }

    pub(in crate::session) fn click_motion(&mut self, x: f64, y: f64) {
        if let Some(lab) = &mut self.workspaces {
            lab.interaction.click.take_if(|click| !click.near(x, y));
        }
    }

    fn active_drag(&self) -> Option<&Active> {
        self.workspaces.as_ref()?.interaction.active.as_ref()
    }

    pub(in crate::session) fn drag_active(&self) -> bool {
        self.active_drag().is_some()
    }

    pub(in crate::session) fn drag_kind(&self) -> Option<Kind> {
        Some(self.active_drag()?.kind)
    }

    pub(in crate::session) fn drag_preview(&self) -> Option<&Preview> {
        Some(&self.active_drag()?.preview)
    }

    pub(in crate::session) fn drag_deadline(&self) -> Option<Instant> {
        self.started.checked_add(self.drag_preview()?.deadline?)
    }

    fn sample_drag<R>(
        &mut self,
        now: Instant,
        f: impl FnOnce(&mut Scene, &mut Interaction, Sample<'_>) -> Option<R>,
    ) -> Option<R> {
        if !self.pointer_inside {
            return None;
        }
        let location = self.pointer.current_location();
        let at = now.saturating_duration_since(self.started);
        self.with_drag_sample(at, location.x, location.y, f)?
    }

    // A withdrawn tile can still be visible during a failed or pending
    // flip. Match the old hit without ever restoring its input authority.
    pub(in crate::session) fn withdrawn_tile_hit(&self) -> bool {
        let Some(output) = self.pointer_output() else {
            return false;
        };
        let lab = self.workspaces.as_ref().unwrap();
        let point = self.pointer.current_location();
        self.layers.iter().any(|layer| {
            let Some(p) = layer.projection else {
                return false;
            };
            if p.target.output != output || layer.current(self) {
                return false;
            }
            // A preview is a compositor hit, independent of the owner's
            // input region. Popup overhangs belong only to the owner.
            match lab.presented_tile(p.target) {
                Some((_, Role::Preview, _)) => !p.popup && layer.body(point).is_some(),
                _ => layer.contains(point),
            }
        })
    }

    // Do not consult current modifiers for the matching release. All other
    // presses during the transaction drain independently through Control.
    pub(in crate::session) fn drag_press(&mut self, press: &ButtonPress) -> bool {
        let button = press.code;
        if !self.drag_active() {
            let mods = self.keyboard.modifier_state();
            if !mods.logo || self.captured() || self.workspace_modal() || self.shortcuts_inhibited()
            {
                return false;
            }
            let kind = match button {
                BTN_LEFT if mods.shift => Kind::Share,
                BTN_LEFT => Kind::Move,
                BTN_RIGHT => Kind::Resize,
                BTN_MIDDLE => Kind::Pan,
                _ => return false,
            };
            let location = self.pointer.current_location();
            // A modal may be visible on a different family without
            // having stolen keyboard focus. Its leaf gets a real click.
            if self.pointer_inside
                && let Some(layer) = self.layer_at(location)
                && self.modal_for(&layer.window).is_some()
            {
                return false;
            }
            if self.shell_ready()
                && let Some(output) = self.pointer_output()
            {
                let target = self.workspace_target_at(location);
                // A capped tile can be stationary while its divider is
                // still moving. A float's grip is independent of it.
                let lab = self.workspaces.as_ref().unwrap();
                let moving_divider = kind == Kind::Resize
                    && matches!(
                        target.and_then(|t| lab.presented_tile(t)),
                        Some((.., Layer::Tile))
                    )
                    && lab.navigation_mode(output).is_none();
                let started = self.sample_drag(Instant::now(), |scene, interaction, sample| {
                    if moving_divider {
                        return None;
                    }
                    let id = if kind == Kind::Pan {
                        scene.begin_pan(output)?
                    } else {
                        scene.control_mut().begin_grab(target?, Grab::Drag)?
                    };
                    // Only this newly acquired grab is ours to release when
                    // the confirmed source rejects a clipped or stale hit.
                    let Some((drag, preview)) =
                        Drag::begin(scene, id, kind, sample).and_then(|mut drag| {
                            let preview = drag.update(scene, sample)?;
                            Some((drag, preview))
                        })
                    else {
                        scene.control_mut().end_grab(id);
                        return None;
                    };
                    if kind == Kind::Resize
                        && let Some(edge) = drag.resize_edge(scene, sample)
                    {
                        interaction.click = Some(press.capture(output, edge, sample));
                    }
                    interaction.active = Some(Active {
                        id,
                        button,
                        kind,
                        drag,
                        preview,
                    });
                    Some(())
                });
                if started.is_some() {
                    self.invalidate_activation();
                    self.dirty = true;
                    self.refocus();
                }
            }
        }
        self.control_mut().unwrap().consume(button);
        self.trigger = None;
        true
    }

    pub(in crate::session) fn update_drag(&mut self, now: Instant) {
        let updated = self.sample_drag(now, |scene, interaction, sample| {
            let active = interaction.active.as_mut()?;
            active.preview = active.drag.update(scene, sample)?;
            Some(())
        });
        if updated.is_some() {
            self.dirty = true;
        } else {
            self.cancel_drag();
        }
    }

    pub(in crate::session) fn tick_drag(&mut self, now: Instant) {
        if self.drag_deadline().is_some_and(|at| now >= at) {
            self.update_drag(now);
        }
    }

    fn drag_blocked(&self, id: GrabId) -> bool {
        // A shell drag keeps the original keyboard focus. Its source can
        // acquire a modal of its own while hovering an unrelated family.
        !self.keyboard_active
            || !self.pointer_inside
            || self.shortcuts_inhibited()
            || self.captured()
            || self.workspace_modal()
            || id.target().is_some_and(|target| {
                let lab = self.workspaces.as_ref().unwrap();
                lab.modal_leaf(&self.space, target.placement.window)
                    .is_some()
            })
    }

    fn covered_edge(&self) -> bool {
        self.layer_at_point(Band::Above, self.pointer.current_location())
            .is_some()
    }

    // Losing the frontmost hit even for one confirmed frame breaks a
    // sequence. In particular a non-grabbing popup need not move the pointer.
    pub(super) fn confirm_click(&mut self, output: OutputId) {
        let interaction = &self.workspaces.as_ref().unwrap().interaction;
        if interaction
            .click
            .as_ref()
            .is_some_and(|click| click.output == output && click.phase != Phase::Interrupted)
            && (self.covered_edge()
                || self
                    .sample_drag(Instant::now(), |_, interaction, sample| {
                        interaction
                            .click
                            .as_ref()?
                            .edge
                            .displayed(sample)
                            .then_some(())
                    })
                    .is_none())
        {
            self.clear_resize_click();
        }
    }

    pub(in crate::session) fn reconcile_drag(&mut self) {
        if self
            .workspaces
            .as_ref()
            .is_some_and(|lab| lab.interaction.click.is_some())
            && (self.navigation_blocked() || self.workspace_modal() || self.captured())
        {
            self.clear_resize_click();
        }
        if let Some(active) = self.active_drag()
            && (self.drag_blocked(active.id)
                || !active
                    .drag
                    .current(&self.workspaces.as_ref().unwrap().scene))
        {
            self.cancel_drag();
        }
    }

    pub(super) fn drag_unplugged(&mut self, output: OutputId) {
        self.workspaces
            .as_mut()
            .unwrap()
            .interaction
            .retire_click(output);
        if let Some(active) = self.active_drag()
            && (active.id.output() == output || self.pointer_output() == Some(output))
        {
            self.cancel_drag();
        }
    }

    pub(in crate::session) fn drag_revoked(&mut self, id: GrabId) {
        if self.active_drag().is_some_and(|active| active.id == id) {
            self.cancel_drag();
        }
    }

    pub(in crate::session) fn drag_release(&mut self, button: u32, release: Option<u64>) {
        if self
            .active_drag()
            .is_none_or(|active| active.button != button)
        {
            return;
        }
        let (active, click) = self.take_drag().unwrap();
        let action = if let Some(device) = release
            && !self.drag_blocked(active.id)
            && (click.is_none() || !self.covered_edge())
        {
            let keyboard = click
                .as_ref()
                .filter(|click| click.phase == Phase::Second)
                .and_then(|_| self.focused_target());
            self.sample_drag(Instant::now(), |scene, interaction, sample| {
                let Some(click) = click else {
                    return active.drag.finish(scene, sample);
                };
                // Only the interval between presses matters. An unchanged
                // second press can stay held until the user lets go.
                if click.device != device || !click.near(sample.x, sample.y) {
                    return None;
                }
                match click.phase {
                    Phase::Second => {
                        active.drag.finish_edge(scene, sample, click.edge, keyboard);
                        None
                    }
                    Phase::First => {
                        if active.drag.resize_edge(scene, sample) == Some(click.edge) {
                            interaction.click = Some(click);
                        }
                        None
                    }
                    Phase::Interrupted => None,
                }
            })
        } else {
            None
        };
        self.end_drag(active.id, action);
    }

    fn take_drag(&mut self) -> Option<(Active, Option<Click>)> {
        let interaction = &mut self.workspaces.as_mut()?.interaction;
        let click = interaction.click.take();
        Some((interaction.active.take()?, click))
    }

    pub(in crate::session) fn cancel_drag(&mut self) {
        if let Some((active, _)) = self.take_drag() {
            self.end_drag(active.id, None);
        }
    }

    fn end_drag(&mut self, id: GrabId, action: Option<Action>) {
        // Unplugging the last head can leave no subsequent draw.
        self.workspaces.as_mut().unwrap().ghost = None;
        self.end_workspace_grab(id);
        if let Some(Action::Moved(placement)) = action {
            self.follow_workspace_move(placement);
        }
        self.dirty = true;
        self.refocus();
    }
}
