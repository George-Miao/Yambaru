use std::{fmt, io};

mod sink;

pub(crate) use sink::metadata;
#[cfg(test)]
pub(crate) use sink::tests::display;

/// Per-output policy. Even an explicit HDR request requires a verified
/// sink and pipeline and a working composed SDR frame first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SignalPolicy {
    #[default]
    Sdr,
    Auto,
    Hdr,
}

/// The transfer function and exact DRM framebuffer layout are inseparable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    /// sRGB in XRGB8888.
    #[default]
    Sdr,

    /// Full-range BT.2020/ST 2084 in XRGB2101010.
    Pq,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalFailure {
    Edid,
    Pq,
    Metadata,
    Colorimetry,
    Luminance,
    Renderer,
    Plane,
    Colorspace,
    HdrMetadata,
    MaxBpc,
    Allocation,
    Test,
    Commit,
    Verification,
    Restore,
}

impl fmt::Display for SignalFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Edid => "missing or invalid digital EDID",
            Self::Pq => "sink does not advertise PQ",
            Self::Metadata => "sink lacks HDR static metadata type 1",
            Self::Colorimetry => "sink lacks BT.2020 RGB or YCC",
            Self::Luminance => "missing or insufficient HDR peak luminance",
            Self::Renderer => "renderer cannot produce PQ10",
            Self::Plane => "primary plane lacks XRGB2101010",
            Self::Colorspace => "connector lacks BT2020_RGB colorspace",
            Self::HdrMetadata => "connector lacks writable HDR_OUTPUT_METADATA",
            Self::MaxBpc => "connector cannot request 10 bpc",
            Self::Allocation => "cannot prepare HDR scanout",
            Self::Test => "atomic test rejected HDR",
            Self::Commit => "atomic commit rejected HDR",
            Self::Verification => "HDR scanout readback failed",
            Self::Restore => "cannot establish verified SDR scanout",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignalState {
    pub policy: SignalPolicy,

    /// Render the next complete frame with this encoding.
    pub target: Encoding,

    /// Last encoding confirmed by a matching flip and KMS state, not physical
    /// wire depth. A rejected submission can leave this image on screen.
    pub presented: Option<Encoding>,

    /// A verified signal is active and no transition or recovery is pending.
    /// Equality of `target` and `presented` alone does not prove this.
    pub settled: bool,

    /// Target mastering peak for PQ, rounded to whole cd/m².
    pub peak_nits: Option<u16>,

    /// Unknown without independent measurement. Never sourced from max bpc.
    pub link_bpc: Option<u8>,

    pub failure: Option<SignalFailure>,
    pub errno: Option<i32>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    New,
    Reacquiring,
    Priming,
    Rechecking,
    Switching,
    Retuning,
    Recovering,
    Waking,
    Stable,
    Blocked {
        recovery: Recovery,
        errno: Option<i32>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Recovery {
    TimingTrial,
    Wake,
    Live,
    Exhausted,
}

#[derive(Default)]
pub(super) struct Signal {
    state: SignalState,
    white: u16,
    phase: Phase,
}

impl Signal {
    pub fn configure(
        &mut self,
        policy: SignalPolicy,
        white: u16,
        renderer_pq: bool,
        edid: Option<&[u8]>,
        pipeline: Result<(), SignalFailure>,
    ) -> io::Result<SignalState> {
        self.phase = match self.phase {
            Phase::New => Phase::Priming,
            Phase::Reacquiring => Phase::Rechecking,
            _ => return Err(io::ErrorKind::AlreadyExists.into()),
        };
        self.negotiate(policy, white, renderer_pq, edid, pipeline);
        Ok(self.snapshot())
    }

    pub fn request(
        &mut self,
        policy: SignalPolicy,
        white: u16,
        renderer_pq: bool,
        edid: Option<&[u8]>,
        pipeline: Result<(), SignalFailure>,
        ready: bool,
    ) -> Option<SignalState> {
        if !ready || self.phase != Phase::Stable {
            return None;
        }
        // Only an explicit change may forget a rejected activation. Keep
        // the last proved image until another flip replaces it.
        self.state = SignalState {
            presented: self.state.presented,
            ..SignalState::default()
        };
        self.negotiate(policy, white, renderer_pq, edid, pipeline);
        if self.wants_pq() {
            self.state.target = Encoding::Pq;
        }
        self.phase = Phase::Retuning;
        Some(self.snapshot())
    }

    fn negotiate(
        &mut self,
        policy: SignalPolicy,
        white: u16,
        renderer_pq: bool,
        edid: Option<&[u8]>,
        pipeline: Result<(), SignalFailure>,
    ) {
        // A replacement inherits a refusal for the request that failed,
        // never for a newer policy or white point queued during recovery.
        if policy == SignalPolicy::Sdr || self.state.policy != policy || self.white != white {
            self.state.failure = None;
            self.state.errno = None;
        }
        self.state.policy = policy;
        self.white = white;
        if policy != SignalPolicy::Sdr {
            match sink::peak(edid.unwrap_or_default(), white) {
                Err(failure) => {
                    self.state.failure = Some(failure);
                    self.state.errno = None;
                }
                Ok(peak) => {
                    self.state.peak_nits = Some(peak);
                    if self.state.failure.is_none() {
                        self.state.failure = if renderer_pq {
                            pipeline.err()
                        } else {
                            Some(SignalFailure::Renderer)
                        };
                    }
                }
            }
        }
    }

    fn wants_pq(&self) -> bool {
        self.state.policy != SignalPolicy::Sdr && self.state.failure.is_none()
    }

    pub fn snapshot(&self) -> SignalState {
        let mut state = self.state;
        state.settled = self.phase == Phase::Stable;
        if let Phase::Blocked { errno, .. } = self.phase {
            state.failure = Some(SignalFailure::Restore);
            state.errno = errno;
        }
        state
    }

    pub fn accepts(&self, encoding: Encoding) -> bool {
        !matches!(self.phase, Phase::Blocked { .. }) && self.state.target == encoding
    }

    pub fn peak(&self) -> Option<u16> {
        self.state
            .peak_nits
            .filter(|_| self.state.target == Encoding::Pq)
    }

    pub fn suspended(&mut self) {
        debug_assert!(self.snapshot().settled);
        self.state.presented = None;
        self.phase = Phase::Waking;
    }

    // Reacquire black after a failed wake or exhausted live recovery. A
    // live color change says nothing about an already verified timing.
    // Only the initial trial may fall back solely because it was custom.
    pub fn rollback(&self, custom: impl FnOnce() -> bool) -> Option<(Self, Recovery)> {
        let Phase::Blocked { recovery, .. } = self.phase else {
            return None;
        };
        if recovery == Recovery::TimingTrial && !custom() {
            return None;
        }
        Some((self.restart(recovery), recovery))
    }

    pub fn restart(&self, recovery: Recovery) -> Self {
        Self {
            state: SignalState {
                policy: self.state.policy,
                failure: self.state.failure,
                errno: self.state.errno,
                ..SignalState::default()
            },
            white: self.white,
            phase: if recovery == Recovery::Live {
                Phase::Reacquiring
            } else {
                Phase::New
            },
        }
    }

    pub fn transition(&self) -> bool {
        matches!(
            self.phase,
            Phase::Switching
                | Phase::Retuning
                | Phase::Recovering
                | Phase::Rechecking
                | Phase::Waking
        )
    }

    pub fn reject(&mut self, failure: SignalFailure, errno: Option<i32>) {
        let pq = self.state.target == Encoding::Pq;
        if pq {
            self.state.failure = Some(failure);
            self.state.errno = errno;
            self.state.target = Encoding::Sdr;
        }
        self.phase = match self.phase {
            // A live request starts from a working route. Give even an
            // SDR-to-SDR change one verified restore on that same route.
            // Keep the original sink refusal when no PQ trial was possible.
            Phase::Retuning => Phase::Recovering,
            Phase::Waking if pq => Phase::Waking,
            _ if pq => Phase::Switching,
            other => Phase::Blocked {
                recovery: match other {
                    Phase::Waking => Recovery::Wake,
                    Phase::Recovering => Recovery::Live,
                    Phase::Rechecking => Recovery::Exhausted,
                    _ => Recovery::TimingTrial,
                },
                errno,
            },
        };
    }

    // Only called after the CRTC and non-reused cookie both match. Steady
    // state flips change FB_ID alone; no property queries on the hot path.
    pub fn flipped(&mut self, verify: impl FnOnce() -> io::Result<()>) -> bool {
        if self.phase != Phase::Stable
            && let Err(error) = verify()
        {
            self.state.presented = None;
            self.reject(SignalFailure::Verification, error.raw_os_error());
            return false;
        }
        self.state.presented = Some(self.state.target);
        if matches!(self.phase, Phase::Priming | Phase::Rechecking) && self.wants_pq() {
            self.state.target = Encoding::Pq;
            self.phase = if self.phase == Phase::Rechecking {
                Phase::Retuning
            } else {
                Phase::Switching
            };
        } else {
            self.phase = Phase::Stable;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activating() -> Signal {
        let mut signal = Signal::default();
        let state = signal
            .configure(
                SignalPolicy::Auto,
                203,
                true,
                Some(&sink::tests::display()),
                Ok(()),
            )
            .unwrap();
        assert_eq!(state.presented, None);
        assert!(!state.settled);
        assert_eq!(state.peak_nits, Some(800));
        assert!(!signal.accepts(Encoding::Pq));
        assert!(signal.flipped(|| Ok(())));
        assert_eq!(signal.snapshot().presented, Some(Encoding::Sdr));
        assert!(!signal.snapshot().settled);
        assert!(signal.accepts(Encoding::Pq));
        signal
    }

    #[test]
    fn reacquisition_retries_pq_only_for_a_newer_live_request() {
        let display = sink::tests::display();
        for (policy, white, retry) in [
            (SignalPolicy::Hdr, 203, false),
            (SignalPolicy::Auto, 203, true),
            (SignalPolicy::Hdr, 220, true),
        ] {
            let mut head = activating();
            assert!(head.flipped(|| Ok(())));
            head.request(SignalPolicy::Hdr, 203, true, Some(&display), Ok(()), true)
                .unwrap();
            head.reject(SignalFailure::Test, None);
            head.reject(SignalFailure::Commit, None);
            let (mut replacement, _) = head.rollback(|| true).unwrap();
            let state = replacement
                .configure(policy, white, true, Some(&display), Ok(()))
                .unwrap();
            assert_eq!(state.target, Encoding::Sdr);
            assert_eq!(state.failure, (!retry).then_some(SignalFailure::Test));
            assert!(replacement.flipped(|| Ok(())));
            assert_eq!(replacement.accepts(Encoding::Pq), retry);
            assert_eq!(replacement.snapshot().settled, !retry);
            if retry {
                assert!(replacement.flipped(|| Ok(())));
                assert_eq!(replacement.snapshot().presented, Some(Encoding::Pq));
                assert!(replacement.snapshot().settled);
            }
        }
    }

    #[test]
    fn live_requests_cannot_bypass_first_acquisition_or_reuse_pipeline_support() {
        let mut head = Signal::default();
        let display = sink::tests::display();
        let request = |head: &mut Signal| {
            head.request(
                SignalPolicy::Hdr,
                203,
                true,
                Some(&display),
                Err(SignalFailure::Plane),
                true,
            )
        };
        assert_eq!(request(&mut head), None);
        let initial = head
            .configure(SignalPolicy::Auto, 203, true, Some(&display), Ok(()))
            .unwrap();
        assert_eq!(request(&mut head), None);
        assert_eq!(head.snapshot(), initial);
        assert!(head.flipped(|| Ok(())));
        assert_eq!(request(&mut head), None);
        assert!(head.flipped(|| Ok(())));

        let state = request(&mut head).unwrap();
        assert_eq!(state.presented, Some(Encoding::Pq));
        assert_eq!(state.target, Encoding::Sdr);
        assert_eq!(state.failure, Some(SignalFailure::Plane));
        assert!(!state.settled);
    }

    #[test]
    fn even_forced_hdr_requires_both_render_and_scanout_support_after_reconnect() {
        for (renderer, plane, failure) in [
            (false, Ok(()), SignalFailure::Renderer),
            (true, Err(SignalFailure::Plane), SignalFailure::Plane),
            (true, Err(SignalFailure::MaxBpc), SignalFailure::MaxBpc),
        ] {
            let mut head = Signal::default();
            let state = head
                .configure(
                    SignalPolicy::Hdr,
                    203,
                    renderer,
                    Some(&sink::tests::display()),
                    plane,
                )
                .unwrap();
            assert_eq!(state.failure, Some(failure));
            assert!(head.flipped(|| Ok(())));
            assert_eq!(head.snapshot().presented, Some(Encoding::Sdr));
            assert!(head.snapshot().settled);
            assert!(head.accepts(Encoding::Sdr));
            assert!(!head.accepts(Encoding::Pq));
        }
    }

    #[test]
    fn bad_readback_never_confirms_hdr_and_restore_cannot_rearm_it() {
        let mut head = activating();
        let mut other = activating();
        assert!(!head.flipped(|| Err(io::ErrorKind::InvalidData.into())));
        assert_eq!(head.snapshot().presented, None);
        assert!(!head.snapshot().settled);
        assert!(head.transition());
        assert!(!head.accepts(Encoding::Pq));
        assert!(other.flipped(|| Ok(())));
        assert_eq!(other.snapshot().presented, Some(Encoding::Pq));
        assert!(other.snapshot().settled);
        assert_eq!(other.snapshot().link_bpc, None);
        assert!(head.flipped(|| Ok(())));
        assert_eq!(head.snapshot().failure, Some(SignalFailure::Verification));
        assert_eq!(head.snapshot().presented, Some(Encoding::Sdr));
        assert!(head.snapshot().settled);
        assert!(!head.transition());
        assert!(head.accepts(Encoding::Sdr));
    }

    #[test]
    fn rejected_hdr_preserves_previous_frame_and_failed_recovery_parks_only_that_head() {
        let mut head = activating();
        head.reject(SignalFailure::Commit, Some(28));
        assert_eq!(head.snapshot().presented, Some(Encoding::Sdr));
        assert_eq!(head.snapshot().errno, Some(28));
        assert!(!head.snapshot().settled);
        assert!(head.transition());
        assert!(head.accepts(Encoding::Sdr));
        head.reject(SignalFailure::Test, Some(22));
        assert_eq!(head.snapshot().failure, Some(SignalFailure::Restore));
        assert_eq!(head.snapshot().errno, Some(22));
        assert!(!head.snapshot().settled);
        assert!(!head.accepts(Encoding::Sdr));
        assert!(!head.accepts(Encoding::Pq));
        assert!(head.rollback(|| false).is_none());
        let (mut replacement, recovery) = head.rollback(|| true).unwrap();
        assert!(recovery == Recovery::TimingTrial);
        let state = replacement
            .configure(
                SignalPolicy::Auto,
                203,
                true,
                Some(&sink::tests::display()),
                Ok(()),
            )
            .unwrap();
        assert_eq!(state.presented, None);
        assert_eq!(state.failure, Some(SignalFailure::Commit));
        assert_eq!(state.errno, Some(28));
        assert!(replacement.flipped(|| Ok(())));
        assert!(replacement.snapshot().settled);
        assert!(replacement.accepts(Encoding::Sdr));
    }
}
