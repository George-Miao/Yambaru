use std::cell::Cell;
use std::time::Duration;

use drm::control::AtomicCommitFlags as Flags;
use drm::control::connector::Interface;
use rustix::io::Errno;

use super::*;
use crate::{VrrFailure, signal};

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

fn readback(mode: &Modeset, check: Check, expected: &[u64; 21]) -> Readback {
    let Check::Signal(peak) = check else {
        panic!("a signal transition must verify the complete route");
    };
    let props = FIELDS.map(|id| from_u32(id).unwrap());
    mode.readback(
        peak,
        &props[5..11],
        &expected[5..11],
        |request| {
            request.compare(11, &props[..5], &expected[..5])?;
            request.compare(13, &props[11..], &expected[11..])
        },
        |id| {
            assert_eq!(id, BLOB);
            Ok(payload().to_vec())
        },
    )
}

#[test]
fn initial_black_requires_both_a_valid_route_and_fixed_refresh() {
    let mode = crate::modeset::tests::panel(false);
    let mut actual = values(40, false);
    readback(&mode, Check::Signal(None), &actual)
        .initial()
        .unwrap();
    actual[10] = 1;
    let adaptive = readback(&mode, Check::Signal(None), &actual);
    assert!(adaptive.status.is_ok());
    assert!(adaptive.initial().is_err());
    actual[10] = 0;
    actual[5] = 0;
    let broken = readback(&mode, Check::Signal(None), &actual);
    assert!(broken.status.is_err());
    assert!(broken.initial().is_err());
}

