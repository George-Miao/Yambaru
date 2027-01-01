use std::fs::Permissions;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use serde_json::Value;
use yambaru_ipc::desktop::{self, Key, Layout, Placement, State, Tab, View, Workspace};
use yambaru_ipc::native::{
    Acceleration, Backend, DirectReason, DirectScanout, Encoding, Format, Gesture, GestureKind,
    GestureRoute, GestureState, GrabOwner, Keyboard, LayoutMemory, Mouse, Output, Pad, Report,
    ResolutionSource, Seat, Setting, Signal, SignalFailure, SignalPolicy, Switches, TimingFallback,
    Vrr, VrrPolicy, VrrReason,
};
use yambaru_ipc::{Server, Stats};

fn start(
    socket: &Path,
    native: Option<Report>,
    desktop: Option<State>,
) -> (oneshot::Sender<()>, std::thread::JoinHandle<Stats>) {
    let (ready, bound) = mpsc::channel();
    let (stop, shutdown) = oneshot::channel();
    let path = socket.to_owned();
    let server = std::thread::spawn(move || {
        Runtime::new().unwrap().block_on(async move {
            let server = Server::bind_at(path).unwrap();
            let handle = server.handle();
            if let Some(state) = desktop {
                handle.publish_desktop(state);
            }
            ready.send(()).unwrap();
            let run = async {
                let stop = async {
                    let _ = shutdown.await;
                };
                match native {
                    Some(report) => server.run_native(stop, || report.clone()).await,
                    None => server.run(stop).await,
                }
            };
            timeout(Duration::from_secs(5), run).await.unwrap().unwrap();
            handle.stats()
        })
    });
    bound.recv().unwrap();
    (stop, server)
}

#[test]
fn cli_reports_remote_results_and_flushes_live_subscription_lines() {
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let socket = dir.path().join("yambaru.sock");
    let (stop, server) = start(&socket, None, None);

    let yam = |args: &[&str], success| -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_yam"))
            .args(args)
            .env_remove("YAMBARU_SOCKET")
            .env("XDG_RUNTIME_DIR", dir.path())
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let version = yam(&["version"], true);
    assert_eq!(version["type"], "version");
    assert_eq!(version["version"], 1);
    let mut subscriber = Command::new(env!("CARGO_BIN_EXE_yam"))
        .arg("subscribe")
        .env_remove("XDG_RUNTIME_DIR")
        .env("YAMBARU_SOCKET", &socket)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(subscriber.stdout.take().unwrap()).lines();
    let mut next = || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    let initial = next();
    assert_eq!(initial["type"], "snapshot");
    assert_eq!(initial["revision"], 0);
    let applied = yam(&["test-action", "--expected-revision", "0"], true);
    let event = next();
    assert_eq!(applied["type"], "applied");
    assert_eq!(event["type"], "delta");
    assert_eq!(event["counter"], 1);
    assert_eq!(event["revision"], applied["revision"]);
    assert_eq!(event["source"], applied["source"]);
    let stale = yam(&["test-action", "--expected-revision", "0"], false);
    assert_eq!(stale["error"], "stale-revision");
    let snapshot = yam(&["snapshot"], true);
    assert_eq!(snapshot["epoch"], initial["epoch"]);
    assert!(snapshot.get("native").is_none());
    assert_eq!(snapshot["revision"], 1);
    stop.send(()).unwrap();
    let stats = server.join().unwrap();
    assert!(subscriber.wait().unwrap().success());
    assert!(lines.next().is_none());
    assert_eq!((stats.admitted, stats.settled, stats.active), (5, 5, 0));
}

