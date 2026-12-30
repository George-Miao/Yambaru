//! A panel keeps its first confirmed card until release. A second finger
//! irrevocably changes a possible tap or drop into browsing. Contact routing
//! outside this module drains the remaining fingers even after cancellation.

use smithay::utils::{Logical, Point};
use yambaru_core::WorkspaceId;
use yambaru_core::geometry::Point as Origin;
use yambaru_core::navigation::{Labels, Preview, STEP, Thumbnail};

use super::State;
use crate::native::Touch;
use crate::session::layer::Band;

type Position = Point<f64, Logical>;
const SLOP: f64 = 8.;

struct Finger {
    slot: u32,
    point: Position,
}

struct Press {
    origin: Position,
    card: Option<WorkspaceId>,
    tile: Option<Thumbnail>,
    moved: bool,
    target: Option<(Thumbnail, Origin)>,
}

enum Mode {
    Primary(Box<Press>),
    Browse { other: Finger, baseline: f64 },
}

pub(super) struct Sequence {
    device: u64,
    pub(super) head: usize,
    shown: Labels,
    primary: Finger,
    mode: Mode,
}

impl Press {
    fn release(&self, state: &mut State, seq: &Sequence) {
        let point = seq.primary.point;
        if covered(state, self.origin) || covered(state, point) {
            return;
        }
        if !self.moved {
            if let Some(card) = self.card
                && state.card_at(point) == Some(card)
            {
                state.confirm(Some(card));
            }
            return;
        }
        // A client may have disappeared under either end of a stationary
        // drag. Never drop on its replacement, even in the same slot.
        let (Some(from), Some((to, at))) = (self.tile, self.target) else {
            return;
        };
        if state.thumbnail_at(self.origin).map(|(tile, _)| tile) != self.tile
            || state.thumbnail_at(point) != self.target
        {
            return;
        }
        let lab = state.workspaces.as_mut().unwrap();
        let spec = lab.heads[&seq.head].1;
        if lab
            .navigation
            .reorder(&mut lab.scene, seq.shown, from, (to, at), spec, |id| {
                lab.clients[&lab.members[&id]].state()
            })
        {
            state.navigation_changed();
        }
    }
}

fn covered(state: &State, point: Position) -> bool {
    state.layer_at_point(Band::Above, point).is_some()
}

impl Sequence {
    fn motion(&mut self, state: &State, slot: u32, raw: (f64, f64)) -> bool {
        let Some(point) = state.panel_point(self.head, raw) else {
            return false;
        };
        if covered(state, point) {
            return false;
        }
        if slot == self.primary.slot {
            self.primary.point = point;
            if let Mode::Primary(press) = &mut self.mode {
                let delta = point - press.origin;
                press.moved |= delta.x * delta.x + delta.y * delta.y > SLOP * SLOP;
                if press.moved && press.tile.is_some() {
                    press.target = state.thumbnail_at(point);
                }
            }
        } else if let Mode::Browse { other, .. } = &mut self.mode
            && other.slot == slot
        {
            other.point = point;
        }
        true
    }

    fn browse(&mut self, state: &mut State) {
        let Mode::Browse { other, baseline } = &mut self.mode else {
            return;
        };
        // Sum both deltas once per hardware frame. Opposing motions of a
        // pinch cannot cause an intermediate step at the end of a list.
        let center = (self.primary.point.y + other.point.y) / 2.;
        let distance = *baseline - center;
        let steps = (distance / STEP) as isize;
        let lab = state.workspaces.as_mut().unwrap();
        let before = lab.navigation.preview();
        if steps != 0 {
            lab.navigation
                .step_by(lab.scene.desktop(), self.shown, steps);
        }
        let after = lab.navigation.preview();
        if let Some(Preview::Overview { previous, next, .. }) = after {
            let end = if distance < 0. { previous } else { next };
            *baseline = if end.is_none() {
                center
            } else {
                center + distance % STEP
            };
        }
        if before != after {
            state.navigation_changed();
        }
    }
}

impl State {
    pub(in crate::session) fn cancel_overview_touch(&mut self, device: Option<u64>) {
        if let Some(lab) = &mut self.workspaces {
            lab.input
                .touch
                .take_if(|seq| device.is_none_or(|d| d == seq.device));
        }
    }

    pub(in crate::session) fn overview_down(
        &mut self,
        device: u64,
        slot: u32,
        head: usize,
        point: Position,
        first: bool,
    ) {
        self.reconcile_navigation();
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        let primary = lab.input.touch.take();
        let Some(cards) = lab.shown_cards() else {
            return;
        };
        if lab.heads.get(&head).is_none_or(|h| h.0 != cards.output) {
            return;
        }
        let shown = cards.labels;
        if self.captured() || self.picker_blocks() || covered(self, point) {
            return;
        }
        let finger = Finger { slot, point };
        let seq = if first {
            Sequence {
                device,
                head,
                shown,
                primary: finger,
                mode: Mode::Primary(Box::new(Press {
                    origin: point,
                    card: self.card_at(point),
                    tile: self.thumbnail_at(point).map(|(tile, _)| tile),
                    moved: false,
                    target: None,
                })),
            }
        } else {
            let Some(mut seq) = primary else { return };
            if seq.device != device
                || seq.head != head
                || seq.shown != shown
                || !matches!(seq.mode, Mode::Primary(_))
                || covered(self, seq.primary.point)
            {
                return;
            }
            seq.mode = Mode::Browse {
                other: finger,
                baseline: (seq.primary.point.y + point.y) / 2.,
            };
            seq
        };
        self.workspaces.as_mut().unwrap().input.touch = Some(seq);
    }

    pub(in crate::session) fn overview_touch(&mut self, device: u64, phase: Touch) {
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        let Some(mut seq) = lab.input.touch.take_if(|seq| seq.device == device) else {
            return;
        };
        if self.captured() || self.picker_blocks() {
            return;
        }
        if let Mode::Browse { other, .. } = &seq.mode
            && (covered(self, seq.primary.point) || covered(self, other.point))
        {
            return;
        }
        match phase {
            Touch::Motion { slot, position, .. } => {
                if !seq.motion(self, slot, position) {
                    return;
                }
            }
            Touch::Frame => seq.browse(self),
            Touch::Up { slot, .. } => {
                match &seq.mode {
                    Mode::Primary(press) if slot == seq.primary.slot => {
                        let lab = self.workspaces.as_ref().unwrap();
                        if lab
                            .shown_cards()
                            .is_some_and(|cards| cards.labels == seq.shown)
                        {
                            press.release(self, &seq);
                        }
                    }
                    Mode::Browse { .. } => seq.browse(self),
                    _ => {}
                }
                return;
            }
            Touch::Cancel | Touch::Down { .. } => unreachable!(),
        }
        self.workspaces.as_mut().unwrap().input.touch = Some(seq);
    }
}