#[test]
fn a_composed_fence_is_part_of_the_commit_but_not_readback_or_legacy_retries() {
    use std::os::fd::AsRawFd;

    use rustix::fs::{MemfdFlags, memfd_create};

    let mut mode = crate::modeset::tests::panel(true);
    let fence = memfd_create(c"producer", MemfdFlags::CLOEXEC).unwrap();
    let fd = fence.as_raw_fd() as u64;
    let image = Image {
        fb: from_u32(62).unwrap(),
        fence: Some((mode.in_fence.unwrap(), fence.as_fd())),
    };
    let mut fields = FIELDS.to_vec();
    fields.push(22);
    let mut pq = values(62, true).to_vec();
    pq.push(fd);
    let event = Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT;
    for reject in [true, false] {
        let mut calls = Vec::new();
        let result = mode.transaction(
            image,
            COOKIE,
            Some(800),
            |data| {
                assert_eq!(*data, payload());
                Ok(BLOB)
            },
            |request, flags, key| {
                request.assert_layout(&[11, 12, 13], &[5, 6, 11], &fields, &pq);
                calls.push((flags, key));
                if reject && flags.contains(Flags::PAGE_FLIP_EVENT) {
                    return Err(Errno::INVAL.into());
                }
                Ok(())
            },
            |blob| assert_eq!(blob, BLOB),
        );
        assert_eq!(
            calls,
            [
                (Flags::TEST_ONLY | Flags::ALLOW_MODESET, 0),
                (event | Flags::ALLOW_MODESET, COOKIE),
            ]
        );
        if reject {
            assert!(matches!(result, Err((SignalFailure::Commit, _))));
            readback(&mode, Check::Signal(None), &values(40, false))
                .initial()
                .unwrap();
        } else {
            result.unwrap();
            readback(&mode, Check::Signal(Some(800)), &values(62, true))
                .initial()
                .unwrap();
        }
    }
    let next = Image {
        fb: from_u32(63).unwrap(),
        ..image
    };
    mode.flip(next, COOKIE + 1, None, |arrays, flags, key| {
        arrays.assert_layout(&[13], &[2], &[12, 22], &[63, fd]);
        assert_eq!((flags, key), (event, COOKIE + 1));
        Ok(())
    })
    .unwrap();
    mode.transaction(
        Image::ready(from_u32(41).unwrap()),
        COOKIE + 2,
        None,
        |_| unreachable!(),
        |request, _, _| {
            request.assert_layout(&[11, 12, 13], &[5, 6, 10], &FIELDS, &values(41, false));
            Ok(())
        },
        |_| unreachable!(),
    )
    .unwrap();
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
            let busy = Err(PresentError::Rejected(failure, Errno::BUSY.into()));
            assert!(!submitted(&mut signal, busy, trial, |_| false).unwrap());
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
fn live_signal_switches_both_ways_and_reestablishes_fixed_refresh_on_the_flip() {
    let mut panel = Panel::new(SignalPolicy::Sdr, true);
    assert!(panel.request(true));
    assert!(panel.refresh(41, Some(true), None).unwrap());
    panel.complete_refresh(Some(1));

    let pq = panel.retune(SignalPolicy::Auto, 203).unwrap();
    assert_eq!(pq.policy, SignalPolicy::Auto);
    assert_eq!(pq.presented, Some(Encoding::Sdr));
    assert_eq!(pq.target, Encoding::Pq);
    assert_eq!(pq.peak_nits, Some(800));
    assert!(!pq.settled);
    assert!(panel.vrr.snapshot().active);
    panel.transition(3, Encoding::Pq, 61, None);
    assert!(!panel.vrr.snapshot().active);
    assert!(panel.request(true));

    let sdr = panel.retune(SignalPolicy::Sdr, 203).unwrap();
    assert_eq!(sdr.presented, Some(Encoding::Pq));
    assert_eq!(sdr.target, Encoding::Sdr);
    assert_eq!(sdr.peak_nits, None);
    assert!(!sdr.settled);
    panel.transition(4, Encoding::Sdr, 41, None);
    assert!(panel.vrr.snapshot().pending);
}

#[test]
fn live_white_changes_need_full_transactions_even_when_the_encoding_matches() {
    let mut panel = Panel::new(SignalPolicy::Sdr, true);
    let sdr = panel.retune(SignalPolicy::Sdr, 220).unwrap();
    assert_eq!(sdr.presented, Some(sdr.target));
    assert!(!sdr.settled);
    panel.transition(2, Encoding::Sdr, 41, None);

    panel.retune(SignalPolicy::Hdr, 220).unwrap();
    panel.transition(3, Encoding::Pq, 61, None);
    let pq = panel.retune(SignalPolicy::Hdr, 720).unwrap();
    assert_eq!(pq.presented, Some(Encoding::Pq));
    assert!(!pq.settled);
    panel.transition(4, Encoding::Pq, 60, None);

    let fallback = panel.retune(SignalPolicy::Hdr, 721).unwrap();
    assert_eq!(fallback.presented, Some(Encoding::Pq));
    assert_eq!(fallback.failure, Some(SignalFailure::Luminance));
    assert_eq!(fallback.peak_nits, None);
    panel.transition(5, Encoding::Sdr, 40, None);
}

#[test]
fn live_sdr_rejection_recovers_on_the_same_timing_before_reacquisition() {
    for custom in [false, true] {
        for failure in [SignalFailure::Test, SignalFailure::Commit] {
            let mut panel = Panel::new(SignalPolicy::Sdr, true);
            panel.retune(SignalPolicy::Sdr, 220).unwrap();
            let before = panel.flips.id;
            assert!(!panel.submit(2, Encoding::Sdr, &values(41, false), Some(failure)));
            let signal = panel.signal.snapshot();
            assert!(!signal.settled);
            assert_eq!(signal.presented, Some(Encoding::Sdr));
            assert!(panel.rollback(custom).is_none());
            assert!(panel.retune(SignalPolicy::Hdr, 203).is_none());
            panel.transition(3, Encoding::Sdr, 41, None);
            assert_eq!(panel.flips.id, before);
            assert!(panel.signal.snapshot().settled);

            // If the recovery itself fails, reacquire black without
            // reverting a known-good custom timing or retrying forever.
            panel.retune(SignalPolicy::Sdr, 240).unwrap();
            assert!(!panel.submit(4, Encoding::Sdr, &values(40, false), Some(failure)));
            panel.transition(5, Encoding::Sdr, 40, Some(SignalFailure::Verification));
            let retry = panel.rollback(custom).unwrap();
            assert!(!panel.signal.accepts(Encoding::Sdr));
            verify_retained_timing(&retry, custom);
            let mut black = Panel::new(SignalPolicy::Sdr, true);
            black.signal = retry.signal;
            black
                .signal
                .configure(SignalPolicy::Sdr, 240, true, None, Ok(()))
                .unwrap();
            black.transition(6, Encoding::Sdr, 41, Some(failure));
            assert!(black.rollback(custom).unwrap().exhausted);
        }
    }
}

fn verify_retained_timing(retry: &Rollback, custom: bool) {
    assert!(retry.park_on_failure() && !retry.exhausted);
    let modes = crate::timing::tests::panel();
    let verified = modes[usize::from(custom)];
    let requested = crate::VideoMode::new(1920, 1080, 59_940);
    let timings = crate::timing::Timings::select("vkms", &modes, requested).unwrap();
    let mut attempts = Vec::new();
    let refused = timings.start(retry.start, |mode| {
        attempts.push(mode);
        Err::<(), _>(Errno::NOSPC.into())
    });
    assert!(refused.is_err());
    assert_eq!(attempts, [verified]);

    let (_, actual, fallback) = timings.start(retry.start, |_| Ok(())).unwrap();
    assert_eq!((actual, fallback), (verified, None));
}

#[test]
fn a_verified_live_signal_retains_timing_if_fixed_refresh_recovery_fails() {
    for failure in [VrrFailure::Test, VrrFailure::Commit] {
        let mut panel = Panel::new(SignalPolicy::Sdr, true);
        panel.retune(SignalPolicy::Hdr, 203).unwrap();
        panel.transition_with_refresh(2, Encoding::Pq, 60, None, false);
        assert_eq!(panel.signal.snapshot().presented, Some(Encoding::Pq));
        assert_eq!(panel.vrr.snapshot().failure, Some(VrrFailure::Verification));
        assert!(matches!(
            panel.refresh(61, Some(false), Some((failure, Errno::NOSPC))),
            Err(PresentError::Retired)
        ));
        let retry = panel.rollback(true).unwrap();
        assert!(retry.inhibit_vrr);
        verify_retained_timing(&retry, true);
    }
}

#[test]
fn live_signal_on_an_unsupported_sink_requires_verified_sdr() {
    let mut panel = Panel::new(SignalPolicy::Sdr, false);
    let fallback = panel
        .signal
        .request(SignalPolicy::Hdr, 203, false, None, panel.mode.hdr(), true)
        .unwrap();
    assert_eq!(fallback.failure, Some(SignalFailure::Edid));
    assert_eq!(fallback.presented, Some(Encoding::Sdr));
    assert!(!fallback.settled);
    panel.transition(2, Encoding::Sdr, 41, None);
}

#[test]
fn live_signal_waits_for_flips_refresh_recovery_wake_and_color_recovery() {
    let mut panel = Panel::new(SignalPolicy::Sdr, true);
    let deferred = |panel: &mut Panel| {
        let before = panel.signal.snapshot();
        assert_eq!(panel.retune(SignalPolicy::Auto, 250), None);
        assert_eq!(panel.signal.snapshot(), before);
    };
    assert!(panel.refresh(41, None, None).unwrap());
    deferred(&mut panel);
    panel.complete_refresh(None);
    assert!(panel.request(true));
    assert!(panel.refresh(40, Some(true), None).unwrap());
    panel.complete_refresh(Some(0));
    deferred(&mut panel);
    assert!(panel.refresh(41, Some(false), None).unwrap());
    panel.complete_refresh(Some(0));

    panel.standby();
    deferred(&mut panel);
    panel.transition(5, Encoding::Sdr, 40, None);
    panel.retune(SignalPolicy::Hdr, 203).unwrap();
    deferred(&mut panel);
    panel.transition(6, Encoding::Pq, 60, Some(SignalFailure::Test));
    deferred(&mut panel);
    panel.transition(7, Encoding::Sdr, 41, Some(SignalFailure::Commit));
    deferred(&mut panel);
    assert!(!panel.signal.accepts(Encoding::Sdr));
    assert!(!panel.signal.accepts(Encoding::Pq));
}

#[test]
fn live_pq_rejection_requires_fresh_sdr_before_an_explicit_retry() {
    for failure in [
        SignalFailure::Test,
        SignalFailure::Commit,
        SignalFailure::Verification,
    ] {
        let mut panel = Panel::new(SignalPolicy::Sdr, true);
        panel.retune(SignalPolicy::Auto, 203).unwrap();
        panel.transition(2, Encoding::Pq, 60, Some(failure));
        let latched = failure == SignalFailure::Verification;
        let state = panel.signal.snapshot();
        assert_eq!(state.presented, (!latched).then_some(Encoding::Sdr));
        assert_eq!(state.target, Encoding::Sdr);
        assert_eq!(panel.retune(SignalPolicy::Auto, 204), None);
        panel.transition(3, Encoding::Sdr, if latched { 40 } else { 41 }, None);
        assert_eq!(panel.signal.snapshot().failure, Some(failure));

        let retry = panel.retune(SignalPolicy::Auto, 204).unwrap();
        assert_eq!(retry.failure, None);
        assert_eq!(retry.errno, None);
        assert_eq!(retry.presented, Some(Encoding::Sdr));
        panel.transition(4, Encoding::Pq, if latched { 60 } else { 61 }, None);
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
    let mut vrr = Vrr::new(false, false);
    let mut queue = Flips {
        id: OutputId::next(),
        crtc: from_u32(17).unwrap(),
        counter: Counter::new("fixture", Interface::DisplayPort),
        front: 0,
        imported: None,
        pending: None,
    };
    panel.cookie += 1;
    let cookie = panel.cookie;
    assert!(queue.submit(queue.id, 3, |_| Ok(cookie)).unwrap());

    panel.signal.reject(SignalFailure::Renderer, None);
    assert!(panel.signal.rollback(|| false).is_none());
    panel.transition(3, Encoding::Sdr, 40, Some(SignalFailure::Commit));
    assert!(!panel.signal.accepts(Encoding::Sdr));
    let (mut replacement, recovery) = panel.signal.rollback(|| false).unwrap();
    assert!(recovery == Recovery::Wake);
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
            &mut vrr,
            cookie,
            flip(panel.flips.crtc),
            |_| unreachable!()
        ),
        None
    );
    assert!(matches!(
        queue.verified(&mut peer, &mut vrr, cookie, flip(queue.crtc), |_| Readback::single(Ok(()))),
        Some(Event::Flipped { id, frame: 3, .. }) if id == queue.id
    ));
    assert!(peer.snapshot().settled);
}

