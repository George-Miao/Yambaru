//! One seat's workspace navigation. The input owner routes gestures through
//! the final edge and cancels on capture, sleep or output geometry changes.
//! Browsing is passive. A drop edits only the displayed card's layout;
//! switching the active desktop still requires applying a returned action.

pub mod corners;
mod thumbnail;

pub use thumbnail::Thumbnail;

use crate::{Desktop, OutputId, WorkspaceId};

const LOCK: f64 = 12.;
const SWITCH: f64 = 96.;
const PINCH: f64 = 0.8;

/// Logical pixels per overview step for scrolling and two-finger touch.
pub const STEP: f64 = 48.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Swipe,
    Pinch,
}

/// Keep this token with the corresponding backend sequence. A late update or
/// end cannot act on the next gesture, even from the same device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Sequence {
    device: u64,
    kind: Kind,
    serial: u64,
}

impl Sequence {
    pub fn device(self) -> u64 {
        self.device
    }

    pub fn kind(self) -> Kind {
        self.kind
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Pan {
        output: OutputId,
        workspace: WorkspaceId,
        delta: i32,
    },
    Activate {
        output: OutputId,
        workspace: WorkspaceId,
    },
}

/// Paint-only displacement from the original view, never an incremental
/// change to the last frame. Cards are ordered around `selected`, not `origin`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preview {
    Pan {
        output: OutputId,
        workspace: WorkspaceId,
        delta: i32,
    },
    Switch {
        output: OutputId,
        origin: WorkspaceId,
        destination: WorkspaceId,
        axis: Axis,
        delta: i32,
    },
    Overview {
        output: OutputId,
        origin: WorkspaceId,
        previous: Option<WorkspaceId>,
        selected: WorkspaceId,
        next: Option<WorkspaceId>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cards {
    index: usize,
    previous: Option<WorkspaceId>,
    center: WorkspaceId,
    next: Option<WorkspaceId>,
}

impl Cards {
    fn at(list: &[WorkspaceId], index: usize) -> Option<Self> {
        let center = *list.get(index)?;
        Some(Self {
            index,
            previous: index.checked_sub(1).map(|i| list[i]),
            center,
            next: list.get(index + 1).copied(),
        })
    }

    fn contains(self, id: WorkspaceId) -> bool {
        self.center == id || self.previous == Some(id) || self.next == Some(id)
    }
}

/// Physical direction of a strip or a workspace slide. Fixed at gesture start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, Default)]
struct Motion {
    x: f64,
    y: f64,
    axis: Option<Axis>,
    // The workspace already visible beside the origin when the fingers
    // took over an unfinished switch, and the origin's offset at that time.
    caught: Option<(WorkspaceId, f64)>,
}

impl Motion {
    fn distance(self, axis: Axis) -> f64 {
        match axis {
            Axis::Horizontal => self.x,
            Axis::Vertical => self.y,
        }
    }

    fn offset(self, axis: Axis) -> f64 {
        self.distance(axis) + self.caught.map_or(0., |(_, offset)| offset)
    }

    fn crosses(self, axis: Axis) -> bool {
        let travel = self.distance(axis);
        // Completing a previous slide is not a second workspace switch.
        // Require a deliberate stroke *and* enough of the requested page.
        travel.abs() >= SWITCH && self.offset(axis) * travel.signum() >= SWITCH
    }

    fn update(&mut self, dx: f64, dy: f64) {
        let limit = f64::from(i32::MAX);
        self.x = (self.x + dx).clamp(-limit, limit);
        self.y = (self.y + dy).clamp(-limit, limit);
        let x = self.x.abs();
        let y = self.y.abs();
        if self.axis.is_none() && x.max(y) >= LOCK && x != y {
            self.axis = Some(if x > y {
                Axis::Horizontal
            } else {
                Axis::Vertical
            });
        }
    }
}

/// A renderer returns this token with the cards it actually showed. Opening
/// the same workspace twice must not reuse a receipt from the first session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Labels {
    session: u64,
    selected: usize,
}

impl Labels {
    /// One-based workspace ordinal, not a position within the viewport.
    pub fn selected(self) -> usize {
        self.selected
    }
}

#[derive(Debug)]
struct Overview {
    device: Option<u64>,
    cards: Cards,
    order: Box<[WorkspaceId]>,
    remainder: f64,
    prefix: Option<(u64, usize)>,
}

impl Overview {
    fn new(device: Option<u64>, cards: Cards, order: &[WorkspaceId]) -> Self {
        Self {
            device,
            cards,
            order: order.into(),
            remainder: 0.,
            prefix: None,
        }
    }

