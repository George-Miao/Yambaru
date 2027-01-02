use std::io;

use crate::SignalFailure;
use crate::scanout::{PresentError, denied};

/// The staged pixels can withdraw eligibility, never grant it ahead of
/// the presentation on which policy is based.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FrameRefresh {
    Requested,
    Fixed,
}

/// KMS property state, not a measurement of the panel's refresh cadence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VrrState {
    pub capable: bool,

    /// Last verified enable. A submitted disable does not clear it.
    pub active: bool,

    /// A change is requested, submitted or awaiting verified fixed recovery.
    pub pending: bool,

    pub failure: Option<VrrFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VrrFailure {
    Test,
    Commit,
    Verification,

    /// Fixed refresh could not be established. Retire this generation.
    Restore,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fixed(Option<VrrFailure>),
    Active,
    Recover,
    Retire,
}

#[derive(Clone)]
pub(super) struct Vrr {
    capable: bool,
    desired: bool,
    // Retain the last verified property while a change or recovery fails.
    active: bool,
    // One fresh black generation per link. Do not retry a failed recovery
    // until a physical reconnect or new lease.
    inhibited: bool,
    phase: Phase,
    // Only a matched flip consumes this value. Eligibility may change while
    // the kernel owns the request, including during an ordinary FB-only flip.
    submitted: Option<bool>,
}

impl Vrr {
    pub fn new(capable: bool, inhibit: bool) -> Self {
        Self {
            capable,
            desired: false,
            active: false,
            inhibited: inhibit,
            phase: Phase::Fixed(inhibit.then_some(VrrFailure::Verification)),
            submitted: None,
        }
    }

    pub fn snapshot(&self) -> VrrState {
        VrrState {
            capable: self.capable,
            active: self.active,
            pending: self.submitted.is_some() || self.change().is_some(),
            failure: match self.phase {
                Phase::Fixed(reason) => reason,
                Phase::Active => None,
                Phase::Recover => Some(VrrFailure::Verification),
                Phase::Retire => Some(VrrFailure::Restore),
            },
        }
    }

    pub fn retiring(&self) -> bool {
        self.phase == Phase::Retire
    }

    pub fn unverified(&self) -> bool {
        matches!(self.phase, Phase::Recover | Phase::Retire)
    }

    pub fn inhibited(&self) -> bool {
        self.inhibited
    }

    fn change(&self) -> Option<bool> {
        match self.phase {
            Phase::Fixed(None) if self.desired => Some(true),
            Phase::Active if !self.desired => Some(false),
            Phase::Recover => Some(false),
            _ => None,
        }
    }

    pub fn request(&mut self, enable: bool, ready: bool) -> bool {
        self.desired = enable && self.capable;
        if !enable && !self.inhibited && matches!(self.phase, Phase::Fixed(Some(_))) {
            self.phase = Phase::Fixed(None);
        }
        ready && self.submitted.is_none() && self.change().is_some()
    }

    // Standby and full signal transactions always program zero. Until the
    // readback succeeds, a previously enabled CRTC cannot be called fixed.
    pub fn baseline(&mut self, verified: bool) {
        if verified {
            self.active = false;
        }
        self.phase = match (verified, self.phase) {
            (_, Phase::Retire) | (false, Phase::Recover) => Phase::Retire,
            (false, _) => Phase::Recover,
            (true, Phase::Recover) => Phase::Fixed(Some(VrrFailure::Verification)),
            (true, Phase::Active) => Phase::Fixed(None),
            (true, fixed) => fixed,
        };
    }

    pub fn flip(
        &mut self,
        settled: bool,
        refresh: FrameRefresh,
        mut submit: impl FnMut(Option<bool>) -> Result<(), (SignalFailure, io::Error)>,
        lost: impl FnOnce(&io::Error) -> bool,
    ) -> Result<(), PresentError> {
        if refresh == FrameRefresh::Fixed {
            self.desired = false;
        }
        if settled && let Some(enable) = self.change() {
            match submit(Some(enable)) {
                Ok(()) => {
                    self.submitted = Some(enable);
                    return Ok(());
                }
                Err((_, error)) if lost(&error) => return Err(PresentError::Device(error)),
                Err((_, error)) if denied(&error) => return Err(PresentError::Denied),
                Err((stage, error)) if error.kind() == io::ErrorKind::ResourceBusy => {
                    return Err(PresentError::Rejected(stage, error));
                }
                Err(_) if !enable => {
                    self.phase = Phase::Retire;
                    return Err(PresentError::Retired);
                }
                Err((stage, _)) => {
                    self.phase = Phase::Fixed(Some(match stage {
                        SignalFailure::Test => VrrFailure::Test,
                        SignalFailure::Commit => VrrFailure::Commit,
                        _ => unreachable!("only atomic test and commit can reject a flip"),
                    }));
                }
            }
        }
        // A rejected enable left the old fixed CRTC untouched. Present the
        // already drawn frame without re-negotiating the signal or redrawing.
        submit(None).map_err(|(stage, error)| PresentError::Rejected(stage, error))
    }

    pub fn submitted(&self) -> Option<bool> {
        self.submitted
    }

    pub fn flipped(&mut self, verified: bool) {
        let enabled = self.submitted.take().expect("submitted VRR change");
        if enabled && verified {
            self.active = true;
            self.phase = Phase::Active;
        } else {
            self.baseline(verified);
        }
    }
}
