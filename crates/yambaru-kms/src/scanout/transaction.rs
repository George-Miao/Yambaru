use std::cell::Cell;
use std::time::Duration;

use drm::control::AtomicCommitFlags as Flags;
use drm::control::connector::Interface;
use rustix::io::Errno;

use super::*;
use crate::signal;

const MODE: u64 = 88;
const BLOB: u64 = 106;
const COOKIE: u64 = 1 << 42;
const FIELDS: [u32; 21] = [
    1, 2, 3, 4, 5, // CRTC_ID, Colorspace, HDR_OUTPUT_METADATA, max bpc, link-status
    6, 7, 8, 9, 10, 11, // ACTIVE, MODE_ID, degamma, CTM, gamma, VRR
    12, 13, 14, 15, 16, 17, 18, 19, 20, 21, // FB_ID, CRTC_ID, SRC_* and CRTC_*
];

// Independent expected values for the retained mode and 800-nit CTA fixture.
fn values(fb: u64, hdr: bool) -> [u64; 21] {
    let (space, metadata, depth) = if hdr { (9, BLOB, 10) } else { (0, 0, 8) };
    [
        12,
        space,
        metadata,
        depth,
        0,
        1,
        MODE,
        0,
        0,
        0,
        0,
        fb,
        12,
        0,
        0,
        1920 << 16,
        1080 << 16,
        0,
        0,
        1920,
        1080,
    ]
}

fn payload() -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[4] = 2;
    let fields = [
        35400_u16, 14600, 8500, 39850, 6550, 2300, 15635, 16450, 800, 50,
    ];
    bytes[6..26].copy_from_slice(fields.map(u16::to_ne_bytes).as_flattened());
    bytes
}

fn readback(mode: &Modeset, peak: Option<u16>, expected: &[u64; 21]) -> io::Result<()> {
    mode.readback(
        peak,
        |request| {
            let props = FIELDS.map(|id| from_u32(id).unwrap());
            request.compare(11, &props[..5], &expected[..5])?;
            request.compare(12, &props[5..11], &expected[5..11])?;
            request.compare(13, &props[11..], &expected[11..])
        },
        |id| {
            assert_eq!(id, BLOB);
            Ok(payload().to_vec())
        },
    )
}

#[test]
fn standby_retains_the_route_and_wake_replaces_the_fb_before_reactivation() {
    for policy in [SignalPolicy::Sdr, SignalPolicy::Auto, SignalPolicy::Hdr] {
        let mut panel = Panel::new(policy, false);
        let fallback = (policy != SignalPolicy::Sdr).then_some(SignalFailure::Renderer);
        assert_eq!(panel.signal.snapshot().failure, fallback);
        panel.standby();
        panel.transition(2, Encoding::Sdr, 41, None);
        assert_eq!(panel.signal.snapshot().failure, fallback);

        panel.standby();
        panel.transition(3, Encoding::Sdr, 40, Some(SignalFailure::Verification));
        assert_eq!(
            panel.signal.snapshot().failure,
            Some(SignalFailure::Restore)
        );
        assert!(panel.signal.rollback(|| false).is_some());
    }
}

#[test]
fn master_loss_never_parks_a_timing_or_turns_draw_errors_into_vt_switches() {
    let mut signal = Signal::default();
    signal
        .configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
        .unwrap();
    let initial = signal.snapshot();
    for failure in [SignalFailure::Test, SignalFailure::Commit] {
        let denied = || Err(PresentError::Rejected(failure, Errno::ACCESS.into()));
        for trial in [true, false] {
            assert!(matches!(
                submitted(&mut signal, denied(), trial, |_| false),
                Err(PresentError::Denied)
            ));
            assert_eq!(signal.snapshot(), initial);
        }
        assert!(matches!(
            submitted(&mut signal, denied(), true, |_| true),
            Err(PresentError::Device(_))
        ));
    }
    let draw = Err(PresentError::Draw(Errno::ACCESS.into()));
    assert!(matches!(
        submitted(&mut signal, draw, false, |_| false),
        Err(PresentError::Draw(_))
    ));
    assert_eq!(signal.snapshot(), initial);
}