    fn step(&mut self, steps: isize) {
        let index = self
            .cards
            .index
            .saturating_add_signed(steps)
            .min(self.order.len() - 1);
        self.cards = Cards::at(&self.order, index).expect("selected in bounds");
        self.remainder = 0.;
        self.prefix = None;
    }

    fn digit(&mut self, device: u64, digit: u8) -> Option<WorkspaceId> {
        let prefix = self
            .prefix
            .take()
            .filter(|&(id, _)| id == device)
            .map_or(0, |(_, n)| n);
        if digit > 9 || (prefix == 0 && digit == 0) {
            return None;
        }
        let number = prefix.checked_mul(10)?.checked_add(usize::from(digit))?;
        // Three consecutive positive ordinals cannot be prefixes of one
        // another. An exact match never needs a timeout or a trailing Enter.
        let start = self.cards.index.saturating_sub(1);
        let end = (self.cards.index + 2).min(self.order.len());
        if (start..end).contains(&(number - 1)) {
            return Some(self.order[number - 1]);
        }
        for mut candidate in start + 1..=end {
            while candidate > number {
                candidate /= 10;
            }
            if candidate == number {
                self.prefix = Some((device, number));
                break;
            }
        }
        None
    }
}

#[derive(Debug)]
enum Mode {
    Swipe(Sequence, Axis, Motion),
    Pinch(Sequence, f64),
    Overview(Overview),
}

#[derive(Debug)]
struct Session {
    output: OutputId,
    origin: Cards,
    mode: Mode,
}

impl Session {
    fn start(
        desktop: &Desktop,
        output: OutputId,
        mode: impl FnOnce(Cards) -> Mode,
    ) -> Option<Self> {
        let id = desktop.active(output)?;
        let list = desktop.list(output)?;
        let index = list.iter().position(|&item| item == id)?;
        let origin = Cards::at(list, index)?;
        Some(Self {
            output,
            origin,
            mode: mode(origin),
        })
    }

    fn valid(&self, desktop: &Desktop) -> bool {
        let Some(list) = desktop.list(self.output) else {
            return false;
        };
        desktop.active(self.output) == Some(self.origin.center)
            && match &self.mode {
                // Never renumber a card just because it scrolled out of view.
                Mode::Overview(overview) => list == overview.order.as_ref(),
                Mode::Swipe(_, _, motion)
                    if motion
                        .caught
                        .is_some_and(|(id, _)| desktop.output(id) != Some(self.output)) =>
                {
                    false
                }
                _ => Cards::at(list, self.origin.index) == Some(self.origin),
            }
    }

    fn preview(&self) -> Option<Preview> {
        let output = self.output;
        let origin = self.origin.center;
        match self.mode {
            Mode::Overview(Overview { cards, .. }) => Some(Preview::Overview {
                output,
                origin,
                previous: cards.previous,
                selected: cards.center,
                next: cards.next,
            }),
            Mode::Swipe(_, pan, motion) => {
                let axis = motion.axis?;
                if axis == pan {
                    let delta = motion.distance(axis).round() as i32;
                    if delta == 0 {
                        return None;
                    }
                    Some(Preview::Pan {
                        output,
                        workspace: origin,
                        delta: -delta,
                    })
                } else {
                    let distance = motion.offset(axis);
                    let delta = distance.round() as i32;
                    let destination = match motion.caught {
                        Some((id, offset))
                            if distance == 0. || offset.signum() == distance.signum() =>
                        {
                            id
                        }
                        None if distance == 0. => return None,
                        _ if distance < 0. => self.origin.next?,
                        _ => self.origin.previous?,
                    };
                    Some(Preview::Switch {
                        output,
                        origin,
                        destination,
                        axis,
                        delta,
                    })
                }
            }
            Mode::Pinch(..) => None,
        }
    }
}

/// Single-owner navigation state. Device IDs identify live device generations.
#[derive(Debug, Default)]
pub struct Navigation {
    serial: u64,
    session: Option<Session>,
}

impl Navigation {
    /// Includes undecided gestures before a preview appears.
    pub fn active(&self) -> bool {
        self.session.is_some()
    }

