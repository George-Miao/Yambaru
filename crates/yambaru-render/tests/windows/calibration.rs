use yambaru_color::Calibration;
use yambaru_color_tests::monitor;
use yambaru_render::{Damage, DisplayCalibration, WindowScene};

use super::fill;
use crate::{Draw, Error, Frame, Output, Plan, Renderer, plan, renderer, solid, wait};

fn prepare(r: &Renderer, gamma: f64) -> DisplayCalibration {
    let profile = Calibration::from_icc(&monitor([gamma; 3])).unwrap();
    r.prepare_calibration(&profile).unwrap()
}

fn pixels(frame: &Frame) -> &[[u8; 4]] {
    frame.xrgb8888().unwrap().unwrap().as_chunks::<4>().0
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn profile_changes_repack_retained_light_without_redrawing_clients() {
    let mut r = renderer();
    let linear = prepare(&r, 1.);
    let reloaded = prepare(&r, 1.);
    let quadratic = prepare(&r, 2.);
    let gray = solid(&r, [128, 128, 128, 255]);
    let size = [4, 2];
    let original = r
        .submit_sdr(Plan {
            readback: false,
            ..plan(size, &[fill(&gray, size)])
        })
        .unwrap();
    // No draws: only the damaged patch should clear to black. All other
    // pixels must come from the original unencoded working image.
    let mut update = |frame: &Frame, calibration: Option<&DisplayCalibration>, rect| {
        let previous = frame.history().unwrap();
        r.windows(
            Plan {
                readback: false,
                ..plan(size, &[])
            },
            Output::SDR,
            0,
            WindowScene {
                calibration,
                damage: Some(Damage {
                    previous: &previous,
                    rect,
                }),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let full = [0, 0, 4, 2];
    let patch = [1, 0, 2, 1];
    let enabled = update(&original, Some(&linear), [0; 4]);
    let same = update(&enabled, Some(&reloaded), patch);
    let changed = update(&same, Some(&quadratic), [0; 4]);
    let reset = update(&changed, None, [0; 4]);
    drop((linear, reloaded, quadratic));
    wait(&reset);
    for frame in [&enabled, &changed, &reset] {
        assert_eq!(frame.repaint(), full);
    }
    assert_eq!(same.repaint(), patch);
    let [plain, enabled, same, changed, reset] =
        [&original, &enabled, &same, &changed, &reset].map(pixels);
    for i in 0..plain.len() {
        if i == 1 {
            for image in [same, changed, reset] {
                assert_eq!(image[i], [0, 0, 0, 255]);
            }
        } else {
            assert_eq!(same[i], enabled[i]);
            assert!(enabled[i][0] < changed[i][0] && changed[i][0] < plain[i][0]);
            assert_eq!(reset[i], plain[i]);
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn only_sdr_admits_the_calibration_texture_on_its_own_device() {
    let mut r = renderer();
    let other = renderer();
    let calibration = prepare(&other, 1.);
    let scene = WindowScene {
        calibration: Some(&calibration),
        ..Default::default()
    };
    let gray = solid(&r, [128, 128, 128, 255]);
    let draws = [Draw::new(&gray, [0; 2])];
    let desktop = plan([1; 2], &draws);
    assert!(matches!(
        r.windows(desktop, Output::SDR, 0, scene),
        Err(Error::ForeignTexture)
    ));
    for target in [Output::CAPTURE, Output::hdr10(203, 1000).unwrap()] {
        let expected = r.resolve(desktop, target, 0).unwrap();
        let actual = r.windows(desktop, target, 0, scene).unwrap();
        wait(&actual);
        let packed = if target == Output::CAPTURE {
            Frame::xrgb8888
        } else {
            Frame::xrgb2101010
        };
        assert_eq!(
            packed(&actual).unwrap().unwrap(),
            packed(&expected).unwrap().unwrap()
        );
    }

    // Rejecting a client draw must not consume the table's first upload.
    let local = r.prepare_calibration(calibration.profile()).unwrap();
    let scene = WindowScene {
        calibration: Some(&local),
        ..Default::default()
    };
    let foreign = solid(&other, [255; 4]);
    let bad = [Draw::new(&foreign, [0; 2])];
    assert!(matches!(
        r.windows(plan([1; 2], &bad), Output::SDR, 0, scene),
        Err(Error::ForeignTexture)
    ));
    let frame = r.windows(desktop, Output::SDR, 0, scene).unwrap();
    wait(&frame);
    assert!((54..=56).contains(&pixels(&frame)[0][0]));
}
