use smithay::output::{Output, PhysicalProperties, Scale, Subpixel};
use smithay::utils::Transform;
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1::Error;
use yambaru_kms::{Encoding, SignalFailure, SignalState};

use super::surface::Configures;
use super::{Lock, NativeOutput, Phase};

fn output() -> Output {
    Output::new(
        "panel".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
        },
    )
}

#[test]
fn every_head_needs_a_new_receipt_including_hotplug_during_lock() {
    let mut lock = Lock::default();
    let desktop = lock.frame(0);
    lock.transition(Phase::Orphaned);
    assert!(!lock.complete());
    let size = (640, 480).into();
    lock.map(0, &output(), size);
    lock.map(1, &output(), size);
    let first = lock.frame(0);
    let second = lock.frame(1);
    assert!(first.covering());
    lock.presented(second, None);
    lock.presented(second, None);
    lock.presented(desktop, None);
    assert!(!lock.complete());

    // The first head's delayed flip still counts for that head only.
    lock.map(2, &output(), size);
    lock.presented(first, None);
    assert!(!lock.complete());
    lock.presented(lock.frame(2), None);
    assert!(lock.complete());
}

#[test]
fn connector_reuse_and_scale_change_retire_even_successful_old_flips() {
    let mut lock = Lock::default();
    lock.transition(Phase::Orphaned);
    let size = (640, 480).into();
    lock.map(0, &output(), size);
    let prior = lock.frame(0);
    lock.presented(prior, None);
    assert!(lock.complete());
    let replacement = output();
    lock.retain_outputs(|_, output| *output == replacement);
    assert!(!lock.complete());
    lock.map(0, &replacement, size);
    lock.presented(prior, None);
    assert!(!lock.complete());

    let unscaled = lock.frame(0);
    replacement.change_current_state(None, None, Some(Scale::Fractional(1.5)), None);
    lock.map(0, &replacement, size);
    lock.presented(unscaled, None);
    assert!(!lock.complete());
    lock.presented(lock.frame(0), None);
    lock.map(0, &replacement, size);
    assert!(lock.complete());
}

#[test]
fn parked_or_unverified_scanout_cannot_reuse_a_previous_flip() {
    let mut lock = Lock::default();
    lock.transition(Phase::Orphaned);
    lock.map(7, &output(), (640, 480).into());
    lock.presented(lock.frame(7), None);
    let mut head = NativeOutput {
        generation: 7,
        driver: "vkms",
        drm_primary: (226, 1),
        connector: "panel",
        width: 640,
        height: 480,
        refresh_mhz: 60_000,
        timing_fallback: None,
        rotation: 0,
        scale: 1.,
        signal: SignalState {
            presented: Some(Encoding::Sdr),
            settled: true,
            ..SignalState::default()
        },
        white_nits: 203,
        temperature_kelvin: 6500,
        icc_configured: false,
        direct_scanout: false,
        direct_active: false,
        direct_reason: Some(crate::DirectReason::Disabled),
        vrr_mode: crate::VrrMode::Off,
        vrr_eligible: false,
        vrr: yambaru_kms::VrrState::default(),
        presented_frame: Some(3),
        fps: None,
        last_frame_us: None,
        workspace: None,
    };
    assert!(lock.scanouts([head].into_iter()));
    assert!(!lock.scanouts([head, head].into_iter()));
    // The first SDR flip is not the end of HDR activation. Nor is a
    // retained SDR frame proof that a failed transition has rolled back.
    head.signal.policy = yambaru_kms::SignalPolicy::Auto;
    head.signal.target = Encoding::Pq;
    head.signal.settled = false;
    assert!(!lock.scanouts([head].into_iter()));
    head.signal.presented = Some(Encoding::Pq);
    head.signal.settled = true;
    assert!(lock.scanouts([head].into_iter()));
    head.signal.target = Encoding::Sdr;
    head.signal.presented = Some(Encoding::Sdr);
    head.signal.settled = false;
    head.signal.failure = Some(SignalFailure::Test);
    assert!(!lock.scanouts([head].into_iter()));
    head.signal.failure = Some(SignalFailure::Restore);
    assert!(!lock.scanouts([head].into_iter()));
    head.signal.failure = Some(SignalFailure::Verification);
    head.signal.presented = None;
    assert!(!lock.scanouts([head].into_iter()));
    // A verified SDR restoration may retain the HDR failure diagnostic.
    head.signal.presented = Some(Encoding::Sdr);
    head.signal.settled = true;
    assert!(lock.scanouts([head].into_iter()));
    head.generation += 1;
    assert!(!lock.scanouts([head].into_iter()));
}

#[test]
fn a_relock_during_desktop_redraw_cannot_publish_the_pending_desktop() {
    let mut lock = Lock::default();
    lock.transition(Phase::Orphaned);
    lock.map(0, &output(), (640, 480).into());
    let interval = lock.interval().unwrap();
    let cover = lock.frame(0);
    lock.presented(cover, None);
    assert!(lock.complete());
    lock.transition(Phase::Restoring);
    assert_eq!(lock.interval(), None);
    let desktop = lock.frame(0);
    assert!(!desktop.covering());
    lock.presented(cover, None);
    assert!(!lock.complete());
    lock.transition(Phase::Orphaned);
    assert_ne!(lock.interval().unwrap(), interval);
    lock.presented(desktop, None);
    lock.presented(cover, None);
    assert!(lock.covering());
    assert!(!lock.complete());
    lock.presented(lock.frame(0), None);
    assert!(lock.complete());
}

#[test]
fn ack_consumes_only_sent_serials_in_send_order_across_wraparound() {
    let mut configures = Configures::default();
    let small = (320, 240).into();
    let large = (640, 480).into();
    configures.send(u32::MAX, small);
    configures.send(2, large);
    configures.send(7, small);
    assert_eq!(configures.ack(1), Err(Error::InvalidSerial));
    configures.ack(2).unwrap();
    assert_eq!(configures.ack(u32::MAX), Err(Error::InvalidSerial));
    assert_eq!(configures.ack(2), Err(Error::InvalidSerial));
    configures.ack(7).unwrap();
    configures
        .commit(Some((320, 240).into()), 1, Transform::Normal, None)
        .unwrap();
    assert_eq!(configures.ack(7), Err(Error::InvalidSerial));
}

#[test]
fn commits_use_last_ack_and_exact_surface_local_dimensions() {
    let mut configures = Configures::default();
    let size = (640, 480).into();
    let rotated = Some((960, 1280).into());
    configures.send(9, size);
    assert_eq!(
        configures.commit(rotated, 2, Transform::_90, None),
        Err(Error::CommitBeforeFirstAck)
    );
    configures.ack(9).unwrap();
    assert_eq!(
        configures.commit(None, 1, Transform::Normal, None),
        Err(Error::NullBuffer)
    );
    configures.commit(rotated, 2, Transform::_90, None).unwrap();
    assert_eq!(
        configures.commit(rotated, 2, Transform::Normal, None),
        Err(Error::DimensionsMismatch)
    );
    assert_eq!(
        configures.commit(Some((1281, 960).into()), 2, Transform::Normal, None),
        Err(Error::DimensionsMismatch)
    );
    configures.send(10, (320, 240).into());
    configures
        .commit(rotated, 2, Transform::Normal, Some(size))
        .unwrap();
    configures.ack(10).unwrap();
    assert_eq!(
        configures.commit(rotated, 2, Transform::Normal, Some(size)),
        Err(Error::DimensionsMismatch)
    );
    configures.commit(rotated, 4, Transform::_90, None).unwrap();
}
