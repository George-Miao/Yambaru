use std::cell::{Cell, RefCell};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;
use yambaru_ipc::native::{
    Acceleration, Backend, DirectReason, DirectScanout, Encoding, Format, Gesture, GestureKind,
    GestureRoute, GestureState, GrabOwner, Keyboard, LayoutMemory, Lock, MAX_MICE, MAX_OUTPUTS,
    MAX_PADS, MirroredFrame, Mouse, Output, Pad, PlacementEffect, PlacementOutput,
    PlacementWorkspace, Report, ResolutionSource, Seat, Setting, Signal, SignalFailure,
    SignalPolicy, Switches, TimingFallback, Vrr, VrrPolicy, VrrReason, Workspace, WorkspaceMode,
};
use yambaru_ipc::{Client, Command, Failure, Outcome, Reply, Request, Server};

async fn query(path: &Path, command: Command, revision: u64) -> Reply {
    let mut request = Request::new(1, command);
    request.expected_revision = Some(revision);
    let mut client = Client::send(path, request).await.unwrap();
    client.next().await.unwrap().unwrap()
}

fn pad(id: u64) -> Pad {
    Pad {
        id,
        name: "Internal Touchpad".into(),
        drag_requested: true,
        native_drag: true,
        tap_requested: true,
        tap: true,
        tap_drag: false,
        drag_lock: false,
        acceleration: Acceleration::Yambaru,
        speed: 0.1,
        resolution_x: Some(42),
        resolution_source: ResolutionSource::Device,
        fallback_reason: None,
        disable_while_typing: None,
        natural_scroll: None,
        left_handed: None,
    }
}

fn mouse(id: u64) -> Mouse {
    Mouse {
        id,
        name: "External mouse".into(),
        natural_scroll: Setting {
            requested: Some(true),
            effective: Some(true),
        },
        left_handed: Setting {
            requested: None,
            effective: Some(false),
        },
    }
}

const SDR: Signal = Signal {
    requested: SignalPolicy::Sdr,
    target: Encoding::Sdr,
    presented: None,
    settled: None,
    format: None,
    sdr_white_nits: 203,
    peak_nits: None,
    link_bpc: None,
    fallback_reason: None,
    errno: None,
};

const PRESENTED_SDR: Signal = Signal {
    presented: Some(Encoding::Sdr),
    settled: Some(true),
    format: Some(Format::Xr24),
    ..SDR
};

fn output(generation: u64) -> Output {
    Output {
        generation,
        driver: "vkms".into(),
        drm_primary: None,
        drm_render: None,
        cross_device: false,
        connector: "Virtual-1".into(),
        mirror_of: None,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        timing_fallback: None,
        rotation: 0,
        scale: 1.0,
        temperature_kelvin: None,
        icc_configured: None,
        vrr: None,
        direct_scanout: None,
        signal: SDR,
        presented_frame: None,
        mirrored_frame: None,
        fps: None,
        last_frame_us: None,
        timing: None,
        backend: None,
        workspace: None,
    }
}

fn mirror() -> Output {
    Output {
        connector: "Virtual-2".into(),
        mirror_of: Some("Virtual-1".into()),
        signal: PRESENTED_SDR,
        presented_frame: Some(12),
        mirrored_frame: Some(MirroredFrame {
            generation: 1,
            frame: 7,
        }),
        ..output(2)
    }
}

#[test]
fn older_direct_scanout_samples_do_not_imply_async_presentation() {
    let state: DirectScanout = serde_json::from_value(serde_json::json!({
        "requested": true, "active": true, "reason": null
    }))
    .unwrap();
    assert!(state.requested && state.active);
    assert!(!state.allow_tearing && !state.async_active);
}