    pub fn sequence(&self) -> Option<Sequence> {
        match self.session.as_ref()?.mode {
            Mode::Swipe(seq, ..) | Mode::Pinch(seq, _) => Some(seq),
            Mode::Overview(_) => None,
        }
    }

    pub fn preview(&self) -> Option<Preview> {
        self.session.as_ref()?.preview()
    }

    /// Continuous logical travel, including the exact confirmed position
    /// of a caught slide. Only the output knows where to snap the seam.
    pub fn switch_offset(&self) -> Option<f64> {
        let Mode::Swipe(_, pan, motion) = self.session.as_ref()?.mode else {
            return None;
        };
        let axis = motion.axis?;
        (axis != pan).then(|| motion.offset(axis))
    }

    pub fn swipe_origin(&self) -> Option<WorkspaceId> {
        let session = self.session.as_ref()?;
        matches!(session.mode, Mode::Swipe(..)).then_some(session.origin.center)
    }

    /// Revalidate after desktop mutations, including before rendering. The
    /// original and browsed neighborhoods must have the same live identities.
    pub fn reconcile(&mut self, desktop: &Desktop) {
        if self.session.as_ref().is_some_and(|s| !s.valid(desktop)) {
            self.cancel();
        }
    }

    /// `can_start` must exclude existing seat captures and held buttons.
    pub fn begin(
        &mut self,
        desktop: &Desktop,
        output: OutputId,
        device: u64,
        kind: Kind,
        pan: Axis,
        can_start: bool,
    ) -> Option<Sequence> {
        self.reconcile(desktop);
        if !can_start || self.active() {
            return None;
        }
        let seq = Sequence {
            device,
            kind,
            serial: self.serial.checked_add(1)?,
        };
        let session = Session::start(desktop, output, |_| match kind {
            Kind::Swipe => Mode::Swipe(seq, pan, Motion::default()),
            Kind::Pinch => Mode::Pinch(seq, 1.),
        })?;
        self.serial = seq.serial;
        self.session = Some(session);
        Some(seq)
    }

    /// Direct logical finger motion. The dominant physical axis locks once.
    /// Negative motion reveals later members or the next workspace.
    pub fn swipe(&mut self, desktop: &Desktop, seq: Sequence, dx: f64, dy: f64) {
        self.reconcile(desktop);
        if let Some(Session {
            mode: Mode::Swipe(owner, _, motion),
            ..
        }) = &mut self.session
            && *owner == seq
        {
            if dx.is_finite() && dy.is_finite() {
                motion.update(dx, dy);
            } else {
                self.cancel();
            }
        }
    }

    /// Take over a confirmed switch on the first axis-locked swipe update.
    /// Subsequent updates are relative to this same frame, not the previous
    /// preview. A pan or an update from another sequence cannot acquire it.
    pub fn catch_slide(&mut self, seq: Sequence, axis: Axis, neighbor: WorkspaceId, offset: f64) {
        if let Some(Session {
            mode: Mode::Swipe(owner, pan, motion),
            ..
        }) = &mut self.session
            && *owner == seq
            && *pan != axis
            && motion.axis == Some(axis)
            && offset.is_finite()
            && offset != 0.
            && motion.caught.is_none()
        {
            motion.caught = Some((neighbor, offset));
        }
    }

    /// Absolute scale since begin. Only a completed inward gesture enters
    /// overview; spreading back out before release reverses the request.
    pub fn pinch(&mut self, desktop: &Desktop, seq: Sequence, scale: f64) {
        self.reconcile(desktop);
        if let Some(Session {
            mode: Mode::Pinch(owner, current),
            ..
        }) = &mut self.session
            && *owner == seq
        {
            if scale.is_finite() && scale > 0. {
                *current = scale;
            } else {
                self.cancel();
            }
        }
    }

    pub fn end(&mut self, desktop: &Desktop, seq: Sequence, cancelled: bool) -> Option<Action> {
        self.reconcile(desktop);
        if self.sequence() != Some(seq) {
            return None;
        }
        let mut session = self.session.take()?;
        if cancelled {
            return None;
        }
        match session.mode {
            Mode::Pinch(_, scale) if scale <= PINCH => {
                session.mode = Mode::Overview(Overview::new(
                    Some(seq.device),
                    session.origin,
                    desktop.list(session.output)?,
                ));
                self.session = Some(session);
                None
            }
            Mode::Swipe(_, _, motion) => match session.preview()? {
                Preview::Pan {
                    output,
                    workspace,
                    delta,
                } => Some(Action::Pan {
                    output,
                    workspace,
                    delta,
                }),
                Preview::Switch {
                    output,
                    destination,
                    axis,
                    ..
                } if motion.crosses(axis) => Some(Action::Activate {
                    output,
                    workspace: destination,
                }),
                _ => None,
            },
            _ => None,
        }
    }