#[test]
fn vrr_only_latches_the_submitted_value_after_a_matching_flip_and_readback() {
    let mut panel = Panel::new(SignalPolicy::Sdr, false);
    let fixed = VrrState {
        capable: true,
        ..VrrState::default()
    };
    assert_eq!(panel.vrr.snapshot(), fixed);
    assert!(panel.refresh(41, None, None).unwrap());
    assert!(!panel.request(true));
    assert!(matches!(
        panel.complete_refresh(None),
        Event::Flipped { .. }
    ));
    assert!(!panel.vrr.snapshot().active);
    assert!(panel.request(true));
    assert!(panel.refresh(40, Some(true), None).unwrap());
    assert_eq!(
        panel.vrr.snapshot(),
        VrrState {
            pending: true,
            ..fixed
        }
    );
    assert!(!panel.request(false));
    assert!(matches!(
        panel.complete_refresh(Some(1)),
        Event::Flipped { .. }
    ));
    assert_eq!(
        panel.vrr.snapshot(),
        VrrState {
            active: true,
            pending: true,
            ..fixed
        }
    );
    assert!(panel.request(false));
    assert!(panel.refresh(41, Some(false), None).unwrap());
    assert!(panel.vrr.snapshot().active);
    assert!(matches!(
        panel.complete_refresh(Some(0)),
        Event::Flipped { .. }
    ));
    assert_eq!(panel.vrr.snapshot(), fixed);
    assert!(!panel.request(false));
}