#[test]
fn explicit_queries_sample_local_state_without_publishing_motion_revisions() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let state = RefCell::new(Report {
            active: true,
            lock: None,
            outputs: vec![output(1)],
            pads: vec![pad(5)],
            seat: Seat::default(),
            keyboard: None,
            switches: None,
            mice: None,
        });
        let samples = Cell::new(0);
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || {
            samples.set(samples.get() + 1);
            state.borrow().clone()
        });
        let check = async {
            let mut events = Client::send(&path, Request::new(2, Command::Subscribe))
                .await
                .unwrap();
            let initial = events.next().await.unwrap().unwrap();
            assert_eq!(initial.result, Outcome::Snapshot(handle.snapshot()));
            assert!(initial.native.is_none());
            let before = query(&path, Command::Snapshot, 0).await;
            assert_eq!(before.native.as_deref(), Some(&*state.borrow()));
            // A pre-extension v1 sample passed through both the server and
            // client. Missing reports must stay missing, not become "off".
            let mut legacy = serde_json::to_value(&before.native).unwrap();
            for key in [
                "drm_primary",
                "drm_render",
                "mirror_of",
                "mirrored_frame",
                "timing_fallback",
                "temperature_kelvin",
                "icc_configured",
                "vrr",
                "direct_scanout",
                "fps",
                "last_frame_us",
                "timing",
                "backend",
            ] {
                assert!(legacy["outputs"][0].get(key).is_none());
            }
            let head = legacy["outputs"][0].as_object_mut().unwrap();
            head.remove("rotation");
            head.remove("cross_device");
            let original: Report = serde_json::from_value(legacy.clone()).unwrap();
            assert_eq!(original.outputs[0].drm_primary, None);
            assert_eq!(original.outputs[0].drm_render, None);
            assert!(!original.outputs[0].cross_device);
            assert_eq!(original.outputs[0].mirror_of, None);
            assert_eq!(original.outputs[0].mirrored_frame, None);
            assert_eq!(original.outputs[0].rotation, 0);
            assert_eq!(original.outputs[0].temperature_kelvin, None);
            assert_eq!(original.outputs[0].icc_configured,None);
            assert_eq!(original.outputs[0].vrr, None);
            assert_eq!(original.outputs[0].direct_scanout, None);
            assert_eq!(original.outputs[0].signal.settled, None);
            for key in ["initial_placement", "grab_owner", "last_gesture"] {
                assert!(legacy["seat"].get(key).is_none());
            }
            for key in ["lock", "keyboard", "switches", "mice"] {
                assert!(legacy.get(key).is_none());
            }
            for key in ["disable_while_typing", "natural_scroll", "left_handed"] {
                assert!(legacy["pads"][0].get(key).is_none());
            }
            {
                let mut current = state.borrow_mut();
                current.outputs[0].drm_primary = Some((226, 3));
                current.outputs[0].presented_frame = Some(8);
                current.outputs[0].fps = Some(48);
                current.outputs[0].last_frame_us = Some(16_667);
                current.outputs[0].timing = Some(yambaru_ipc::native::FrameTiming {
                    flip_intervals_us: vec![25_000, 16_667],
                    gbm: false,
                    gpu_us: None,
                    readback_us: None,
                    scanout_copy_us: None,
                });
                current.outputs[0].backend = Some(Backend::Pixman);
                current.outputs[0].rotation = 90;
                current.outputs[0].temperature_kelvin = Some(3850);
                current.outputs[0].icc_configured=Some(true);
                current.outputs[0].vrr = Some(Vrr {
                    requested: VrrPolicy::Fullscreen,
                    capable: true,
                    active: false,
                    pending: false,
                    inactive_reason: Some(VrrReason::NoFullscreen),
                });
                current.outputs[0].direct_scanout = Some(DirectScanout {
                    requested: true,
                    allow_tearing: false,
                    active: false,
                    async_active: false,
                    reason: Some(DirectReason::Software),
                });
                current.outputs[0].signal = PRESENTED_SDR;
                current.outputs.push(mirror());
                current.keyboard = Some(Keyboard {
                    group: 1,
                    layout: "German".into(),
                    memory: LayoutMemory::Global,
                    repeat_delay_ms: 1,
                    repeat_rate_hz: 0,
                    sources: None,
                    vt_keys: None,
                    settled: None,
                });
                current.switches = Some(Switches {
                    lid_closed: None,
                    tablet_mode: Some(false),
                });
                current.mice = Some(vec![mouse(9)]);
                current.pads[0].disable_while_typing = Some(Setting {
                    requested: None,
                    effective: Some(true),
                });
                current.seat = Seat {
                    pointer: [145.5, 260.25],
                    focus: Some(27),
                    initial_placement: Some(PlacementEffect {
                        output: PlacementOutput::Unavailable,
                        workspace: PlacementWorkspace::ReusedEmpty,
                        floating: true,
                    }),
                    motions: 3,
                    pad_motions: 2,
                    gain_applications: 2,
                    presses: 1,
                    buttons_down: 1,
                    grabbed: true,
                    grab_owner: Some(GrabOwner::DataDevice),
                    drag: true,
                    last_gesture: Some(Gesture {
                        kind: GestureKind::Pinch,
                        fingers: 2,
                        route: GestureRoute::Client,
                        state: GestureState::Ended,
                    }),
                    last_press_us: Some(1_234_567),
                    first_motion_after_press_us: Some(1_234_567),
                    ..Seat::default()
                };
            }
            let during = query(&path, Command::Snapshot, 0).await;
            assert_eq!(during.native.as_deref(), Some(&*state.borrow()));
            assert_eq!(before.native.unwrap().outputs[0].presented_frame, None);
            assert_eq!(before.result, during.result);
            let legacy = serde_json::to_value(&during.native).unwrap();
            assert_eq!(legacy["outputs"][0]["drm_primary"], serde_json::json!([226, 3]));
            assert!(legacy["outputs"][0].get("drm_render").is_none());
            assert_eq!(legacy["outputs"][0]["cross_device"], false);
            // The source advanced to frame 8 before the sink caught up.
            let sink = &legacy["outputs"][1];
            assert_eq!(sink["mirror_of"], "Virtual-1");
            assert_eq!(sink["presented_frame"], 12);
            assert_eq!(sink["mirrored_frame"], serde_json::json!({"generation": 1, "frame": 7}));
            for malformed in [
                serde_json::json!({"frame": 7}),
                serde_json::json!({"generation": 1}),
                serde_json::json!({"generation": 1, "frame": -1}),
            ] {
                let mut invalid = sink.clone();
                invalid["mirrored_frame"] = malformed;
                assert!(serde_json::from_value::<Output>(invalid).is_err());
            }
            assert_eq!(legacy["outputs"][0]["vrr"]["inactive_reason"], "no-fullscreen");
            assert_eq!(
                legacy["outputs"][0]["direct_scanout"],
                serde_json::json!({
                    "requested": true,
                    "allow_tearing": false,
                    "active": false,
                    "async_active": false,
                    "reason": "software"
                })
            );
            assert_eq!(legacy["seat"]["grab_owner"], "data_device");
            assert_eq!(
                legacy["seat"]["last_gesture"],
                serde_json::json!({"kind": "pinch", "fingers": 2, "route": "client", "state": "ended"})
            );
            assert_eq!(
                legacy["seat"]["initial_placement"],
                serde_json::json!({
                    "output": "unavailable",
                    "workspace": "reused_empty",
                    "floating": true,
                })
            );
            assert!(legacy["keyboard"].get("sources").is_none());
            assert!(legacy["keyboard"].get("vt_keys").is_none());
            assert!(legacy["keyboard"].get("settled").is_none());
            {
                let mut current = state.borrow_mut();
                let keyboard = current.keyboard.as_mut().unwrap();
                keyboard.sources = Some(2);
                keyboard.vt_keys = Some(0x801);
                keyboard.settled = Some(false);
            }
            let pending = query(&path, Command::Snapshot, 0).await;
            assert_eq!(pending.result, during.result);
            assert_eq!(pending.native.as_deref(), Some(&*state.borrow()));

            let original = state.borrow().clone();
            for (lock, name) in [(Lock::Covering, "covering"), (Lock::Ready, "ready")] {
                let mut report = original.clone();
                report.outputs[0].workspace = Some(Workspace {
                    slot: 7,
                    generation: 3,
                    switches: 5,
                    mode: WorkspaceMode::Overview,
                    offset: 0,
                    overview_number: Some(3),
                });
                report.seat.keys_down = 2;
                for requested in [true, false] {
                    let generation = report.outputs.len() as u64 + 1;
                    report.outputs.push(Output {
                        connector: format!("Virtual-{generation}"),
                        backend: Some(Backend::Vulkan),
                        signal: PRESENTED_SDR,
                        presented_frame: Some(9),
                        direct_scanout: Some(DirectScanout {
                            requested,
                            allow_tearing: requested,
                            active: true,
                            async_active: true,
                            reason: Some(DirectReason::Private),
                        }),
                        ..output(generation)
                    });
                }
                report.redact(lock);
                state.replace(report);
                let reply = query(&path, Command::Snapshot, 0).await;
                let json = serde_json::to_value(reply.native).unwrap();
                assert_eq!(json["lock"], name);
                assert!(json.get("keyboard").is_none());
                assert_eq!(json["seat"], serde_json::to_value(Seat::default()).unwrap());
                assert_eq!(json["outputs"][0]["connector"], "Virtual-1");
                assert_eq!(json["outputs"][0]["drm_primary"], serde_json::json!([226, 3]));
                assert!(json["outputs"][0]["presented_frame"].is_null());
                assert!(json["outputs"][0].get("fps").is_none());
                assert!(json["outputs"][0].get("last_frame_us").is_none());
                assert!(json["outputs"][0].get("timing").is_none());
                assert_eq!(json["outputs"][0]["backend"], "pixman");
                assert!(json["outputs"][0].get("workspace").is_none());
                assert_eq!(json["outputs"][1]["mirror_of"], "Virtual-1");
                assert!(json["outputs"][1]["presented_frame"].is_null());
                assert!(json["outputs"][1].get("mirrored_frame").is_none());
                for index in [0, 2] {
                    assert_eq!(
                        json["outputs"][index]["direct_scanout"],
                        serde_json::json!({
                            "requested": true,
                            "allow_tearing": index == 2,
                            "active": false,
                            "async_active": false,
                            "reason": "locked"
                        })
                    );
                }
                assert_eq!(
                    json["outputs"][3]["direct_scanout"],
                    serde_json::json!({
                        "requested": false,
                        "allow_tearing": false,
                        "active": false,
                        "async_active": false,
                        "reason": "disabled"
                    })
                );
                assert_eq!(reply.result, pending.result);
                let subscription = query(&path, Command::Subscribe, 0).await;
                assert_eq!(subscription.result, pending.result);
                assert!(subscription.native.is_none());
            }
            state.replace(original);
            {
                let mut current = state.borrow_mut();
                current.active = false;
                current.outputs.clear();
                current.seat.initial_placement = None;
                let keyboard = current.keyboard.as_mut().unwrap();
                keyboard.sources = Some(0);
                keyboard.vt_keys = Some(0);
                keyboard.settled = Some(true);
                current.pads.clear();
                current.mice = Some(Vec::new());
                current.switches = Some(Switches {
                    lid_closed: None,
                    tablet_mode: None,
                });
                current.seat.buttons_down = 0;
                current.seat.grabbed = false;
                current.seat.grab_owner = None;
                current.seat.last_gesture = None;
                current.seat.drag = false;
                current.seat.releases += 1;
            }
            let suspended = query(&path, Command::Snapshot, 0).await;
            assert_eq!(suspended.result, pending.result);
            let prior = pending.native.unwrap().keyboard.unwrap();
            assert_eq!(
                (prior.sources, prior.vt_keys, prior.settled),
                (Some(2), Some(0x801), Some(false))
            );
            assert_eq!(suspended.native.as_deref(), Some(&*state.borrow()));
            assert!(suspended.native.unwrap().outputs.is_empty());
            {
                let mut current = state.borrow_mut();
                current.active = true;
                let keyboard = current.keyboard.as_mut().unwrap();
                keyboard.sources = Some(1);
                keyboard.vt_keys = Some(0x004);
                current.outputs.push(output(2));
                current.seat.initial_placement = Some(PlacementEffect {
                    output: PlacementOutput::Matched,
                    workspace: PlacementWorkspace::New,
                    floating: false,
                });
                current.pads.push(Pad {
                    acceleration: Acceleration::Libinput,
                    resolution_x: None,
                    resolution_source: ResolutionSource::Unavailable,
                    fallback_reason: Some("missing X axis".into()),
                    ..pad(6)
                });
            }
            let resumed = query(&path, Command::Snapshot, 0).await;
            assert_eq!(resumed.native.as_deref(), Some(&*state.borrow()));
            assert_eq!(resumed.native.unwrap().outputs, [output(2)]);
            let applied = query(&path, Command::TestAction, 0).await;
            assert!(applied.native.is_none());
            let Outcome::Applied(change) = applied.result else {
                panic!("expected an action receipt")
            };
            assert_eq!(change.state.revision, 1);
            let event = events.next().await.unwrap().unwrap();
            assert_eq!(event.result, Outcome::Delta(change));
            assert!(event.native.is_none());
            let stale = query(&path, Command::Snapshot, 0).await;
            assert_eq!(
                stale.result,
                Outcome::Error {
                    error: Failure::StaleRevision
                }
            );
            assert!(stale.native.is_none());
            assert_eq!(samples.get(), 7);
            // Reject oversized provider data before serialization. A failure
            // must still settle the request and leave room for the next one.
            state.borrow_mut().pads = (0..=MAX_PADS as u64).map(pad).collect();
            let oversized = query(&path, Command::Snapshot, 1).await;
            assert_eq!(
                oversized.result,
                Outcome::Error {
                    error: Failure::Exhausted
                }
            );
            assert!(oversized.native.is_none());
            state.borrow_mut().pads.clear();
            let after = query(&path, Command::Snapshot, 1).await;
            assert_eq!(after.native.as_deref(), Some(&*state.borrow()));
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(handle.stats().admitted, handle.stats().settled);
    });
}