    /// Keyboard entry uses the same cards and confirmation path as pinch.
    pub fn overview(&mut self, desktop: &Desktop, output: OutputId, can_start: bool) -> bool {
        self.reconcile(desktop);
        if !can_start || self.active() {
            return false;
        }
        let Some(serial) = self.serial.checked_add(1) else {
            return false;
        };
        let Some(list) = desktop.list(output) else {
            return false;
        };
        self.session = Session::start(desktop, output, |cards| {
            Mode::Overview(Overview::new(None, cards, list))
        });
        self.serial = serial;
        self.active()
    }

    pub fn labels(&self) -> Option<Labels> {
        let Mode::Overview(overview) = &self.session.as_ref()?.mode else {
            return None;
        };
        Some(Labels {
            session: self.serial,
            selected: overview.cards.index + 1,
        })
    }

    pub fn step(&mut self, desktop: &Desktop, shown: Labels, forward: bool) {
        self.step_by(desktop, shown, if forward { 1 } else { -1 });
    }

    /// Browse relative to the latest selection, even between flips. Only
    /// confirmation and drops require the exact selection to be displayed.
    pub fn step_by(&mut self, desktop: &Desktop, shown: Labels, steps: isize) {
        self.reconcile(desktop);
        if steps != 0
            && shown.session == self.serial
            && let Some(Session {
                mode: Mode::Overview(overview),
                ..
            }) = &mut self.session
        {
            overview.step(steps);
        }
    }

    /// Accumulate only a visible number. A match names a card for the same
    /// confirmation path as a click; it cannot activate the workspace itself.
    pub fn jump(
        &mut self,
        desktop: &Desktop,
        shown: Labels,
        device: u64,
        digit: u8,
    ) -> Option<WorkspaceId> {
        self.reconcile(desktop);
        if self.labels()? != shown {
            return None;
        }
        let Mode::Overview(overview) = &mut self.session.as_mut()?.mode else {
            return None;
        };
        overview.digit(device, digit)
    }

    /// Positive scroll-axis distance selects later cards. Discard overtravel
    /// at the list boundaries so a reversal can immediately browse back.
    pub fn browse(&mut self, desktop: &Desktop, dy: f64) {
        self.reconcile(desktop);
        let Some(Session {
            mode: Mode::Overview(overview),
            ..
        }) = &mut self.session
        else {
            return;
        };
        if !dy.is_finite() {
            self.cancel();
            return;
        }
        let distance = overview.remainder + dy;
        let steps = (distance / STEP) as isize;
        if steps != 0 {
            overview.step(steps);
        }
        overview.remainder = if (distance < 0. && overview.cards.previous.is_none())
            || (distance > 0. && overview.cards.next.is_none())
        {
            0.
        } else {
            distance % STEP
        };
    }

    /// Return confirms the current selection. A pointer hit may instead name
    /// one of the three displayed cards. Never activate a hidden or stale ID.
    pub fn confirm(&mut self, desktop: &Desktop, card: Option<WorkspaceId>) -> Option<Action> {
        self.reconcile(desktop);
        let session = self.session.as_ref()?;
        let Mode::Overview(Overview { cards, .. }) = session.mode else {
            return None;
        };
        let workspace = card.unwrap_or(cards.center);
        if !cards.contains(workspace) {
            return None;
        }
        // Explicitly picking the current card can resynchronize another
        // display. A cancellation or a stale card must never do that.
        let output = session.output;
        self.cancel();
        Some(Action::Activate { output, workspace })
    }

    pub fn remove_device(&mut self, device: u64) {
        let Some(session) = &mut self.session else {
            return;
        };
        let source = match &mut session.mode {
            Mode::Swipe(seq, ..) | Mode::Pinch(seq, _) => Some(seq.device),
            Mode::Overview(overview) => {
                if overview.prefix.is_some_and(|(id, _)| id == device) {
                    overview.prefix = None;
                }
                overview.device
            }
        };
        if source == Some(device) {
            self.cancel();
        }
    }

    pub fn cancel(&mut self) {
        self.session = None;
    }
}

#[cfg(test)]
mod tests;