#[test]
fn vrr_staged_content_can_veto_an_enable_or_require_a_disable_on_its_own_flip() {
    let mut panel = Panel::new(SignalPolicy::Sdr, false);
    assert!(panel.request(true));
    assert!(
        panel
            .refresh_frame(41, None, None, FrameRefresh::Fixed)
            .unwrap()
    );
    panel.complete_refresh(None);
    assert!(!panel.vrr.snapshot().active);
    assert!(panel.request(true));
    assert!(panel.refresh(40, Some(true), None).unwrap());
    panel.complete_refresh(Some(1));
    assert!(!panel.request(true));
    assert!(
        panel
            .refresh_frame(41, Some(false), None, FrameRefresh::Fixed)
            .unwrap()
    );
    panel.complete_refresh(Some(0));
    assert!(!panel.vrr.snapshot().active);
}

#[test]
fn vrr_waits_for_pq_and_restarts_fixed_across_standby_and_sdr_rollback() {
    let mut panel = Panel::new(SignalPolicy::Hdr, true);
    assert!(!panel.request(true));
    panel.transition(2, Encoding::Pq, 60, None);
    assert!(!panel.vrr.snapshot().active);
    assert!(panel.request(true));
    assert!(panel.refresh(61, Some(true), None).unwrap());
    panel.complete_refresh(Some(1));
    assert!(panel.vrr.snapshot().active);
    assert!(!panel.request(true));
    assert!(panel.refresh(60, None, None).unwrap());
    panel.complete_refresh(None);
    assert!(panel.vrr.snapshot().active);
    panel.standby();
    assert!(!panel.vrr.snapshot().active);
    assert!(!panel.request(true));
    assert!(panel.vrr.snapshot().pending);
    panel.transition(5, Encoding::Pq, 61, None);
    assert!(!panel.vrr.snapshot().active);
    assert!(panel.vrr.snapshot().pending);
    assert!(panel.request(true));
    assert!(panel.refresh(60, Some(true), None).unwrap());
    panel.complete_refresh(Some(1));
    panel.signal.reject(SignalFailure::Renderer, None);
    assert!(!panel.request(true));
    panel.transition(7, Encoding::Sdr, 40, None);
    assert!(!panel.vrr.snapshot().active);
    assert!(panel.request(true));
}

