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
    let mut signal = Signal::default();
    signal
        .configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
        .unwrap();
    assert!(!signal.suspendible());
    let mut panel = crate::modeset::tests::panel();
    assert!(signal.flipped(|| readback(&panel, None, &values(40, false))));
    assert!(signal.suspendible());
    let mut sleep = Request::default();
    panel.standby(&mut sleep);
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
    signal.resume();
    assert!(signal.transition());
    assert_eq!(signal.state.presented, None);
    let expected = values(41, false);
    operations.clear();
    panel
        .transaction(
            from_u32(41).unwrap(),
            COOKIE,
            None,
            |_| unreachable!(),
            |request, flags, key| {
                request.assert_layout(&[11, 12, 13], &[5, 6, 10], &FIELDS, &expected);
                operations.push((flags, key));
                Ok(())
            },
            |_| unreachable!(),
        )
        .unwrap();
    assert_eq!(
        operations,
        [
            (Flags::ALLOW_MODESET | Flags::TEST_ONLY, 0),
            (
                Flags::ALLOW_MODESET | Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT,
                COOKIE
            ),
        ]
    );
    assert!(!signal.suspendible());
    assert!(signal.flipped(|| readback(&panel, None, &expected)));
    assert!(signal.suspendible());

    signal.resume();
    assert!(!signal.flipped(|| readback(&panel, None, &values(40, false))));
    assert!(!signal.suspendible());
    assert_eq!(signal.state.presented, None);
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
    assert_eq!(signal.state.presented, None);
    assert_eq!(signal.state.failure, Some(SignalFailure::Restore));
    assert_eq!(signal.state.errno, Some(Errno::NOSPC.raw_os_error()));
}

#[test]
fn pq10_and_both_enospc_paths_submit_whole_verified_frames() {
    for failure in [None, Some(SignalFailure::Test), Some(SignalFailure::Commit)] {
        let mut mode = crate::modeset::tests::panel();
        let id = OutputId::next();
        let crtc = mode.route.crtc;
        let mut flips = Flips {
            id,
            crtc,
            counter: Counter::new("fixture", Interface::DisplayPort),
            front: 0,
            pending: None,
        };
        let flip = |frame| PageFlipEvent {
            crtc,
            frame,
            duration: Duration::from_millis(16),
        };
        let mut signal = Signal::default();
        signal
            .configure(
                SignalPolicy::Hdr,
                203,
                true,
                Some(&signal::display()),
                mode.hdr(),
            )
            .unwrap();
        let mut buffers = Buffers {
            sdr: [(DrmFourcc::Xrgb8888, 41), (DrmFourcc::Xrgb8888, 40)],
            hdr: None,
        };
        // The first composed SDR frame is already in the inherited layout.
        assert!(flips.submit(id, 1, |_| Ok(COOKIE - 1)).unwrap());
        assert!(matches!(
            flips.verified(&mut signal, COOKIE - 1, flip(1), |peak| {
                readback(&mode, peak, &values(40, false))
            }),
            Some(Event::Flipped { frame: 1, .. })
        ));

        // The same transaction builder drives activation and, when necessary,
        // restoration. Only the DRM I/O boundary is under deterministic
        // control.
        let mut next_fb = 60;
        for hdr in [true, false] {
            let encoding = if hdr { Encoding::Pq } else { Encoding::Sdr };
            let frame = if hdr { 2 } else { 3 };
            let expected = values(if hdr { 60 } else { 41 }, hdr);
            let fail = failure.filter(|_| hdr);
            assert!(signal.accepts(encoding) && signal.transition());
            let mut attempts = 0;
            let blob = Cell::new(None);
            let result = flips.submit(id, frame, |back| {
                let &(format, fb) = &*buffers.back(back, encoding, |format| {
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
                    from_u32(fb).unwrap(),
                    COOKIE,
                    signal.peak(),
                    |data| {
                        assert!(hdr);
                        blob.set(Some(*data));
                        Ok(BLOB)
                    },
                    |request, flags, cookie| {
                        request.assert_layout(&[11, 12, 13], &[5, 6, 10], &FIELDS, &expected);
                        assert_eq!(blob.get(), hdr.then(payload));
                        attempts += 1;
                        let stage = if attempts == 1 {
                            assert_eq!(
                                (flags, cookie),
                                (Flags::ALLOW_MODESET | Flags::TEST_ONLY, 0)
                            );
                            SignalFailure::Test
                        } else {
                            assert_eq!(
                                flags,
                                Flags::ALLOW_MODESET | Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT
                            );
                            assert_eq!(cookie, COOKIE);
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
                Ok(COOKIE)
            });
            assert_eq!(blob.get(), None);
            assert_eq!(
                attempts,
                if fail == Some(SignalFailure::Test) {
                    1
                } else {
                    2
                }
            );
            assert_eq!(
                submitted(&mut signal, result, false, |e| e.kind()
                    == io::ErrorKind::NotFound)
                .unwrap(),
                fail.is_none()
            );
            assert_eq!(signal.state.presented, Some(Encoding::Sdr));
            assert_eq!(signal.state.failure, failure);
            assert_eq!(
                signal.state.errno,
                failure.map(|_| Errno::NOSPC.raw_os_error())
            );
            let stale = if fail.is_some() { COOKIE } else { COOKIE - 1 };
            assert_eq!(
                flips.verified(&mut signal, stale, flip(2), |_| panic!(
                    "unsubmitted or stale flip"
                )),
                None
            );
            if fail.is_some() {
                assert!(!signal.accepts(Encoding::Pq));
                continue;
            }
            let event = flips.verified(&mut signal, COOKIE, flip(3), |peak| {
                readback(&mode, peak, &expected)
            });
            assert!(
                matches!(event, Some(Event::Flipped { frame: completed, .. }) if completed == frame)
            );
            assert_eq!(signal.state.presented, Some(encoding));
            assert_eq!(signal.state.target, encoding);
            assert_eq!(signal.state.failure, failure);
            assert_eq!(signal.state.link_bpc, None);
            assert!(!signal.transition());
            break;
        }
    }
}
