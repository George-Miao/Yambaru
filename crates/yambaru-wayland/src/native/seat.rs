use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

use super::devices::{Nodes, Source};
use super::{Config, Tablet, Touch};
use crate::{Trackpad, TrackpadError};

const BTN_LEFT: u32 = 0x110;

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Motion {
        delta: (f64, f64),
        raw: (f64, f64),
        time_us: u64,
    },

    /// The physical connection producing this logical edge. The last
    /// holder may differ from the first. On cancellation, abort any
    /// transfer before balancing the button.
    Button {
        device: u64,
        code: u32,
        down: bool,
        time: u32,
        cancelled: bool,
    },

    /// Another connection pressed an already held button. Disqualify
    /// single-device clicks without changing the logical grab.
    ButtonShared {
        code: u32,
    },

    /// First down and last up share the original connection even when
    /// another keyboard holds the same code across that connection's loss.
    Key {
        device: u64,
        code: u32,
        down: bool,
        time: u32,
        cancelled: bool,
    },

    /// Retire persistent input state, including gestures whose last finger
    /// is already up. This is not a user activity event.
    DeviceLost {
        device: u64,
    },

    /// Disarm repeat and release actions without generating an XKB up.
    KeyRevoked {
        device: u64,
        code: u32,
    },

    Axis {
        device: u64,
        frame: AxisFrame,
    },
    Touch {
        device: u64,
        phase: Touch,
    },
    Tablet {
        device: u64,
        sample: Tablet,
    },
    Gesture {
        device: u64,
        kind: Gesture,
        phase: Phase,
        fingers: u32,
        time: u32,
        owner: Owner,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Begin,
    Update {
        delta: (f64, f64),
        scale: f64,
        rotation: f64,
    },
    End {
        cancelled: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Client,
    Navigation,
}

/// The most recently begun libinput gesture, not a delivery or display
/// receipt. An older gesture ending on a different device cannot replace it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureInfo {
    device: u64,
    pub kind: Gesture,
    pub fingers: u32,
    /// None for residual three-finger swipes reserved for native drag.
    pub owner: Option<Owner>,
    pub state: GestureState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureState {
    Active,
    Ended,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub motions: u64,
    pub pad_motions: u64,
    pub gain_applications: u64,
    pub swipes_3: u64,
    pub swipes_4: u64,
    pub last_gesture: Option<GestureInfo>,

    /// Logical BTN_LEFT edges, including balancing releases.
    pub presses: u64,
    pub releases: u64,
    pub last_press_us: Option<u64>,
    pub first_motion_after_press_us: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Key(u32),
    Button(u32),
}

// Linux evdev codes, before the XKB offset or any layout remapping.
// The binding compiler and the physical seat must agree on the reservation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum VtKey {
    Ctrl,
    Alt,
    ShiftOrSuper,
    Function(u8),
    Other,
}

impl VtKey {
    const ALT: [u32; 2] = [56, 100];
    const CTRL: [u32; 2] = [29, 97];
    const FUNCTIONS: [u32; 12] = [59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88];

    // Qualify one keyboard before combining masks. A modifier on another
    // connection cannot make this device a self-contained escape route.
    pub(super) fn mask(has_key: impl Fn(u32) -> bool) -> u16 {
        if !Self::CTRL.into_iter().any(&has_key) || !Self::ALT.into_iter().any(&has_key) {
            return 0;
        }
        let mut mask = 0;
        for (bit, code) in Self::FUNCTIONS.into_iter().enumerate() {
            if has_key(code) {
                mask |= 1 << bit;
            }
        }
        mask
    }
}

impl From<u32> for VtKey {
    fn from(code: u32) -> Self {
        match code {
            42 | 54 | 125 | 126 => Self::ShiftOrSuper,
            _ if Self::CTRL.contains(&code) => Self::Ctrl,
            _ if Self::ALT.contains(&code) => Self::Alt,
            _ => Self::FUNCTIONS
                .iter()
                .position(|&key| key == code)
                .map_or(Self::Other, |bit| Self::Function(bit as u8 + 1)),
        }
    }
}