#[test]
fn invalid_input_reports_are_rejected_without_truncating_the_next_sample() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let keyboard = |group, layout: &str, repeat_delay_ms, repeat_rate_hz| Keyboard {
            group,
            layout: layout.into(),
            memory: LayoutMemory::PerWindow,
            repeat_delay_ms,
            repeat_rate_hz,
            sources: None,
            vt_keys: None,
            settled: None,
        };
        let mut mice: Vec<_> = (0..MAX_MICE as u64).map(mouse).collect();
        mice[0].name = "é".repeat(128);
        let state = RefCell::new(Report {
            active: true,
            lock: None,
            outputs: Vec::new(),
            pads: (0..MAX_PADS as u64).map(pad).collect(),
            seat: Seat::default(),
            keyboard: None,
            switches: None,
            mice: Some(mice),
        });
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || state.borrow().clone());
        let rejected = || async {
            let reply = query(&path, Command::Snapshot, 0).await;
            assert_eq!(
                reply.result,
                Outcome::Error {
                    error: Failure::Exhausted
                }
            );
            assert!(reply.native.is_none());
        };
        let check = async {
            rejected().await;
            {
                let mut current = state.borrow_mut();
                let mice = current.mice.as_mut().unwrap();
                mice[0].name = "M".repeat(255);
                mice.push(mouse(MAX_MICE as u64));
            }
            rejected().await;
            state.borrow_mut().mice.as_mut().unwrap().pop();
            for invalid in [
                keyboard(4, "German", 400, 25),
                keyboard(0, "", 400, 25),
                keyboard(0, &"é".repeat(128), 400, 25),
                keyboard(0, "German", 0, 25),
                keyboard(0, "German", 5001, 25),
                keyboard(0, "German", 400, 101),
                Keyboard {
                    sources: Some(1),
                    vt_keys: Some(1 << 12),
                    ..keyboard(0, "German", 400, 25)
                },
                Keyboard {
                    sources: Some(0),
                    vt_keys: Some(1),
                    ..keyboard(0, "German", 400, 25)
                },
            ] {
                state.borrow_mut().keyboard = Some(invalid);
                rejected().await;
            }
            state.borrow_mut().keyboard = Some(keyboard(3, &"日".repeat(85), 5000, 100));
            state.borrow_mut().lock = Some(Lock::Ready);
            state.borrow_mut().outputs.push(output(1));
            for (active, async_active, reason) in [
                (true, false, DirectReason::Locked),
                (false, true, DirectReason::Locked),
                (false, false, DirectReason::Private),
            ] {
                state.borrow_mut().outputs[0].direct_scanout = Some(DirectScanout {
                    requested: true,
                    allow_tearing: true,
                    active,
                    async_active,
                    reason: Some(reason),
                });
                rejected().await;
            }
            state.borrow_mut().outputs[0] = Output {
                fps: Some(60),
                last_frame_us: Some(16_667),
                ..output(1)
            };
            rejected().await;
            state.borrow_mut().lock = None;
            state.borrow_mut().active = false;
            rejected().await;
            state.borrow_mut().active = true;
            let full = query(&path, Command::Snapshot, 0).await;
            assert_eq!(full.native.as_deref(), Some(&*state.borrow()));

            for intervals in [vec![], vec![1], vec![16_667; 32]] {
                state.borrow_mut().outputs[0].timing = Some(yambaru_ipc::native::FrameTiming {
                    flip_intervals_us: intervals,
                    gbm: false,
                    gpu_us: None,
                    readback_us: None,
                    scanout_copy_us: None,
                });
                rejected().await;
            }

            // An async flip requires an observable, completed direct frame.
            for (session_active, active, presented_frame) in [
                (false, true, Some(7)),
                (true, false, Some(7)),
                (true, true, None),
                (true, true, Some(0)),
            ] {
                state.borrow_mut().active = session_active;
                state.borrow_mut().outputs[0] = Output {
                    direct_scanout: Some(DirectScanout {
                        requested: true,
                        allow_tearing: true,
                        active,
                        async_active: true,
                        reason: None,
                    }),
                    presented_frame,
                    ..output(1)
                };
                rejected().await;
            }

            // A disconnected or ambiguous controller can only drive a blank
            // sink. A newly attached generation cannot inherit its receipt.
            state.borrow_mut().outputs = vec![mirror()];
            rejected().await;
            state.borrow_mut().outputs[0].mirrored_frame = None;
            let blank = query(&path, Command::Snapshot, 0).await;
            assert_eq!(blank.native.as_deref(), Some(&*state.borrow()));
            for name in [String::new(), "Virtual-2".into(), "é".repeat(128)] {
                state.borrow_mut().outputs[0].mirror_of = Some(name);
                rejected().await;
            }
            let source = |generation, presented_frame| Output {
                signal: PRESENTED_SDR,
                presented_frame,
                ..output(generation)
            };
            state.borrow_mut().outputs = vec![mirror(), source(1, Some(7)), source(3, Some(8))];
            rejected().await;
            state.borrow_mut().outputs.pop();
            for invalid in [source(3, Some(8)), source(1, None), source(1, Some(6))] {
                state.borrow_mut().outputs[1] = invalid;
                rejected().await;
            }
            state.borrow_mut().outputs[1] = source(1, Some(7));
            for invalid in [
                Output {
                    mirror_of: None,
                    ..mirror()
                },
                Output {
                    presented_frame: None,
                    ..mirror()
                },
                Output {
                    workspace: Some(Workspace {
                        slot: 1,
                        generation: 1,
                        switches: 0,
                        mode: WorkspaceMode::Idle,
                        offset: 0,
                        overview_number: None,
                    }),
                    ..mirror()
                },
                Output {
                    direct_scanout: Some(DirectScanout {
                        requested: true,
                        allow_tearing: false,
                        active: true,
                        async_active: false,
                        reason: None,
                    }),
                    ..mirror()
                },
            ] {
                state.borrow_mut().outputs[0] = invalid;
                rejected().await;
            }
            state.borrow_mut().outputs[0] = mirror();
            state.borrow_mut().lock = Some(Lock::Covering);
            rejected().await;
            state.borrow_mut().lock = None;
            state.borrow_mut().active = false;
            rejected().await;
            state.borrow_mut().active = true;
            let synced = query(&path, Command::Snapshot, 0).await;
            assert_eq!(synced.native.as_deref(), Some(&*state.borrow()));
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(handle.stats().admitted, handle.stats().settled);
    });
}