#[test]
fn desktop_reports_only_the_active_tabs_position_in_membership_order() {
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let socket = dir.path().join("session");
    let key = |slot| Key {
        slot,
        generation: 1,
    };
    let placement = |slot, displayed, tab: Option<Tab>| Placement {
        window: key(slot),
        home: true,
        tags: Vec::new(),
        urgent: false,
        minimized: false,
        always_on_top: false,
        sticky: false,
        scratchpad: false,
        summoned: false,
        displayed,
        controller: displayed,
        focused: tab.is_some(),
        tab,
    };
    let state = State {
        keyboard: Some(key(1)),
        presenting: false,
        outputs: vec![
            desktop::Output {
                key: key(1),
                connector: "DP-1".into(),
                displayed: Some(View {
                    workspace: key(2),
                    layout: Layout::Vertical,
                    overview: false,
                }),
                workspaces: vec![Workspace {
                    key: key(2),
                    layout: Layout::Split,
                    subscriptions: Vec::new(),
                    placements: vec![
                        placement(3, false, None),
                        placement(
                            4,
                            true,
                            Some(Tab {
                                position: 2,
                                count: 2,
                            }),
                        ),
                    ],
                }],
            },
            desktop::Output {
                key: key(5),
                connector: "DP-2".into(),
                displayed: Some(View {
                    workspace: key(6),
                    layout: Layout::Split,
                    overview: false,
                }),
                workspaces: vec![Workspace {
                    key: key(6),
                    layout: Layout::Scroll,
                    subscriptions: Vec::new(),
                    placements: vec![placement(7, true, None), placement(8, true, None)],
                }],
            },
            desktop::Output {
                key: key(9),
                connector: "DP-3".into(),
                displayed: Some(View {
                    workspace: key(10),
                    layout: Layout::Deck,
                    overview: false,
                }),
                workspaces: vec![Workspace {
                    key: key(10),
                    layout: Layout::Deck,
                    subscriptions: Vec::new(),
                    placements: vec![
                        placement(11, true, None),
                        placement(12, false, None),
                        Placement {
                            focused: false,
                            ..placement(
                                13,
                                true,
                                Some(Tab {
                                    position: 2,
                                    count: 2,
                                }),
                            )
                        },
                    ],
                }],
            },
        ],
    };
    let (stop, server) = start(&socket, None, Some(state));
    let output = Command::new(env!("CARGO_BIN_EXE_yam"))
        .arg("desktop")
        .env("YAMBARU_SOCKET", &socket)
        .output()
        .unwrap();
    stop.send(()).unwrap();
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    let output = &reply["state"]["outputs"][0];
    assert_eq!(output["displayed"]["layout"], "vertical");
    assert_eq!(output["workspaces"][0]["layout"], "split");
    let members = &output["workspaces"][0]["placements"];
    assert_eq!(members[0]["window"]["slot"], 3);
    assert!(members[0].get("tab").is_none());
    assert_eq!(members[1]["window"]["slot"], 4);
    assert_eq!(
        members[1]["tab"],
        serde_json::json!({"position": 2, "count": 2})
    );

    let output = &reply["state"]["outputs"][1];
    assert_eq!(output["displayed"]["layout"], "split");
    assert_eq!(output["workspaces"][0]["layout"], "scroll");
    let members = &output["workspaces"][0]["placements"];
    for (index, slot) in [7, 8].into_iter().enumerate() {
        assert_eq!(members[index]["window"]["slot"], slot);
        assert_eq!(members[index]["displayed"], true);
        assert!(members[index].get("tab").is_none());
    }

    let output = &reply["state"]["outputs"][2];
    assert_eq!(output["displayed"]["layout"], "deck");
    assert_eq!(output["workspaces"][0]["layout"], "deck");
    let members = &output["workspaces"][0]["placements"];
    assert!(members[0].get("tab").is_none());
    assert!(members[1].get("tab").is_none());
    assert_eq!(
        members[2]["tab"],
        serde_json::json!({"position": 2, "count": 2})
    );
}

#[test]
fn reload_rejects_operands_before_contacting_an_unsupported_session() {
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let socket = dir.path().join("session");
    let (stop, server) = start(&socket, None, None);
    let reload = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_yam"))
            .arg("reload")
            .args(args)
            .env("YAMBARU_SOCKET", &socket)
            .output()
            .unwrap()
    };

    for args in [&["other.toml"][..], &["--config", "other.toml"]] {
        let output = reload(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
    let output = reload(&[]);
    stop.send(()).unwrap();
    let stats = server.join().unwrap();
    assert_eq!(stats.admitted, 1);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        serde_json::json!({"version":1, "id":1, "type":"error", "error":"unavailable"})
    );
    assert!(
        str::from_utf8(&output.stderr)
            .unwrap()
            .contains("Reload unavailable")
    );
}