#[test]
fn a_failed_timing_trial_parks_only_the_rejected_generation() {
    let mut signal = Signal::default();
    signal
        .configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
        .unwrap();
    let failed = || {
        Err(PresentError::Rejected(
            SignalFailure::Commit,
            Errno::NOSPC.into(),
        ))
    };
    // Neither an unplug nor a rendering error proves the mode was bad.
    assert!(matches!(
        submitted(&mut signal, failed(), true, |_| true),
        Err(PresentError::Device(_))
    ));
    assert!(matches!(
        submitted(
            &mut signal,
            Err(PresentError::Draw(Errno::IO.into())),
            true,
            |_| false
        ),
        Err(PresentError::Draw(_))
    ));
    assert!(signal.accepts(Encoding::Sdr));
    assert!(!submitted(&mut signal, failed(), true, |_| false).unwrap());
    assert!(!signal.accepts(Encoding::Sdr));
    let state = signal.snapshot();
    assert_eq!(state.presented, None);
    assert!(!state.settled);
    assert_eq!(state.failure, Some(SignalFailure::Restore));
    assert_eq!(state.errno, Some(Errno::NOSPC.raw_os_error()));
    assert!(signal.rollback(|| true).is_some());
    assert!(signal.rollback(|| false).is_none());
}

#[test]
fn pq10_and_both_enospc_paths_submit_whole_verified_frames() {
    for failure in [None, Some(SignalFailure::Test), Some(SignalFailure::Commit)] {
        let mut panel = Panel::new(SignalPolicy::Hdr, true);
        panel.transition(2, Encoding::Pq, 60, failure);
        if failure.is_some() {
            let state = panel.signal.snapshot();
            assert_eq!(state.presented, Some(Encoding::Sdr));
            assert_eq!(state.target, Encoding::Sdr);
            assert!(!state.settled);
            panel.transition(3, Encoding::Sdr, 41, None);
        }
        assert_eq!(panel.signal.snapshot().failure, failure);
    }
}

#[test]
fn pq_wake_retests_metadata_and_recovers_on_the_retained_route() {
    for failure in [
        None,
        Some(SignalFailure::Test),
        Some(SignalFailure::Commit),
        Some(SignalFailure::Verification),
    ] {
        let mut panel = Panel::new(SignalPolicy::Auto, true);
        panel.transition(2, Encoding::Pq, 60, None);
        panel.standby();
        panel.transition(3, Encoding::Pq, 61, failure);
        if let Some(reason) = failure {
            assert_eq!(panel.signal.snapshot().presented, None);
            assert!(panel.signal.rollback(|| true).is_none());
            // A discarded flip latched the back slot; a rejected atomic
            // request did not. Both demand a newly drawn SDR frame.
            let latched = reason == SignalFailure::Verification;
            panel.transition(4, Encoding::Sdr, if latched { 41 } else { 40 }, None);
            panel.standby();
            panel.transition(5, Encoding::Sdr, if latched { 40 } else { 41 }, None);
        }
        assert_eq!(panel.signal.snapshot().failure, failure);
    }
}