#[test]
fn snapshots_require_consistent_render_devices_and_synchronized_copies() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let blocked = DirectScanout {
            requested: true,
            allow_tearing: true,
            active: false,
            async_active: false,
            reason: None,
        };
        let copied = Output {
            drm_primary: Some((226, 1)),
            drm_render: Some((226, 129)),
            cross_device: true,
            backend: Some(Backend::Vulkan),
            direct_scanout: Some(blocked),
            presented_frame: Some(7),
            signal: PRESENTED_SDR,
            ..output(1)
        };
        let state = RefCell::new(Report {
            active: true,
            lock: None,
            outputs: vec![copied.clone()],
            pads: Vec::new(),
            seat: Seat::default(),
            keyboard: None,
            switches: None,
            mice: None,
        });
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || state.borrow().clone());
        let rejected = || async {
            let reply = query(&path, Command::Snapshot, 0).await;
            assert_eq!(
                reply.result,
                Outcome::Error {
                    error: Failure::Exhausted
                }
            );
            assert!(reply.native.is_none());
        };
        let check = async {
            for invalid in [
                Output {
                    drm_primary: None,
                    ..copied.clone()
                },
                Output {
                    drm_primary: copied.drm_render,
                    ..copied.clone()
                },
                Output {
                    drm_render: None,
                    ..copied.clone()
                },
                Output {
                    drm_render: Some((1, 129)),
                    ..copied.clone()
                },
                Output {
                    drm_render: Some((226, 127)),
                    ..copied.clone()
                },
                Output {
                    drm_render: Some((226, 192)),
                    ..copied.clone()
                },
                Output {
                    backend: Some(Backend::Pixman),
                    ..copied.clone()
                },
            ] {
                state.borrow_mut().outputs[0] = invalid;
                rejected().await;
            }
            state.borrow_mut().outputs[0] = copied.clone();
            for invalid in [
                DirectScanout {
                    active: true,
                    ..blocked
                },
                DirectScanout {
                    active: true,
                    async_active: true,
                    ..blocked
                },
                DirectScanout {
                    requested: false,
                    ..blocked
                },
                DirectScanout {
                    reason: Some(DirectReason::NoBuffer),
                    ..blocked
                },
            ] {
                state.borrow_mut().outputs[0].direct_scanout = Some(invalid);
                rejected().await;
            }
            state.borrow_mut().outputs[0] = copied.clone();
            state.borrow_mut().outputs.push(Output {
                generation: 2,
                connector: "Virtual-2".into(),
                drm_render: Some((226, 130)),
                ..copied
            });
            rejected().await;
            state.borrow_mut().outputs[1].drm_render = Some((226, 129));
            let both = query(&path, Command::Snapshot, 0).await;
            assert_eq!(both.native.as_deref(), Some(&*state.borrow()));

            state.borrow_mut().lock = Some(Lock::Ready);
            rejected().await;
            state.borrow_mut().redact(Lock::Ready);
            let locked = query(&path, Command::Snapshot, 0).await.native.unwrap();
            for head in locked.outputs {
                assert_eq!(head.drm_render, Some((226, 129)));
                assert!(head.cross_device);
                assert_eq!(head.presented_frame, None);
                assert_eq!(
                    head.direct_scanout.unwrap().reason,
                    Some(DirectReason::Locked)
                );
            }
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
    });
}