#[test]
fn vrr_failed_standby_readback_and_rejected_wake_bound_fixed_recovery() {
    for failure in [SignalFailure::Test, SignalFailure::Commit] {
        for actual in [[0, 1], [1, 0], [1, 1]] {
            let mut panel = Panel::new(SignalPolicy::Sdr, false);
            assert!(panel.request(true));
            assert!(panel.refresh(41, Some(true), None).unwrap());
            panel.complete_refresh(Some(1));
            assert!(panel.standby_readback(actual).is_err());
            let unverified = actual[1] != 0;
            assert_eq!(panel.vrr.snapshot().active, unverified);
            assert!(panel.rollback(false).is_none());
            panel.transition(3, Encoding::Sdr, 40, Some(failure));
            let retry = panel.rollback(false).unwrap();
            assert_eq!(retry.inhibit_vrr, unverified);
            assert!(!retry.exhausted);
        }
    }
}

#[test]
fn vrr_disagreement_keeps_custom_timing_only_when_the_wake_signal_was_verified() {
    for signal_failure in [None, Some(SignalFailure::Verification)] {
        let mut panel = Panel::new(SignalPolicy::Sdr, false);
        assert!(panel.request(true));
        assert!(panel.refresh(41, Some(true), None).unwrap());
        panel.complete_refresh(Some(1));
        assert!(panel.standby_readback([0, 1]).is_err());
        panel.transition_with_refresh(3, Encoding::Sdr, 40, signal_failure, false);
        let retry = panel.rollback(true).unwrap();
        assert!(retry.inhibit_vrr);
        assert_eq!(retry.start == Start::Default, signal_failure.is_some());
    }
}

#[test]
fn vrr_mismatch_at_wake_keeps_a_verified_pq_signal_and_requires_fixed_recovery() {
    let mut panel = Panel::new(SignalPolicy::Hdr, true);
    panel.transition(2, Encoding::Pq, 60, None);
    let good = panel.signal.snapshot();
    panel.standby();
    assert!(!panel.request(true));
    panel.transition_with_refresh(3, Encoding::Pq, 61, None, false);
    assert_eq!(panel.signal.snapshot(), good);
    assert_eq!(panel.vrr.snapshot().failure, Some(VrrFailure::Verification));
    assert!(panel.refresh(60, Some(false), None).unwrap());
    assert!(matches!(
        panel.complete_refresh(Some(0)),
        Event::Flipped { .. }
    ));
    assert_eq!(panel.signal.snapshot(), good);
    assert!(!panel.request(true));
}

#[test]
fn vrr_sdr_fallback_confirms_fixed_without_retrying_a_failed_enable() {
    let mut panel = Panel::new(SignalPolicy::Auto, true);
    panel.transition(2, Encoding::Pq, 60, None);
    assert!(panel.request(true));
    assert!(panel.refresh(61, Some(true), None).unwrap());
    assert!(matches!(
        panel.complete_refresh(Some(0)),
        Event::Discarded {
            refresh_only: true,
            ..
        }
    ));
    panel.signal.reject(SignalFailure::Renderer, None);
    panel.transition(4, Encoding::Sdr, 41, None);
    let fixed = panel.vrr.snapshot();
    assert!(!fixed.active && !fixed.pending);
    assert_eq!(fixed.failure, Some(VrrFailure::Verification));
    assert!(!panel.request(true));
    assert!(!panel.request(false));
    assert!(panel.request(true));
}

#[test]
fn color_readback_failure_does_not_discredit_a_confirmed_fixed_crtc() {
    let mut panel = Panel::new(SignalPolicy::Hdr, true);
    panel.transition(2, Encoding::Pq, 60, None);
    assert!(panel.request(true));
    assert!(panel.refresh(61, Some(true), None).unwrap());
    panel.complete_refresh(Some(1));
    assert!(panel.vrr.snapshot().active);
    panel.signal.reject(SignalFailure::Renderer, None);
    panel.transition(4, Encoding::Sdr, 41, Some(SignalFailure::Verification));
    assert!(!panel.vrr.snapshot().active);
    assert_eq!(panel.vrr.snapshot().failure, None);
}