#[test]
fn only_failed_sdr_reenable_reacquires_black_and_a_sibling_can_finish_waking() {
    let mut panel = Panel::new(SignalPolicy::Hdr, true);
    panel.transition(2, Encoding::Pq, 60, None);
    panel.standby();
    let mut peer = Signal::default();
    peer.configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
        .unwrap();
    assert!(peer.flipped(|| Ok(())));
    peer.suspended();
    let mut queue = Flips {
        id: OutputId::next(),
        crtc: from_u32(17).unwrap(),
        counter: Counter::new("fixture", Interface::DisplayPort),
        front: 0,
        pending: None,
    };
    panel.cookie += 1;
    let cookie = panel.cookie;
    assert!(queue.submit(queue.id, 3, |_| Ok(cookie)).unwrap());

    panel.signal.reject(SignalFailure::Renderer, None);
    assert!(panel.signal.rollback(|| false).is_none());
    panel.transition(3, Encoding::Sdr, 40, Some(SignalFailure::Commit));
    assert!(!panel.signal.accepts(Encoding::Sdr));
    let mut replacement = panel.signal.rollback(|| false).unwrap();
    let state = replacement
        .configure(
            SignalPolicy::Hdr,
            203,
            true,
            Some(&signal::display()),
            panel.mode.hdr(),
        )
        .unwrap();
    assert_eq!(state.failure, Some(SignalFailure::Renderer));
    assert!(!state.settled);
    assert!(replacement.flipped(|| Ok(())));
    assert!(replacement.snapshot().settled);
    assert!(replacement.accepts(Encoding::Sdr));
    assert!(replacement.rollback(|| false).is_none());

    let flip = |crtc| PageFlipEvent {
        crtc,
        frame: 9,
        duration: Duration::from_millis(16),
    };
    assert_eq!(
        queue.verified(
            &mut peer,
            cookie,
            flip(panel.flips.crtc),
            |_| unreachable!()
        ),
        None
    );
    assert!(matches!(
        queue.verified(&mut peer, cookie, flip(queue.crtc), |_| Ok(())),
        Some(Event::Flipped { id, frame: 3, .. }) if id == queue.id
    ));
    assert!(peer.snapshot().settled);
}

// Drive the production request builder and flip accounting, substituting
// only the DRM allocations, ioctl responses and property reads.
struct Panel {
    mode: Modeset,
    signal: Signal,
    flips: Flips,
    buffers: Buffers<(DrmFourcc, u32)>,
    cookie: u64,
}

impl Panel {
    fn new(policy: SignalPolicy, renderer: bool) -> Self {
        let mode = crate::modeset::tests::panel();
        let id = OutputId::next();
        let crtc = mode.route.crtc;
        let mut flips = Flips {
            id,
            crtc,
            counter: Counter::new("fixture", Interface::DisplayPort),
            front: 0,
            pending: None,
        };
        let mut signal = Signal::default();
        let initial = signal
            .configure(policy, 203, renderer, Some(&signal::display()), mode.hdr())
            .unwrap();
        assert!(!initial.settled);
        let cookie = COOKIE - 1;
        let flip = PageFlipEvent {
            crtc,
            frame: 1,
            duration: Duration::from_millis(16),
        };
        assert!(flips.submit(id, 1, |_| Ok(cookie)).unwrap());
        assert!(matches!(
            flips.verified(&mut signal, cookie, flip, |peak| {
                readback(&mode, peak, &values(40, false))
            }),
            Some(Event::Flipped { frame: 1, .. })
        ));
        Self {
            mode,
            signal,
            flips,
            buffers: Buffers {
                sdr: [(DrmFourcc::Xrgb8888, 41), (DrmFourcc::Xrgb8888, 40)],
                hdr: None,
            },
            cookie,
        }
    }

