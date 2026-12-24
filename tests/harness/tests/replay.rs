use std::path::Path;

use yambaru_harness::{Replay, replay};

#[test]
fn replay_keeps_raw_vectors_and_matches_physical_motion_across_resolutions() {
    let trace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../traces/pad.trace");
    let run = replay(&trace).unwrap();
    assert_eq!(run, replay(&trace).unwrap());

    let motions = &run.effects;
    assert_eq!(motions[0].raw, (0.125, -0.25));
    assert!(motions[0].delta.0 > 0.0 && motions[0].delta.1 < 0.0);
    for (a, b) in motions[..3].iter().zip(&motions[5..8]) {
        assert_eq!((2.0 * a.raw.0, 2.0 * a.raw.1), b.raw);
        assert_eq!(a.delta, b.delta);
    }
    assert_eq!(motions[2].time_us, motions[3].time_us);
    assert_eq!(motions[3].delta, motions[0].delta);
    assert_eq!(motions[8].delta, motions[0].delta);
    assert_eq!(run.state.time_us, 32000);
    assert_eq!(run.state.resolution, Some(64.0));
    assert_eq!(
        run.state.position.0,
        motions.iter().map(|m| m.delta.0).sum::<f64>()
    );
    assert_eq!(
        run.state.position.1,
        motions.iter().map(|m| m.delta.1).sum::<f64>()
    );
}

#[test]
fn seed_drives_samples_but_does_not_perturb_recorded_input() {
    let run = |seed| {
        format!("seed {seed}\n0 pad 32\n0 sample 5\n1 motion -0.1 1\n2 sample 5")
            .parse::<Replay>()
            .unwrap()
    };
    let a = run(123);
    let b = run(124);
    assert_eq!(a, run(123));
    assert_ne!(a.effects[0].raw, b.effects[0].raw);
    assert_ne!(a.effects[0].raw, a.effects[2].raw);
    assert_eq!(a.effects[1].raw, (-0.1, 1.0));
    assert_eq!(a.effects[1].raw, b.effects[1].raw);
}

#[test]
fn idle_and_replacement_restart_at_rest() {
    let run: Replay = "seed 0
        0 pad 32
        0 motion 3200 0
        1000000 motion 3200 0
        2000001 motion 3200 0
        2000002 remove
        2000002 pad 32
        2000003 motion 3200 0"
        .parse()
        .unwrap();
    let effects = run.effects;
    assert_ne!(effects[1].delta, effects[0].delta);
    assert_eq!(effects[2].delta, effects[0].delta);
    assert_eq!(effects[3].delta, effects[0].delta);
}

#[test]
fn malformed_records_fail_at_the_source_line() {
    for record in [
        "seed 1",
        "7 motion 1 1",
        "8 pad 32",
        "8 recalibrate 0",
        "8 motion inf 1",
        "8 motion 1 NaN",
        "8 motion 1",
        "8 sample -1",
        "8 motion 1 2 extra",
        "8 other",
    ] {
        let trace = format!("seed 1\n# comment\n8 pad 32\n{record}\n9 motion 1 1");
        let err = trace.parse::<Replay>().unwrap_err();
        assert!(err.to_string().contains("line 4"), "{record}: {err}");
    }
    for trace in [
        "",
        "0 pad 32\n0 motion 1 1",
        "seed x\n0 pad 32\n0 motion 1 1",
        "seed 1\n0 pad 32",
        "seed 1\n0 motion 1 1",
        "seed 1\n0 pad 32\n1 remove\n2 motion 1 1",
    ] {
        assert!(trace.parse::<Replay>().is_err(), "{trace}");
    }
}