fn native_report() -> Report {
    let direct = Output {
        generation: 3,
        driver: "vkms".into(),
        drm_primary: Some((226, 1)),
        drm_render: None,
        cross_device: false,
        connector: "Virtual-2".into(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        timing_fallback: None,
        rotation: 0,
        temperature_kelvin: Some(6500),
        icc_configured: Some(false),
        mirror_of: None,
        mirrored_frame: None,
        vrr: Some(Vrr {
            requested: VrrPolicy::Off,
            capable: true,
            active: false,
            pending: false,
            inactive_reason: Some(VrrReason::Disabled),
        }),
        direct_scanout: Some(DirectScanout {
            requested: true,
            allow_tearing: true,
            active: true,
            async_active: true,
            reason: None,
        }),
        scale: 1.0,
        signal: Signal {
            requested: SignalPolicy::Sdr,
            target: Encoding::Sdr,
            presented: Some(Encoding::Sdr),
            settled: Some(true),
            format: Some(Format::Xr24),
            sdr_white_nits: 203,
            peak_nits: None,
            link_bpc: None,
            fallback_reason: None,
            errno: None,
        },
        presented_frame: Some(21),
        fps: None,
        last_frame_us: None,
        timing: None,
        backend: Some(Backend::Vulkan),
        workspace: None,
    };
    Report {
        active: true,
        lock: None,
        outputs: vec![
            Output {
                generation: 2,
                driver: "vkms".into(),
                drm_primary: Some((226, 1)),
                drm_render: None,
                cross_device: false,
                connector: "Virtual-1".into(),
                width: 1280,
                height: 720,
                refresh_mhz: 60_000,
                timing_fallback: Some(TimingFallback::Presentation),
                rotation: 270,
                temperature_kelvin: Some(3200),
                icc_configured: Some(true),
                mirror_of: None,
                mirrored_frame: None,
                vrr: Some(Vrr {
                    requested: VrrPolicy::Always,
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
                    reason: Some(DirectReason::NoBuffer),
                }),
                scale: 1.0,
                signal: Signal {
                    requested: SignalPolicy::Hdr,
                    target: Encoding::Sdr,
                    presented: Some(Encoding::Sdr),
                    settled: Some(true),
                    format: Some(Format::Xr24),
                    sdr_white_nits: 203,
                    peak_nits: None,
                    link_bpc: None,
                    fallback_reason: Some(SignalFailure::Test),
                    errno: Some(22),
                },
                presented_frame: Some(9),
                fps: Some(42),
                last_frame_us: Some(33_333),
                timing: Some(yambaru_ipc::native::FrameTiming {
                    flip_intervals_us: vec![16_667, 33_333],
                    gbm: false,
                    gpu_us: Some(3_700),
                    readback_us: Some(800),
                    scanout_copy_us: Some(1_250),
                }),
                backend: Some(Backend::Vulkan),
                workspace: None,
            },
            direct,
        ],
        pads: vec![Pad {
            id: 3,
            name: "Internal touchpad".into(),
            native_drag: true,
            drag_requested: true,
            tap: true,
            tap_requested: true,
            tap_drag: false,
            drag_lock: false,
            acceleration: Acceleration::Yambaru,
            speed: 0.1,
            resolution_x: Some(32),
            resolution_source: ResolutionSource::Override,
            fallback_reason: None,
            disable_while_typing: Some(Setting {
                requested: None,
                effective: Some(true),
            }),
            natural_scroll: Some(Setting {
                requested: Some(false),
                effective: Some(false),
            }),
            left_handed: Some(Setting {
                requested: Some(true),
                effective: None,
            }),
        }],
        keyboard: Some(Keyboard {
            group: 1,
            layout: "German".into(),
            memory: LayoutMemory::PerWindow,
            repeat_delay_ms: 450,
            repeat_rate_hz: 0,
            sources: Some(0),
            vt_keys: Some(0),
            settled: Some(true),
        }),
        switches: Some(Switches {
            lid_closed: Some(false),
            tablet_mode: None,
        }),
        mice: Some(vec![Mouse {
            id: 4,
            name: "USB mouse".into(),
            natural_scroll: Setting {
                requested: None,
                effective: Some(false),
            },
            left_handed: Setting {
                requested: Some(true),
                effective: Some(true),
            },
        }]),
        seat: Seat {
            focus: Some(77),
            grab_owner: Some(GrabOwner::Workspace),
            buttons_down: 1,
            last_gesture: Some(Gesture {
                kind: GestureKind::Swipe,
                fingers: 4,
                route: GestureRoute::Navigation,
                state: GestureState::Cancelled,
            }),
            presses: 1,
            releases: 1,
            last_press_us: Some(13_557),
            first_motion_after_press_us: Some(13_557),
            ..Seat::default()
        },
    }
}

fn native_snapshot(report: Report) -> Value {
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let socket = dir.path().join("yambaru.sock");
    let (stop, server) = start(&socket, Some(report), None);
    let output = Command::new(env!("CARGO_BIN_EXE_yam"))
        .arg("snapshot")
        .env("YAMBARU_SOCKET", &socket)
        .output()
        .unwrap();
    stop.send(()).unwrap();
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    let snapshot: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(snapshot["type"], "snapshot");
    snapshot
}

#[test]
fn snapshot_distinguishes_a_render_node_from_a_cross_device_copy() {
    let mut report = native_report();
    for head in &mut report.outputs {
        head.drm_render = Some((226, 129));
    }
    let local = native_snapshot(report.clone());
    let direct = &local["native"]["outputs"][1];
    assert_eq!(direct["drm_render"], serde_json::json!([226, 129]));
    assert_eq!(direct["cross_device"], false);
    assert_eq!(direct["direct_scanout"]["async_active"], true);

    for head in &mut report.outputs {
        head.cross_device = true;
        let direct = head.direct_scanout.as_mut().unwrap();
        direct.active = false;
        direct.async_active = false;
        direct.reason = None;
    }
    let copied = native_snapshot(report);
    let outputs = copied["native"]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 2);
    for head in outputs {
        assert_eq!(head["drm_primary"], serde_json::json!([226, 1]));
        assert_eq!(head["drm_render"], serde_json::json!([226, 129]));
        assert_eq!(head["cross_device"], true);
        // v1 decoders reject unknown enum tags. The route must be additive.
        let v1: DirectScanout = serde_json::from_value(head["direct_scanout"].clone()).unwrap();
        assert_eq!(v1.reason, None);
        assert_eq!(head["direct_scanout"]["active"], false);
        assert_eq!(head["direct_scanout"]["async_active"], false);
    }
    assert_eq!(outputs[1]["direct_scanout"]["allow_tearing"], true);
}

