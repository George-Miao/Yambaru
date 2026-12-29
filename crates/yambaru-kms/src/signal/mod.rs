use std::{fmt, io};

mod sink;

pub(crate) use sink::metadata;
#[cfg(test)]
pub(crate) use sink::tests::display;

/// Connection-time policy. Even an explicit HDR request requires a verified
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

    /// Confirmed by a matching flip and KMS state, not physical wire depth.
    pub presented: Option<Encoding>,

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
    Priming,
    Activating,
    Restoring,
    Waking,
    Stable,
    Blocked,
}

#[derive(Default)]
pub(super) struct Signal {
    pub state: SignalState,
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
        if self.phase != Phase::New {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.phase = Phase::Priming;
        self.state.policy = policy;
        if policy != SignalPolicy::Sdr {
            match sink::peak(edid.unwrap_or_default(), white) {
                Err(failure) => self.state.failure = Some(failure),
                Ok(peak) => {
                    self.state.peak_nits = Some(peak);
                    self.state.failure = if renderer_pq {
                        pipeline.err()
                    } else {
                        Some(SignalFailure::Renderer)
                    };
                }
            }
        }
        Ok(self.state)
    }

    pub fn accepts(&self, encoding: Encoding) -> bool {
        self.phase != Phase::Blocked && self.state.target == encoding
    }

    pub fn peak(&self) -> Option<u16> {
        self.state
            .peak_nits
            .filter(|_| self.state.target == Encoding::Pq)
    }

    pub fn suspendible(&self) -> bool {
        self.phase == Phase::Stable && self.state.policy == SignalPolicy::Sdr
    }

    pub fn resume(&mut self) {
        debug_assert!(self.suspendible());
        self.state.presented = None;
        self.phase = Phase::Waking;
    }

    pub fn waking(&self) -> bool {
        self.phase == Phase::Waking
    }

    pub fn transition(&self) -> bool {
        matches!(
            self.phase,
            Phase::Activating | Phase::Restoring | Phase::Waking
        )
    }

    pub fn reject(&mut self, failure: SignalFailure, errno: Option<i32>) {
        self.state.errno = errno;
        if self.state.target == Encoding::Pq {
            // Even if TEST_ONLY failed and the old SDR image is still live,
            // require a fresh SDR render and explicit connector restoration.
            self.phase = Phase::Restoring;
            self.state.failure = Some(failure);
            self.state.target = Encoding::Sdr;
        } else {
            // A failed restoration must not spin, kill a sibling, or publish
            // an unverified frame. A new connection gets a fresh attempt.
            self.phase = Phase::Blocked;
            self.state.failure = Some(SignalFailure::Restore);
        }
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
        if self.phase == Phase::Priming
            && self.state.policy != SignalPolicy::Sdr
            && self.state.failure.is_none()
        {
            self.state.target = Encoding::Pq;
            self.phase = Phase::Activating;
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
        assert_eq!(state.peak_nits, Some(800));
        assert!(!signal.accepts(Encoding::Pq));
        assert!(signal.flipped(|| Ok(())));
        assert_eq!(signal.state.presented, Some(Encoding::Sdr));
        assert!(signal.accepts(Encoding::Pq));
        signal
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
            assert_eq!(head.state.presented, Some(Encoding::Sdr));
            assert!(head.accepts(Encoding::Sdr));
            assert!(!head.accepts(Encoding::Pq));
        }
    }

    #[test]
    fn bad_readback_never_confirms_hdr_and_restore_cannot_rearm_it() {
        let mut head = activating();
        let mut other = activating();
        assert!(!head.flipped(|| Err(io::ErrorKind::InvalidData.into())));
        assert_eq!(head.state.presented, None);
        assert!(head.transition());
        assert!(!head.accepts(Encoding::Pq));
        assert!(other.flipped(|| Ok(())));
        assert_eq!(other.state.presented, Some(Encoding::Pq));
        assert_eq!(other.state.link_bpc, None);
        assert!(head.flipped(|| Ok(())));
        assert_eq!(head.state.failure, Some(SignalFailure::Verification));
        assert_eq!(head.state.presented, Some(Encoding::Sdr));
        assert!(!head.transition());
        assert!(head.accepts(Encoding::Sdr));
    }

    #[test]
    fn rejected_hdr_preserves_previous_frame_and_failed_recovery_parks_only_that_head() {
        let mut head = activating();
        head.reject(SignalFailure::Commit, Some(28));
        assert_eq!(head.state.presented, Some(Encoding::Sdr));
        assert_eq!(head.state.errno, Some(28));
        assert!(head.transition());
        assert!(head.accepts(Encoding::Sdr));
        head.reject(SignalFailure::Test, Some(22));
        assert_eq!(head.state.failure, Some(SignalFailure::Restore));
        assert!(!head.accepts(Encoding::Sdr));
        assert!(!head.accepts(Encoding::Pq));
    }
}