// Exactly one holder carries the logical press. The first connection
// remains responsible for a key until the last physical holder lets go.
struct Press {
    device: u64,
    control: Control,
    claim: Claim,
}

enum Claim {
    Owner,
    Duplicate,
    Inherited(u64),
    Revoked(u64),
}

impl Press {
    fn revoke(&mut self, device: u64) -> Option<Event> {
        if let (Control::Key(code), Claim::Inherited(origin)) = (self.control, &self.claim)
            && *origin == device
        {
            self.claim = Claim::Revoked(device);
            return Some(Event::KeyRevoked { device, code });
        }
        None
    }
}

#[derive(Clone, Copy)]
struct Sequence {
    device: u64,
    kind: Gesture,
    fingers: u32,
    owner: Option<Owner>,
}

impl Sequence {
    fn finish(self, stats: &mut Stats, cancelled: bool) {
        if let Some(last) = &mut stats.last_gesture
            && last.device == self.device
            && last.kind == self.kind
        {
            last.state = if cancelled {
                GestureState::Cancelled
            } else {
                GestureState::Ended
            };
        }
    }

    fn event(self, phase: Phase, time: u32) -> Option<Event> {
        Some(Event::Gesture {
            device: self.device,
            kind: self.kind,
            phase,
            fingers: self.fingers,
            time,
            owner: self.owner?,
        })
    }
}

// Libinput terminates horizontal and vertical finger axes independently.
// The source needs the active axes to balance disconnects; the receiving
// seat additionally latches routing at the start of each device's stream.
#[derive(Default)]
pub(crate) struct FingerScroll<T>(Vec<Stream<T>>);

struct Stream<T> {
    device: u64,
    horizontal: bool,
    vertical: bool,
    route: T,
}

impl<T: Copy> FingerScroll<T> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn update(&mut self, device: u64, frame: &AxisFrame, route: T) -> T {
        if let Some(index) = self.0.iter().position(|stream| stream.device == device) {
            let stream = &mut self.0[index];
            stream.horizontal = !frame.stop.0 && (stream.horizontal || frame.axis.0 != 0.);
            stream.vertical = !frame.stop.1 && (stream.vertical || frame.axis.1 != 0.);
            let route = stream.route;
            if !stream.horizontal && !stream.vertical {
                self.0.swap_remove(index);
            }
            return route;
        }
        let horizontal = !frame.stop.0 && frame.axis.0 != 0.;
        let vertical = !frame.stop.1 && frame.axis.1 != 0.;
        if horizontal || vertical {
            self.0.push(Stream {
                device,
                horizontal,
                vertical,
                route,
            });
        }
        route
    }
}

impl FingerScroll<Option<Owner>> {
    pub(crate) fn owned(&self) -> bool {
        self.0.iter().any(|stream| stream.route.is_some())
    }

    pub(crate) fn client_active(&self) -> bool {
        self.0
            .iter()
            .any(|stream| stream.route == Some(Owner::Client))
    }

    pub(crate) fn retire_navigation(&mut self) {
        for stream in &mut self.0 {
            if stream.route == Some(Owner::Navigation) {
                stream.route = None;
            }
        }
    }

    // A pointer leave ends the client's logical scroll, not the physical
    // stream. Drain each retired device until its own axes stop.
    pub(crate) fn retire_client(&mut self, time: u32) -> Option<AxisFrame> {
        let mut frame = AxisFrame::new(time).source(AxisSource::Finger);
        for stream in &mut self.0 {
            if stream.route == Some(Owner::Client) {
                stream.route = None;
                if stream.horizontal {
                    frame = frame.stop(Axis::Horizontal);
                }
                if stream.vertical {
                    frame = frame.stop(Axis::Vertical);
                }
            }
        }
        (frame.stop.0 || frame.stop.1).then_some(frame)
    }
}