#[test]
fn full_native_report_with_direct_scanout_and_escaped_names_fits_one_frame() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        // Each NUL costs six bytes on the wire. Fill every bounded string
        // and device list in the same reply, including optional metadata.
        let name = "\0".repeat(255);
        let setting = Setting {
            requested: Some(false),
            effective: Some(false),
        };
        let report = Report {
            active: true,
            lock: None,
            outputs: (0..MAX_OUTPUTS)
                .map(|i| Output {
                    generation: u64::MAX - i as u64,
                    driver: name.clone(),
                    drm_primary: Some((226, 1_048_575)),
                    drm_render: Some((226, 191)),
                    cross_device: false,
                    // Keep one unambiguous source and use equally expensive
                    // escaped bytes for the other connectors.
                    connector: if i == 0 {
                        name.clone()
                    } else {
                        "\x01".repeat(255)
                    },
                    mirror_of: (i != 0).then(|| name.clone()),
                    width: i32::MAX,
                    height: i32::MAX,
                    refresh_mhz: u32::MAX,
                    timing_fallback: Some(TimingFallback::Presentation),
                    rotation: 270,
                    scale: 3.0,
                    temperature_kelvin: Some(10_000),
                    icc_configured: Some(false),
                    vrr: Some(Vrr {
                        requested: VrrPolicy::Fullscreen,
                        capable: true,
                        active: false,
                        pending: false,
                        inactive_reason: Some(VrrReason::Verification),
                    }),
                    direct_scanout: Some(DirectScanout {
                        requested: true,
                        allow_tearing: false,
                        active: false,
                        async_active: false,
                        reason: Some(DirectReason::NotFullscreen),
                    }),
                    signal: Signal {
                        requested: SignalPolicy::Auto,
                        peak_nits: Some(u16::MAX),
                        link_bpc: Some(u8::MAX),
                        fallback_reason: Some(SignalFailure::Verification),
                        errno: Some(i32::MIN),
                        ..PRESENTED_SDR
                    },
                    presented_frame: Some(u64::MAX),
                    mirrored_frame: (i != 0).then_some(MirroredFrame {
                        generation: u64::MAX,
                        frame: u64::MAX,
                    }),
                    fps: Some(u32::MAX),
                    last_frame_us: Some(u32::MAX),
                    timing: Some(yambaru_ipc::native::FrameTiming {
                        flip_intervals_us: vec![u32::MAX; 31],
                        gbm: false,
                        gpu_us: Some(u32::MAX),
                        readback_us: Some(u32::MAX),
                        scanout_copy_us: Some(u32::MAX),
                    }),
                    backend: Some(Backend::Vulkan),
                    workspace: (i == 0).then_some(Workspace {
                        slot: u32::MAX,
                        generation: u32::MAX,
                        switches: u64::MAX,
                        mode: WorkspaceMode::Overview,
                        offset: i32::MIN,
                        overview_number: Some(u32::MAX),
                    }),
                })
                .collect(),
            pads: (0..MAX_PADS)
                .map(|i| Pad {
                    name: name.clone(),
                    fallback_reason: Some(name.clone()),
                    resolution_x: Some(u32::MAX),
                    disable_while_typing: Some(setting),
                    natural_scroll: Some(setting),
                    left_handed: Some(setting),
                    ..pad(u64::MAX - i as u64)
                })
                .collect(),
            mice: Some(
                (0..MAX_MICE)
                    .map(|i| Mouse {
                        id: u64::MAX - i as u64,
                        name: name.clone(),
                        natural_scroll: setting,
                        left_handed: setting,
                    })
                    .collect(),
            ),
            keyboard: Some(Keyboard {
                layout: name,
                group: 3,
                memory: LayoutMemory::PerWindow,
                repeat_delay_ms: 5000,
                repeat_rate_hz: 100,
                sources: Some(usize::MAX),
                vt_keys: Some(0xfff),
                settled: Some(false),
            }),
            switches: Some(Switches {
                lid_closed: Some(false),
                tablet_mode: Some(false),
            }),
            seat: Seat {
                pointer: [123_456.5, -123_456.5],
                focus: Some(u64::MAX),
                initial_placement: Some(PlacementEffect {
                    output: PlacementOutput::Unavailable,
                    workspace: PlacementWorkspace::ReusedEmpty,
                    floating: false,
                }),
                buttons_down: usize::MAX,
                keys_down: usize::MAX,
                grabbed: true,
                grab_owner: Some(GrabOwner::DataDevice),
                drag: true,
                motions: u64::MAX,
                pad_motions: u64::MAX,
                gain_applications: u64::MAX,
                presses: u64::MAX,
                releases: u64::MAX,
                swipes_3: u64::MAX,
                swipes_4: u64::MAX,
                last_gesture: Some(Gesture {
                    kind: GestureKind::Swipe,
                    fingers: u32::MAX,
                    route: GestureRoute::Navigation,
                    state: GestureState::Cancelled,
                }),
                last_press_us: Some(u64::MAX),
                first_motion_after_press_us: Some(u64::MAX),
            },
        };
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || report.clone());
        let check = async {
            let mut client = Client::send(&path, Request::new(u64::MAX, Command::Snapshot))
                .await
                .unwrap();
            let reply = client.next().await.unwrap().unwrap();
            assert_eq!(reply.native.as_deref(), Some(&report));
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
    });
}

