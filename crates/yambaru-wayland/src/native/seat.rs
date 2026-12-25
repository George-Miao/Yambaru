use smithay::input::pointer::AxisFrame;

use super::Config;
use crate::{Trackpad, TrackpadError};

const BTN_LEFT: u32 = 0x110;

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Motion {
        delta: (f64, f64),
        raw: (f64, f64),
        time_us: u64,
    },

    /// On cancellation, abort any transfer before balancing the button.
    Button {
        code: u32,
        down: bool,
        time: u32,
        cancelled: bool,
    },

    Key {
        code: u32,
        down: bool,
        time: u32,
    },
    Axis(AxisFrame),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub motions: u64,
    pub pad_motions: u64,
    pub gain_applications: u64,
    pub swipes_3: u64,
    pub swipes_4: u64,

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

#[derive(Clone, Copy)]
struct Sequence {
    device: u64,
    kind: Gesture,
    fingers: u32,
    owner: Option<Owner>,
}

impl Sequence {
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
    held: Vec<(u64, Control)>,
    sequences: Vec<Sequence>,
    awaiting_motion: Option<u64>,
}

impl Seat {
    pub fn new(applied: Config) -> Self {
        Self {
            applied,
            ..Self::default()
        }
    }

    pub fn reload(&mut self, config: Config) -> Result<(), TrackpadError> {
        config.validate()?;
        if self.busy() {
            self.pending = Some(config);
        } else {
            self.pending = None;
            self.applied = config;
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
            || self
                .held
                .iter()
                .any(|(_, c)| matches!(c, Control::Button(_)))
    }

    pub fn count(&self, buttons: bool) -> usize {
        self.held
            .iter()
            .enumerate()
            .filter(|(index, (_, c))| {
                matches!(c, Control::Button(_)) == buttons
                    && !self.held[..*index].iter().any(|(_, other)| other == c)
            })
            .count()
    }

    pub fn motion(
        &mut self,
        device: u64,
        time_us: u64,
        raw: (f64, f64),
        source: Motion<'_>,
        libinput: impl FnOnce() -> (f64, f64),
    ) -> Event {
        self.stats.motions += 1;
        let delta = match source {
            Motion::Mouse => libinput(),
            Motion::Fallback => {
                self.stats.pad_motions += 1;
                libinput()
            }
            Motion::Pad(filter) => {
                self.stats.pad_motions += 1;
                self.stats.gain_applications += 1;
                filter.motion(time_us, raw.0, raw.1)
            }
        };
        if self.awaiting_motion == Some(device) && raw != (0.0, 0.0) {
            self.stats.first_motion_after_press_us = Some(time_us);
            self.awaiting_motion = None;
        }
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
        let press = (device, control);
        if down {
            if self.held.contains(&press) {
                return None;
            }
            let held = self.held.iter().any(|&(_, c)| c == control);
            self.held.push(press);
            if held {
                return None;
            }
        } else {
            let index = self.held.iter().position(|p| *p == press)?;
            self.held.remove(index);
            if control == Control::Button(BTN_LEFT) && self.awaiting_motion == Some(device) {
                self.awaiting_motion = None;
            }
            if self.held.iter().any(|&(_, c)| c == control) {
                return None;
            }
        }
        Some(self.edge(device, control, down, time_us, false))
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
            Control::Key(code) => Event::Key { code, down, time },
            Control::Button(code) => {
                if code == BTN_LEFT {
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
                    code,
                    down,
                    time,
                    cancelled,
                }
            }
        }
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
                        self.stats.swipes_3 += 1;
                        None
                    }
                    (Gesture::Swipe, 4) => {
                        self.stats.swipes_4 += 1;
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
                sequence
            }
            Phase::Update { .. } | Phase::End { .. } => {
                let index = self
                    .sequences
                    .iter()
                    .position(|s| s.device == device && s.kind == kind)?;
                if matches!(phase, Phase::End { .. }) {
                    self.sequences.swap_remove(index)
                } else {
                    self.sequences[index]
                }
            }
        };
        sequence.event(phase, time)
    }

    pub fn cancel(&mut self, device: u64, time_us: u64, emit: &mut impl FnMut(Event)) {
        self.sequences.retain(|sequence| {
            if sequence.device != device {
                return true;
            }
            if let Some(event) =
                sequence.event(Phase::End { cancelled: true }, (time_us / 1_000) as u32)
            {
                emit(event);
            }
            false
        });
        while let Some(index) = self.held.iter().position(|&(id, _)| id == device) {
            if let Some(event) = self.cancel_at(index, time_us) {
                emit(event);
            }
        }
    }

    pub fn cancel_control(&mut self, device: u64, control: Control, time_us: u64) -> Option<Event> {
        let index = self
            .held
            .iter()
            .position(|press| *press == (device, control))?;
        self.cancel_at(index, time_us)
    }

    fn cancel_at(&mut self, index: usize, time_us: u64) -> Option<Event> {
        let (device, control) = self.held.remove(index);
        // A second device holding an already-pressed key does not own it.
        // Abort a lost pointer grab even if another button with the same
        // code is held; its eventual release must not commit the drop.
        let others = match control {
            Control::Key(_) => &self.held[..],
            Control::Button(_) => &self.held[..index],
        };
        if others.iter().any(|&(_, c)| c == control) {
            return None;
        }
        self.held.retain(|&(_, c)| c != control);
        Some(self.edge(device, control, false, time_us, true))
    }
}