impl FingerScroll<()> {
    fn stop(&mut self, device: u64, time: u32) -> Option<AxisFrame> {
        let index = self.0.iter().position(|stream| stream.device == device)?;
        let stream = self.0.swap_remove(index);
        let mut frame = AxisFrame::new(time).source(AxisSource::Finger);
        if stream.horizontal {
            frame = frame.stop(Axis::Horizontal);
        }
        if stream.vertical {
            frame = frame.stop(Axis::Vertical);
        }
        Some(frame)
    }
}

pub(super) enum Motion<'a> {
    Mouse,
    Fallback,
    Pad(&'a mut Trackpad),
}

#[derive(Default)]
pub(super) struct Seat {
    pub applied: Config,
    pub pending: Option<Config>,
    pub stats: Stats,
    private: bool,
    held: Vec<Press>,
    sequences: Vec<Sequence>,
    consumed_gesture: bool,
    scroll: FingerScroll<()>,
    awaiting_motion: Option<u64>,
}

impl Seat {
    pub fn new(applied: Config) -> Self {
        Self {
            applied,
            ..Self::default()
        }
    }

    pub fn reload(&mut self, config: Config, queue: super::Queue) -> Result<(), TrackpadError> {
        config.validate()?;
        self.pending = Some(config);
        if queue == super::Queue::Drained {
            self.settle();
        }
        Ok(())
    }

    pub fn settle(&mut self) -> bool {
        if self.pending.is_some() && !self.busy() {
            self.applied = self.pending.take().expect("pending reload");
            return true;
        }
        false
    }

    pub fn busy(&self) -> bool {
        !self.sequences.is_empty()
            || !self.scroll.is_empty()
            || self
                .held
                .iter()
                .any(|press| matches!(press.control, Control::Button(_)))
    }

    // A reserved swipe has no recipient. Remember the local interaction
    // only until this event has been translated.
    pub(super) fn take_consumed_gesture(&mut self) -> bool {
        std::mem::take(&mut self.consumed_gesture)
    }

    pub fn count(&self, buttons: bool) -> usize {
        self.held
            .iter()
            .filter(|press| {
                matches!(press.control, Control::Button(_)) == buttons
                    && !matches!(press.claim, Claim::Duplicate)
            })
            .count()
    }

    // A private interval must leave no counters or timestamps to disclose
    // when reporting resumes. Device routes and acceleration remain live.
    pub fn measure(&mut self, enabled: bool) {
        self.private = !enabled;
        if self.private {
            self.consumed_gesture = false;
            self.awaiting_motion = None;
            self.stats.last_gesture = None;
        }
    }

    pub fn motion(
        &mut self,
        device: u64,
        time_us: u64,
        raw: (f64, f64),
        source: Motion<'_>,
        libinput: impl FnOnce() -> (f64, f64),
    ) -> Event {
        if !self.private {
            self.stats.motions += 1;
            self.stats.pad_motions += u64::from(!matches!(source, Motion::Mouse));
            self.stats.gain_applications += u64::from(matches!(source, Motion::Pad(_)));
            if self.awaiting_motion == Some(device) && raw != (0.0, 0.0) {
                self.stats.first_motion_after_press_us = Some(time_us);
                self.awaiting_motion = None;
            }
        }
        let delta = match source {
            Motion::Mouse | Motion::Fallback => libinput(),
            Motion::Pad(filter) => filter.motion(time_us, raw.0, raw.1),
        };
        Event::Motion {
            delta,
            raw,
            time_us,
        }
    }

    pub fn control(
        &mut self,
        device: u64,
        control: Control,
        down: bool,
        time_us: u64,
    ) -> Option<Event> {
        if !down {
            return self.release(device, control, time_us, false);
        }
        let mut first = true;
        for press in &self.held {
            if press.control == control {
                if press.device == device {
                    return None;
                }
                first = false;
            }
        }
        self.held.push(Press {
            device,
            control,
            claim: if first {
                Claim::Owner
            } else {
                Claim::Duplicate
            },
        });
        match (first, control) {
            (true, _) => Some(self.edge(device, control, true, time_us, false)),
            (false, Control::Button(code)) => Some(Event::ButtonShared { code }),
            (false, Control::Key(_)) => None,
        }
    }