#[test]
fn snapshots_keep_independent_flip_histories_and_reject_partial_head_lists() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let heads = RefCell::new(vec![
            Output {
                connector: "Virtual-2".into(),
                signal: PRESENTED_SDR,
                direct_scanout: Some(DirectScanout {
                    requested: true,
                    allow_tearing: true,
                    active: true,
                    async_active: true,
                    reason: None,
                }),
                presented_frame: Some(13),
                ..output(1)
            },
            Output {
                signal: Signal {
                    requested: SignalPolicy::Auto,
                    target: Encoding::Pq,
                    presented: Some(Encoding::Pq),
                    settled: Some(true),
                    format: Some(Format::Xr30),
                    peak_nits: Some(1000),
                    sdr_white_nits: 230,
                    ..SDR
                },
                presented_frame: Some(7),
                workspace: Some(Workspace {
                    slot: 5,
                    generation: 3,
                    switches: 4_294_967_296,
                    mode: WorkspaceMode::Switch,
                    offset: -103,
                    overview_number: None,
                }),
                ..output(2)
            },
        ]);
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || Report {
            active: true,
            lock: None,
            outputs: heads.borrow().clone(),
            pads: Vec::new(),
            seat: Seat::default(),
            keyboard: None,
            switches: None,
            mice: None,
        });
        let check = async {
            let mut events = Client::send(&path, Request::new(2, Command::Subscribe))
                .await
                .unwrap();
            let initial = events.next().await.unwrap().unwrap();
            assert!(initial.native.is_none());
            let both = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(both.outputs, *heads.borrow());
            let outputs = serde_json::to_value(&both.outputs).unwrap();
            assert_eq!(
                outputs[0]["direct_scanout"],
                serde_json::json!({
                    "requested": true,
                    "allow_tearing": true,
                    "active": true,
                    "async_active": true,
                    "reason": null
                })
            );
            assert!(outputs[0].get("workspace").is_none());
            assert_eq!(
                outputs[1]["workspace"],
                serde_json::json!({
                    "slot": 5,
                    "generation": 3,
                    "switches": 4_294_967_296_u64,
                    "mode": "switch",
                    "offset": -103,
                })
            );

            // A flip alone does not prove that the expected properties latched.
            // Preserve the frame receipt but report no encoding or depth until
            // the fresh SDR fallback is confirmed.
            {
                let mut current = heads.borrow_mut();
                current[1].presented_frame = Some(8);
                current[1].signal = Signal {
                    requested: SignalPolicy::Auto,
                    fallback_reason: Some(SignalFailure::Verification),
                    settled: Some(false),
                    sdr_white_nits: 230,
                    ..SDR
                };
            }
            let unverified = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(unverified.outputs[0], both.outputs[0]);
            let pending = &unverified.outputs[1];
            assert_eq!(pending.presented_frame, Some(8));
            assert_eq!(pending.signal.presented, None);
            assert_eq!(pending.signal.settled, Some(false));
            assert_eq!(pending.signal.format, None);
            assert_eq!(pending.signal.link_bpc, None);
            assert_eq!(
                pending.signal.fallback_reason,
                Some(SignalFailure::Verification)
            );
            {
                let mut current = heads.borrow_mut();
                current[1].presented_frame = Some(9);
                current[1].signal.presented = Some(Encoding::Sdr);
                current[1].signal.settled = Some(true);
                current[1].signal.format = Some(Format::Xr24);
            }
            let restored = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(restored.outputs[1].signal.requested, SignalPolicy::Auto);
            assert_eq!(restored.outputs[1].signal.presented, Some(Encoding::Sdr));
            assert_eq!(restored.outputs[1].signal.settled, Some(true));
            assert_eq!(
                restored.outputs[1].signal.fallback_reason,
                Some(SignalFailure::Verification)
            );
            assert_eq!(both.outputs[1].signal.presented, Some(Encoding::Pq));
            assert_eq!(both.outputs[1].signal.link_bpc, None);

            // Replace only Virtual-1. Virtual-2 keeps its completed frame;
            // the new generation must not inherit the old generation's flip.
            heads.borrow_mut()[1] = output(3);
            let changed = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(changed.outputs[0], both.outputs[0]);
            assert_eq!(changed.outputs[1], output(3));
            // Reload does not retroactively change an already displayed frame.
            heads.borrow_mut()[0].direct_scanout = Some(DirectScanout {
                requested: false,
                allow_tearing: false,
                active: true,
                async_active: true,
                reason: Some(DirectReason::Disabled),
            });
            let disabled = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(disabled.outputs[0].presented_frame, Some(13));
            assert_eq!(
                serde_json::to_value(disabled.outputs[0].direct_scanout).unwrap(),
                serde_json::json!({
                    "requested": false,
                    "allow_tearing": false,
                    "active": true,
                    "async_active": true,
                    "reason": "disabled"
                })
            );
            {
                let mut current = heads.borrow_mut();
                current[0].presented_frame = Some(14);
                let direct = current[0].direct_scanout.as_mut().unwrap();
                direct.active = false;
                direct.async_active = false;
            }
            let composed = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(composed.outputs[0].presented_frame, Some(14));
            let direct = composed.outputs[0].direct_scanout.unwrap();
            assert!(!direct.active && !direct.async_active);
            assert!(disabled.outputs[0].direct_scanout.unwrap().async_active);
            heads.borrow_mut().remove(0);
            let single = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(single.outputs, [output(3)]);

            *heads.borrow_mut() = (0..=MAX_OUTPUTS)
                .map(|i| Output {
                    connector: format!("Virtual-{}", i + 1),
                    signal: PRESENTED_SDR,
                    presented_frame: Some(10),
                    fps: Some(59),
                    last_frame_us: Some(16_667),
                    backend: Some(Backend::Vulkan),
                    ..output(i as u64 + 4)
                })
                .collect();
            let overflow = query(&path, Command::Snapshot, 0).await;
            assert_eq!(
                overflow.result,
                Outcome::Error {
                    error: Failure::Exhausted
                }
            );
            assert!(overflow.native.is_none());
            heads.borrow_mut().pop();
            let full = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(full.outputs, *heads.borrow());

            let applied = query(&path, Command::TestAction, 0).await;
            assert!(matches!(applied.result, Outcome::Applied(_)));
            let event = events.next().await.unwrap().unwrap();
            assert!(matches!(event.result, Outcome::Delta(change) if change.state.revision == 1));
            assert!(event.native.is_none());
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(handle.stats().admitted, handle.stats().settled);
    });
}