#[test]
fn vrr_enable_rejection_presents_the_same_pq_frame_at_fixed_refresh_without_retrying() {
    for failure in [VrrFailure::Test, VrrFailure::Commit] {
        let mut panel = Panel::new(SignalPolicy::Auto, true);
        panel.transition(2, Encoding::Pq, 60, None);
        let signal = panel.signal.snapshot();
        assert!(panel.request(true));
        assert!(
            panel
                .refresh(61, Some(true), Some((failure, Errno::NOSPC)))
                .unwrap()
        );
        assert!(matches!(
            panel.complete_refresh(None),
            Event::Flipped { .. }
        ));
        assert_eq!(panel.signal.snapshot(), signal);
        assert_eq!(
            panel.vrr.snapshot(),
            VrrState {
                capable: true,
                failure: Some(failure),
                ..VrrState::default()
            }
        );
        assert!(!panel.request(true));
        assert!(panel.refresh(60, None, None).unwrap());
        panel.complete_refresh(None);
        assert!(!panel.request(false));
        assert!(panel.request(true));
    }
}

#[test]
fn vrr_mismatch_discards_then_requires_a_verified_fixed_frame_on_that_head_only() {
    let mut panel = Panel::new(SignalPolicy::Sdr, false);
    let mut peer = Panel::new(SignalPolicy::Sdr, false);
    let before = panel.signal.snapshot();
    assert!(peer.request(true));
    assert!(peer.refresh(41, Some(true), None).unwrap());
    assert!(panel.request(true));
    assert!(panel.refresh(41, Some(true), None).unwrap());
    assert!(matches!(
        panel.complete_refresh(Some(0)),
        Event::Discarded { .. }
    ));
    assert_eq!(panel.signal.snapshot(), before);
    let recovery = VrrState {
        capable: true,
        active: false,
        pending: true,
        failure: Some(VrrFailure::Verification),
    };
    assert_eq!(panel.vrr.snapshot(), recovery);
    assert!(panel.request(true));
    assert!(panel.refresh(40, Some(false), None).unwrap());
    assert_eq!(panel.vrr.snapshot(), recovery);
    assert!(matches!(
        peer.complete_refresh(Some(1)),
        Event::Flipped { .. }
    ));
    assert!(peer.vrr.snapshot().active);
    assert!(matches!(
        panel.complete_refresh(Some(0)),
        Event::Flipped { .. }
    ));
    assert_eq!(
        panel.vrr.snapshot(),
        VrrState {
            pending: false,
            ..recovery
        }
    );
    assert!(!panel.request(true));
    assert!(peer.vrr.snapshot().active);
}

#[test]
fn vrr_failed_disable_or_unverified_restore_retires_without_an_enable_loop() {
    for rejection in [Some(VrrFailure::Test), Some(VrrFailure::Commit), None] {
        let mut panel = Panel::new(SignalPolicy::Sdr, false);
        assert!(panel.request(true));
        assert!(panel.refresh(41, Some(true), None).unwrap());
        panel.complete_refresh(Some(1));
        assert!(panel.request(false));
        if let Some(stage) = rejection {
            assert!(matches!(
                panel.refresh(40, Some(false), Some((stage, Errno::NOSPC))),
                Err(PresentError::Retired)
            ));
            assert!(panel.flips.pending.is_none());
        } else {
            assert!(panel.refresh(40, Some(false), None).unwrap());
            assert!(matches!(
                panel.complete_refresh(Some(1)),
                Event::Discarded { .. }
            ));
            assert!(panel.request(false));
            assert!(panel.refresh(41, Some(false), None).unwrap());
            assert!(matches!(
                panel.complete_refresh(Some(1)),
                Event::Discarded { .. }
            ));
        }
        assert!(panel.vrr.retiring());
        assert!(
            panel.vrr.snapshot().active,
            "no fixed readback on this generation"
        );
        assert_eq!(panel.vrr.snapshot().failure, Some(VrrFailure::Restore));
        assert!(!panel.request(true));
        let mut replacement = Vrr::new(true, panel.vrr.retiring());
        assert!(!replacement.request(false, false));
        assert!(!replacement.request(true, false));
        replacement.baseline(true);
        assert!(!replacement.request(true, true));
        assert_eq!(
            replacement.snapshot().failure,
            Some(VrrFailure::Verification)
        );
    }
}