    // Only the first logical down reaches here. Use the physical holders,
    // not XKB: a grab or an unpresented lock can own no keyboard focus.
    pub(super) fn key_source(&self, device: u64, code: u32, nodes: &Nodes) -> Source<'static> {
        let VtKey::Function(target) = VtKey::from(code) else {
            return Source::Other;
        };
        let mut ctrl = false;
        let mut alt = false;
        let mut live = true;
        for press in &self.held {
            let Control::Key(key) = press.control else {
                continue;
            };
            let modifier = match VtKey::from(key) {
                VtKey::Ctrl => &mut ctrl,
                VtKey::Alt => &mut alt,
                VtKey::ShiftOrSuper => return Source::Other,
                _ => continue,
            };
            match press.claim {
                Claim::Duplicate => continue,
                Claim::Revoked(_) => live = false,
                Claim::Inherited(origin) => live &= origin == device || nodes.device_live(origin),
                Claim::Owner => {}
            }
            *modifier = true;
            live &= press.device == device || nodes.device_live(press.device);
        }
        if !ctrl || !alt {
            return Source::Other;
        }
        Source::Vt {
            target,
            live: live && nodes.device_live(device),
        }
    }

    pub fn release(
        &mut self,
        device: u64,
        control: Control,
        time_us: u64,
        cancelled: bool,
    ) -> Option<Event> {
        let index = self
            .held
            .iter()
            .position(|press| press.device == device && press.control == control)?;
        self.release_at(index, time_us, cancelled)
    }

    fn release_at(&mut self, index: usize, time_us: u64, cancelled: bool) -> Option<Event> {
        let Press {
            device,
            control,
            claim,
        } = self.held.remove(index);
        let origin = match claim {
            Claim::Duplicate => {
                // The origin may have pressed the same key again while
                // another device carries its still-pending logical action.
                if cancelled && matches!(control, Control::Key(_)) {
                    return self
                        .held
                        .iter_mut()
                        .find(|press| press.control == control)?
                        .revoke(device);
                }
                return None;
            }
            Claim::Owner => device,
            Claim::Inherited(id) | Claim::Revoked(id) => id,
        };
        if control == Control::Button(BTN_LEFT) && self.awaiting_motion == Some(device) {
            self.awaiting_motion = None;
        }
        if cancelled && matches!(control, Control::Button(_)) {
            // A lost pointer grab must not end in a drop by a duplicate.
            self.held.retain(|press| press.control != control);
        } else if let Some(next) = self.held.iter_mut().find(|press| press.control == control) {
            next.claim = match control {
                Control::Button(_) => Claim::Owner,
                Control::Key(_) if matches!(claim, Claim::Revoked(_)) => Claim::Revoked(origin),
                Control::Key(_) => Claim::Inherited(origin),
            };
            return if cancelled { next.revoke(device) } else { None };
        }
        Some(self.edge(
            origin,
            control,
            false,
            time_us,
            cancelled || matches!(claim, Claim::Revoked(_)),
        ))
    }

    fn edge(
        &mut self,
        device: u64,
        control: Control,
        down: bool,
        time_us: u64,
        cancelled: bool,
    ) -> Event {
        let time = (time_us / 1_000) as u32;
        match control {
            Control::Key(code) => Event::Key {
                device,
                code,
                down,
                time,
                cancelled,
            },
            Control::Button(code) => {
                if code == BTN_LEFT && !self.private {
                    if down {
                        self.stats.presses += 1;
                        self.stats.last_press_us = Some(time_us);
                        self.stats.first_motion_after_press_us = None;
                        self.awaiting_motion = Some(device);
                    } else {
                        self.stats.releases += 1;
                        self.awaiting_motion = None;
                    }
                }
                Event::Button {
                    device,
                    code,
                    down,
                    time,
                    cancelled,
                }
            }
        }
    }

    pub fn axis(&mut self, device: u64, frame: AxisFrame) -> Event {
        if frame.source == Some(AxisSource::Finger) {
            self.scroll.update(device, &frame, ());
        }
        Event::Axis { device, frame }
    }

    pub fn gesture(
        &mut self,
        device: u64,
        kind: Gesture,
        fingers: u32,
        phase: Phase,
        time: u32,
    ) -> Option<Event> {
        let sequence = match phase {
            Phase::Begin => {
                let owner = match (kind, fingers) {
                    (Gesture::Swipe, 3) => {
                        self.stats.swipes_3 += u64::from(!self.private);
                        None
                    }
                    (Gesture::Swipe, 4) => {
                        self.stats.swipes_4 += u64::from(!self.private);
                        Some(Owner::Navigation)
                    }
                    (_, 4) => Some(Owner::Navigation),
                    _ => Some(Owner::Client),
                };
                let sequence = Sequence {
                    device,
                    kind,
                    fingers,
                    owner,
                };
                self.sequences.push(sequence);
                if !self.private {
                    self.stats.last_gesture = Some(GestureInfo {
                        device,
                        kind,
                        fingers,
                        owner,
                        state: GestureState::Active,
                    });
                }
                sequence
            }
            Phase::Update { .. } | Phase::End { .. } => {
                let index = self
                    .sequences
                    .iter()
                    .position(|s| s.device == device && s.kind == kind)?;
                if let Phase::End { cancelled } = phase {
                    let sequence = self.sequences.swap_remove(index);
                    sequence.finish(&mut self.stats, cancelled);
                    sequence
                } else {
                    self.sequences[index]
                }
            }
        };
        self.consumed_gesture |= sequence.owner.is_none() && !self.private;
        sequence.event(phase, time)
    }

    pub fn cancel(&mut self, device: u64, time_us: u64, emit: &mut impl FnMut(Event)) {
        if let Some(frame) = self.scroll.stop(device, (time_us / 1_000) as u32) {
            emit(Event::Axis { device, frame });
        }
        self.sequences.retain(|sequence| {
            if sequence.device != device {
                return true;
            }
            sequence.finish(&mut self.stats, true);
            if let Some(event) =
                sequence.event(Phase::End { cancelled: true }, (time_us / 1_000) as u32)
            {
                emit(event);
            }
            false
        });
        while let Some(index) = self.held.iter().position(|press| press.device == device) {
            if let Some(event) = self.release_at(index, time_us, true) {
                emit(event);
            }
        }
        // Linux can deliver kernel key-ups before disconnecting evdev.
        // The original keyboard may no longer hold anything physically.
        for press in &mut self.held {
            if let Some(event) = press.revoke(device) {
                emit(event);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn private_interval_preserves_delivery_without_a_reportable_delta() {
    let mut seat = Seat::default();
    let left = Control::Button(BTN_LEFT);
    seat.control(1, left, true, 1_000);
    seat.motion(1, 2_000, (1., 0.), Motion::Mouse, || (1., 0.));
    seat.cancel(1, 3_000, &mut drop);
    let before = seat.stats;
    assert_eq!(before.first_motion_after_press_us, Some(2_000));

    seat.measure(false);
    assert!(matches!(
        seat.control(2, left, true, 4_000),
        Some(Event::Button { down: true, .. })
    ));
    let mut pad = Trackpad::new(40.).unwrap();
    let event = seat.motion(2, 5_000, (2., 0.), Motion::Pad(&mut pad), || unreachable!());
    assert!(matches!(event, Event::Motion { delta, .. } if delta.0 > 0.));
    seat.gesture(3, Gesture::Swipe, 3, Phase::Begin, 6);
    seat.gesture(4, Gesture::Swipe, 4, Phase::Begin, 7);
    let mut balanced = false;
    seat.cancel(2, 8_000, &mut |event| {
        balanced = matches!(
            event,
            Event::Button {
                down: false,
                cancelled: true,
                ..
            }
        );
    });
    seat.cancel(3, 8_000, &mut drop);
    seat.cancel(4, 8_000, &mut drop);
    assert!(balanced && !seat.busy());
    assert_eq!(seat.stats, before);

    seat.measure(true);
    seat.motion(1, 9_000, (1., 0.), Motion::Mouse, || (1., 0.));
    assert_eq!(
        seat.stats,
        Stats {
            motions: before.motions + 1,
            ..before
        }
    );
}