#[test]
fn snapshot_exposes_the_current_native_sample_at_the_top_level() {
    let snapshot = native_snapshot(native_report());
    let native = &snapshot["native"];
    assert!(native.get("lock").is_none());
    assert!(native.get("output").is_none());
    let outputs = native["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0]["generation"], 2);
    assert_eq!(outputs[0]["presented_frame"], 9);
    assert_eq!(outputs[0]["drm_primary"], serde_json::json!([226, 1]));
    assert!(outputs[0].get("drm_render").is_none());
    assert_eq!(outputs[0]["cross_device"], false);
    assert_eq!(outputs[0]["fps"], 42);
    assert_eq!(outputs[0]["last_frame_us"], 33_333);
    assert_eq!(
        outputs[0]["timing"],
        serde_json::json!({
            "flip_intervals_us": [16_667, 33_333],
            "gbm": false,
            "gpu_us": 3700,
            "readback_us": 800,
            "scanout_copy_us": 1250
        })
    );
    assert_eq!(outputs[0]["backend"], "vulkan");
    assert_eq!(outputs[0]["timing_fallback"], "presentation");
    assert_eq!(outputs[0]["rotation"], 270);
    assert_eq!(outputs[0]["temperature_kelvin"], 3200);
    assert_eq!(outputs[0]["icc_configured"], true);
    assert_eq!(outputs[0]["vrr"]["requested"], "always");
    assert_eq!(outputs[0]["vrr"]["inactive_reason"], "verification");
    assert_eq!(
        outputs[0]["direct_scanout"],
        serde_json::json!({
            "requested": true,
            "allow_tearing": false,
            "active": false,
            "async_active": false,
            "reason": "no-buffer"
        })
    );
    assert_eq!(
        outputs[1]["direct_scanout"],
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
        outputs[0]["signal"],
        serde_json::json!({
            "requested": "hdr",
            "target": "sdr",
            "presented": "sdr",
            "settled": true,
            "format": "XR24",
            "sdr_white_nits": 203,
            "peak_nits": null,
            "link_bpc": null,
            "fallback_reason": "test",
            "errno": 22,
        })
    );
    let pad = &native["pads"][0];
    assert_eq!(pad["native_drag"], true);
    assert_eq!(pad["acceleration"], "yambaru");
    assert_eq!(pad["resolution_x"], 32);
    assert_eq!(pad["resolution_source"], "override");
    assert_eq!(
        pad["disable_while_typing"],
        serde_json::json!({"requested": null, "effective": true})
    );
    assert_eq!(
        pad["natural_scroll"],
        serde_json::json!({"requested": false, "effective": false})
    );
    assert_eq!(
        pad["left_handed"],
        serde_json::json!({"requested": true, "effective": null})
    );
    assert_eq!(
        native["keyboard"],
        serde_json::json!({
            "group": 1,
            "layout": "German",
            "memory": "per-window",
            "repeat_delay_ms": 450,
            "repeat_rate_hz": 0,
            "sources": 0,
            "vt_keys": 0,
            "settled": true,
        })
    );
    assert_eq!(
        native["switches"],
        serde_json::json!({"lid_closed": false, "tablet_mode": null})
    );
    assert_eq!(
        native["mice"],
        serde_json::json!([{
            "id": 4,
            "name": "USB mouse",
            "natural_scroll": {"requested": null, "effective": false},
            "left_handed": {"requested": true, "effective": true},
        }])
    );
    assert_eq!(native["seat"]["focus"], 77);
    assert_eq!(native["seat"]["grab_owner"], "workspace");
    assert_eq!(
        native["seat"]["last_gesture"],
        serde_json::json!({
            "kind": "swipe", "fingers": 4, "route": "navigation", "state": "cancelled"
        })
    );
    assert_eq!(native["seat"]["first_motion_after_press_us"], 13_557);
}