#[test]
fn vrr_unsupported_link_and_master_loss_never_trigger_optional_retries() {
    let mut panel = Panel::with_link(SignalPolicy::Sdr, false, false);
    assert!(!panel.request(true));
    assert!(panel.refresh(41, None, None).unwrap());
    panel.complete_refresh(None);
    assert_eq!(panel.vrr.snapshot(), VrrState::default());
    panel.standby();

    for stage in [VrrFailure::Test, VrrFailure::Commit] {
        let mut panel = Panel::new(SignalPolicy::Sdr, false);
        assert!(panel.request(true));
        let before = panel.signal.snapshot();
        assert!(matches!(
            panel.refresh(41, Some(true), Some((stage, Errno::ACCESS))),
            Err(PresentError::Denied)
        ));
        assert!(panel.flips.pending.is_none());
        assert_eq!(panel.signal.snapshot(), before);
        assert_eq!(panel.vrr.snapshot().failure, None);
    }
}

// Drive the production request builder and flip accounting, substituting
// only the DRM allocations, ioctl responses and property reads.
struct Panel {
    mode: Modeset,
    signal: Signal,
    vrr: Vrr,
    flips: Flips,
    buffers: Buffers<(DrmFourcc, u32)>,
    cookie: u64,
}

impl Panel {
    fn new(policy: SignalPolicy, renderer: bool) -> Self {
        Self::with_link(policy, renderer, true)
    }