    fn standby(&mut self) {
        assert!(self.signal.snapshot().settled);
        let mut sleep = Request::default();
        self.mode.standby(&mut sleep);
        let mut operations = Vec::new();
        sleep
            .commit(None, |request, flags, key| {
                request.assert_layout(&[12], &[1], &[6], &[0]);
                operations.push((flags, key));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            operations,
            [
                (Flags::ALLOW_MODESET | Flags::TEST_ONLY, 0),
                (Flags::ALLOW_MODESET, 0),
            ]
        );
        self.signal.suspended();
        sleep.compare(12, &[from_u32(6).unwrap()], &[0]).unwrap();
        assert_eq!(self.signal.snapshot().presented, None);
        assert!(!self.signal.snapshot().settled);
    }

    fn submit(
        &mut self,
        frame: u64,
        encoding: Encoding,
        expected: &[u64; 21],
        fail: Option<SignalFailure>,
    ) -> bool {
        let Self {
            mode,
            signal,
            flips,
            buffers,
            cookie,
        } = self;
        let id = flips.id;
        let hdr = encoding == Encoding::Pq;
        let next = *cookie + 1;
        let mut attempts = 0;
        let blob = Cell::new(None);
        let result = flips.submit(id, frame, |back| {
            let mut next_fb = 60;
            let &(format, handle) = &*buffers.back(back, encoding, |format| {
                let handle = next_fb;
                next_fb += 1;
                Ok((format, handle))
            })?;
            assert_eq!(
                format,
                if hdr {
                    DrmFourcc::Xrgb2101010
                } else {
                    DrmFourcc::Xrgb8888
                }
            );
            mode.transaction(
                from_u32(handle).unwrap(),
                next,
                signal.peak(),
                |data| {
                    assert!(hdr);
                    blob.set(Some(*data));
                    Ok(BLOB)
                },
                |request, flags, key| {
                    request.assert_layout(&[11, 12, 13], &[5, 6, 10], &FIELDS, expected);
                    assert_eq!(blob.get(), hdr.then(payload));
                    attempts += 1;
                    let stage = if attempts == 1 {
                        assert_eq!((flags, key), (Flags::ALLOW_MODESET | Flags::TEST_ONLY, 0));
                        SignalFailure::Test
                    } else {
                        assert_eq!(
                            flags,
                            Flags::ALLOW_MODESET | Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT
                        );
                        assert_eq!(key, next);
                        SignalFailure::Commit
                    };
                    if fail == Some(stage) {
                        return Err(Errno::NOSPC.into());
                    }
                    Ok(())
                },
                |id| {
                    assert_eq!(id, BLOB);
                    assert_eq!(blob.take(), Some(payload()));
                },
            )
            .map_err(|(failure, error)| PresentError::Rejected(failure, error))?;
            Ok(next)
        });
        assert_eq!(blob.get(), None);
        let tested_only = fail == Some(SignalFailure::Test);
        assert_eq!(attempts, if tested_only { 1 } else { 2 });
        let accepted = submitted(signal, result, false, crate::card::gone).unwrap();
        if accepted {
            *cookie = next;
        }
        accepted
    }

    fn transition(&mut self, frame: u64, encoding: Encoding, fb: u64, fail: Option<SignalFailure>) {
        let before = self.signal.snapshot();
        assert!(!before.settled);
        assert!(self.signal.accepts(encoding) && self.signal.transition());
        let hdr = encoding == Encoding::Pq;
        let expected = values(fb, hdr);
        let accepted = self.submit(frame, encoding, &expected, fail);
        let rejected = matches!(fail, Some(SignalFailure::Test | SignalFailure::Commit));
        assert_eq!(accepted, !rejected);
        let signal = &mut self.signal;
        let flips = &mut self.flips;
        let id = flips.id;
        let crtc = flips.crtc;
        let flip = || PageFlipEvent {
            crtc,
            frame: frame as u32,
            duration: Duration::from_millis(16 * frame),
        };
        assert_eq!(signal.snapshot().presented, before.presented);
        assert!(!signal.snapshot().settled);
        let stale = if rejected {
            self.cookie + 1
        } else {
            self.cookie - 1
        };
        assert_eq!(
            flips.verified(signal, stale, flip(), |_| panic!(
                "unsubmitted or stale flip"
            )),
            None
        );
        if rejected {
            assert_eq!(signal.snapshot().errno, Some(Errno::NOSPC.raw_os_error()));
        } else {
            let event = flips.verified(signal, self.cookie, flip(), |peak| {
                let mut actual = expected;
                if fail == Some(SignalFailure::Verification) {
                    actual[if hdr { 2 } else { 11 }] = 0;
                }
                readback(&self.mode, peak, &actual)
            });
            if fail.is_some() {
                assert_eq!(event, Some(Event::Discarded { id, frame }));
                assert_eq!(signal.snapshot().presented, None);
            } else {
                assert!(matches!(
                    event,
                    Some(Event::Flipped { id: head, frame: completed, .. })
                        if head == id && completed == frame
                ));
            }
        }
        let state = signal.snapshot();
        assert_eq!(state.link_bpc, None);
        if let Some(failure) = fail {
            assert!(!state.settled);
            assert!(!signal.accepts(Encoding::Pq));
            let reason = if hdr { failure } else { SignalFailure::Restore };
            assert_eq!(state.failure, Some(reason));
        } else {
            assert!(state.settled);
            assert_eq!(state.presented, Some(encoding));
            assert_eq!(state.target, encoding);
            assert_eq!(state.failure, before.failure);
            assert!(!signal.transition());
        }
    }
}
