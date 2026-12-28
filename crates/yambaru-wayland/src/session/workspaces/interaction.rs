//! A shell drag owns one Control grab and its initiating consumed button.
//! The compositor never sends a pointer press for this transaction.

use std::time::Instant;

use yambaru_core::OutputId;
use yambaru_core::control::{Grab, GrabId};
use yambaru_core::drag::{Action, Drag, Kind, Preview, Sample};
use yambaru_core::scene::Scene;

use super::State;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

#[derive(Default)]
pub(super) struct Interaction(Option<Active>);

struct Active {
    id: GrabId,
    button: u32,
    kind: Kind,
    drag: Drag,
    preview: Preview,
}

impl State {
    fn active_drag(&self) -> Option<&Active> {
        self.workspaces.as_ref()?.interaction.0.as_ref()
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

    // Do not consult current modifiers for the matching release. All other
    // presses during the transaction drain independently through Control.
    pub(in crate::session) fn drag_press(&mut self, button: u32) -> bool {
        if !self.drag_active() {
            let mods = self.keyboard.modifier_state();
            if !mods.logo || self.captured() || self.workspace_modal() {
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
                let started = self.sample_drag(Instant::now(), |scene, interaction, sample| {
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
                    interaction.0 = Some(Active {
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
            let active = interaction.0.as_mut()?;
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
            || self.captured()
            || self.workspace_modal()
            || id.target().is_some_and(|target| {
                let lab = self.workspaces.as_ref().unwrap();
                lab.modal_leaf(&self.space, target.placement.window)
                    .is_some()
            })
    }

    pub(in crate::session) fn reconcile_drag(&mut self) {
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

    pub(in crate::session) fn drag_release(&mut self, button: u32, cancelled: bool) {
        if self
            .active_drag()
            .is_none_or(|active| active.button != button)
        {
            return;
        }
        let active = self.take_drag().unwrap();
        let action = if cancelled || self.drag_blocked(active.id) {
            None
        } else {
            self.sample_drag(Instant::now(), |scene, _, sample| {
                active.drag.finish(scene, sample)
            })
        };
        self.end_drag(active.id, action);
    }

    fn take_drag(&mut self) -> Option<Active> {
        self.workspaces.as_mut()?.interaction.0.take()
    }

    pub(in crate::session) fn cancel_drag(&mut self) {
        if let Some(active) = self.take_drag() {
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