    fn with_link(policy: SignalPolicy, renderer: bool, capable: bool) -> Self {
        let mode = crate::modeset::tests::panel(capable);
        let mut vrr = Vrr::new(mode.vrr_capable, false);
        let id = OutputId::next();
        let crtc = mode.route.crtc;
        let mut flips = Flips {
            id,
            crtc,
            counter: Counter::new("fixture", Interface::DisplayPort),
            front: 0,
            imported: None,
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
            flips.verified(&mut signal, &mut vrr, cookie, flip, |check| {
                readback(&mode, check, &values(40, false))
            }),
            Some(Event::Flipped { frame: 1, .. })
        ));
        Self {
            mode,
            signal,
            vrr,
            flips,
            buffers: Buffers {
                sdr: [(DrmFourcc::Xrgb8888, 41), (DrmFourcc::Xrgb8888, 40)],
                hdr: None,
            },
            cookie,
        }
    }

    fn standby(&mut self) {
        self.standby_readback([0, 0]).unwrap();
    }

    fn standby_readback(&mut self, values: [u64; 2]) -> io::Result<()> {
        assert!(self.signal.snapshot().settled);
        let mut sleep = Request::default();
        self.mode.standby(&mut sleep);
        let mut operations = Vec::new();
        sleep
            .commit(None, |request, flags, key| {
                request.assert_layout(&[12], &[2], &[6, 11], &[0, 0]);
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
        self.vrr.request(false, false);
        let props = [from_u32(6).unwrap(), from_u32(11).unwrap()];
        assert_eq!(self.signal.snapshot().presented, None);
        assert!(!self.signal.snapshot().settled);
        standby_result(&mut self.vrr, self.mode.controller(&sleep, &props, &values))
    }

    fn rollback(&self, custom: bool) -> Option<Rollback> {
        Rollback::for_output(&self.signal, &self.vrr, None, || {
            (crate::timing::tests::panel()[usize::from(custom)], custom)
        })
    }

    fn retune(&mut self, policy: SignalPolicy, white: u16) -> Option<SignalState> {
        self.signal.request(
            policy,
            white,
            true,
            Some(&signal::display()),
            self.mode.hdr(),
            self.flips.can_switch(&self.vrr),
        )
    }

    fn request(&mut self, enable: bool) -> bool {
        let ready = self.flips.pending.is_none() && self.signal.snapshot().settled;
        self.vrr.request(enable, ready)
    }

    // Drive the same FB-only path for both normal flips and a rejected
    // enable. A rejected test must never reach the changing commit.
    fn refresh(
        &mut self,
        fb: u32,
        change: Option<bool>,
        reject: Option<(VrrFailure, Errno)>,
    ) -> Result<bool, PresentError> {
        self.refresh_frame(fb, change, reject, FrameRefresh::Requested)
    }

    fn refresh_frame(
        &mut self,
        fb: u32,
        change: Option<bool>,
        reject: Option<(VrrFailure, Errno)>,
        refresh: FrameRefresh,
    ) -> Result<bool, PresentError> {
        let next = self.cookie + 1;
        let mut tested = false;
        let mut committed = false;
        let mut ordinary = false;
        let result = self.flips.submit(self.flips.id, next, |back| {
            let buffers = self.buffers.hdr.as_ref().unwrap_or(&self.buffers.sdr);
            assert_eq!(buffers[back].1, fb);
            self.vrr.flip(
                self.signal.snapshot().settled,
                refresh,
                |target| {
                    self.mode.flip(
                        Image::ready(from_u32(fb).unwrap()),
                        next,
                        target,
                        |arrays, flags, key| {
                            let event = Flags::PAGE_FLIP_EVENT | Flags::NONBLOCK;
                            if flags == event {
                                assert!(!ordinary);
                                ordinary = true;
                                arrays.assert_layout(&[13], &[1], &[12], &[fb.into()]);
                                assert_eq!(key, next);
                                return Ok(());
                            }
                            arrays.assert_layout(
                                &[12, 13],
                                &[1, 1],
                                &[11, 12],
                                &[change.unwrap().into(), fb.into()],
                            );
                            let stage = if !tested {
                                assert_eq!(
                                    (flags, key),
                                    (Flags::TEST_ONLY | Flags::ALLOW_MODESET, 0)
                                );
                                tested = true;
                                VrrFailure::Test
                            } else {
                                assert!(!committed);
                                assert_eq!((flags, key), (event | Flags::ALLOW_MODESET, next));
                                committed = true;
                                VrrFailure::Commit
                            };
                            if let Some((fail, error)) = reject
                                && fail == stage
                            {
                                return Err(error.into());
                            }
                            Ok(())
                        },
                    )
                },
                crate::card::gone,
            )?;
            Ok(next)
        });
        assert_eq!(tested, change.is_some());
        assert_eq!(
            committed,
            tested && !matches!(reject, Some((VrrFailure::Test, _)))
        );
        let accepted = submitted(&mut self.signal, result, false, crate::card::gone)?;
        assert_eq!(ordinary, change.is_none() || reject.is_some());
        if accepted {
            self.cookie = next;
        }
        Ok(accepted)
    }

    fn complete_refresh(&mut self, actual: Option<u64>) -> Event {
        let crtc = self.flips.crtc;
        let flip = |crtc| PageFlipEvent {
            crtc,
            frame: self.cookie as u32,
            duration: Duration::from_millis(48),
        };
        for (cookie, controller) in [
            (self.cookie - 1, crtc),
            (self.cookie, from_u32(17).unwrap()),
        ] {
            let before = self.vrr.snapshot();
            let stale = self.flips.verified(
                &mut self.signal,
                &mut self.vrr,
                cookie,
                flip(controller),
                |_| unreachable!(),
            );
            assert_eq!(stale, None);
            assert_eq!(self.vrr.snapshot(), before);
        }
        self.flips
            .verified(
                &mut self.signal,
                &mut self.vrr,
                self.cookie,
                flip(crtc),
                |check| {
                    let Check::Vrr(enabled) = check else {
                        panic!("settled flips never renegotiate color");
                    };
                    let props = [from_u32(6).unwrap(), from_u32(11).unwrap()];
                    Readback::single(self.mode.verify_vrr(
                        enabled,
                        &props,
                        &[1, actual.expect("no readback on steady flips")],
                    ))
                },
            )
            .unwrap()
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
            ..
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
                Image::ready(from_u32(handle).unwrap()),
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
        self.transition_with_refresh(frame, encoding, fb, fail, true);
    }

    fn transition_with_refresh(
        &mut self,
        frame: u64,
        encoding: Encoding,
        fb: u64,
        fail: Option<SignalFailure>,
        fixed: bool,
    ) {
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
            flips.verified(signal, &mut self.vrr, stale, flip(), |_| panic!(
                "unsubmitted or stale flip"
            )),
            None
        );
        if rejected {
            assert_eq!(signal.snapshot().errno, Some(Errno::NOSPC.raw_os_error()));
        } else {
            let event = flips.verified(signal, &mut self.vrr, self.cookie, flip(), |check| {
                let mut actual = expected;
                actual[10] = u64::from(!fixed);
                if fail == Some(SignalFailure::Verification) {
                    actual[if hdr { 2 } else { 11 }] = 0;
                }
                readback(&self.mode, check, &actual)
            });
            if fail.is_some() || !fixed {
                assert_eq!(
                    event,
                    Some(Event::Discarded {
                        id,
                        frame,
                        refresh_only: fail.is_none()
                    })
                );
                if fail.is_some() {
                    assert_eq!(signal.snapshot().presented, None);
                }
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
