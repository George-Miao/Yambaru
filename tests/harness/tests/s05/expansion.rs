use std::path::Path;
use std::process::Command;

use yambaru_core::Subscription;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::layout::Mode;

use super::common::{Client, isolated};
use super::server::{Server, run};
use super::{Event, GREEN, RED, attach, head, pixel, target};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn expand_and_restore_owner() {
    isolated(
        "expansion::expand_and_restore_owner",
        |_, exe| Command::new(exe),
        |runtime| run(runtime, |server| exercise(runtime, server)),
    );
}

#[derive(Clone, Copy)]
enum ModeState {
    Normal,
    Maximized,
    Fullscreen,
}

fn accept(window: &mut Client, width: i32, height: i32, state: ModeState) {
    window.configure(width, height);
    assert_eq!(
        window.client.maximized(),
        matches!(state, ModeState::Maximized)
    );
    assert_eq!(
        window.client.fullscreen_configured(),
        matches!(state, ModeState::Fullscreen)
    );
    assert!(window.client.ack_configure());
    let id = window.client.commit_acked(width, height, RED).unwrap();
    window.expect(Event::Frame(id));
}

fn exercise(runtime: &Path, server: &Server) {
    let ((panel, home), (dock, preview)) = server.call(|s| (head(s, 0), head(s, 1)));
    let mut app = Client::configured(runtime, "App", 320, 480);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, RED);
    let panel_name = app.output();
    let window = server.call(move |s| {
        let window = s
            .workspace_scene()
            .unwrap()
            .desktop()
            .windows()
            .next()
            .unwrap();
        s.workspace_open_on(1).unwrap();
        s.workspace_layout(preview, Mode::Master).unwrap();
        window
    });
    let mut peer = Client::configured(runtime, "Other", 640, 480);
    assert!(peer.client.ack_configure());
    attach(&mut peer, 640, GREEN);
    let peer_head = peer.output();
    let owner = target(window, panel, home);
    let replica = target(window, dock, preview);
    server.call(move |s| {
        s.workspace_subscribe(preview, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(window, "docs").unwrap();
    });
    let dock_name = app.output();
    assert_ne!(dock_name, panel_name);
    peer.configure(320, 480);
    assert!(peer.client.ack_configure());
    attach(&mut peer, 320, GREEN);
    peer.sync();
    peer.pending.clear();
    app.sync();
    app.pending.clear();
    let (tiled, preview_slot, background) = server.call(move |s| {
        let control = s.workspace_scene().unwrap().control();
        let tiled = control.view(owner).unwrap().slot;
        let other = control.view(replica).unwrap().slot;
        assert_eq!((tiled.origin.x, tiled.size.width()), (0, 320));
        assert_eq!((other.origin.x, other.size.width()), (960, 320));
        assert_eq!(pixel(s, 0, 200, 180), RED);
        assert_eq!(pixel(s, 1, 120, 180), GREEN);
        assert_eq!(pixel(s, 1, 660, 180), RED);
        (tiled, other, pixel(s, 0, 540, 180))
    });
    assert_ne!(background, RED);
    let restored = || {
        server.call(move |s| {
            let control = s.workspace_scene().unwrap().control();
            assert_eq!(control.owner(window), Some(owner));
            assert_eq!(control.view(owner).unwrap().slot, tiled);
            assert_eq!(control.view(replica).unwrap().slot, preview_slot);
            assert_eq!(pixel(s, 0, 200, 180), RED);
            assert_eq!(pixel(s, 0, 540, 180), background);
        });
    };
    let expanded = || {
        server.call(move |s| {
            let control = s.workspace_scene().unwrap().control();
            let feedback = control.feedback(window).unwrap();
            assert_eq!(feedback.target, owner);
            assert_eq!(feedback.scale.units(), 120);
            assert_eq!(feedback.size, Size::new(640, 480).unwrap());
            assert_eq!(control.view(replica).unwrap().slot, preview_slot);
            assert_eq!(pixel(s, 0, 540, 180), RED);
            assert_eq!(pixel(s, 1, 120, 180), GREEN);
            // The wide frame fits the preview, it does not expand on that head.
            assert_eq!(pixel(s, 1, 660, 100), background);
            assert_eq!(pixel(s, 1, 660, 360), RED);
        });
    };

    // Both modes have identical dimensions without a panel. Only
    // fullscreen should uncover the pixels beneath both corner labels.
    let labels = || server.call(|s| [pixel(s, 0, 15, 15), pixel(s, 0, 630, 15)]);
    app.client.maximize(true).unwrap();
    accept(&mut app, 640, 480, ModeState::Maximized);
    expanded();
    let marked = labels();
    assert!(marked.into_iter().all(|pixel| pixel != RED));
    app.client.maximize(false).unwrap();
    accept(&mut app, 320, 480, ModeState::Normal);
    restored();

    let requested = Rect {
        origin: Point { x: 160, y: -60 },
        size: Size::new(240, 180).unwrap(),
    };
    server.call(move |s| s.workspace_float(owner.placement, Some(requested)).unwrap());
    accept(&mut app, 240, 180, ModeState::Normal);
    let floated = || {
        server.call(move |s| {
            let control = s.workspace_scene().unwrap().control();
            let slot = control.view(owner).unwrap().slot;
            assert_eq!(slot.origin, Point { x: 160, y: 0 });
            assert_eq!(slot.size, requested.size);
            assert_eq!(pixel(s, 0, 180, 160), RED);
            assert_eq!(pixel(s, 0, 130, 160), background);
            assert_eq!(pixel(s, 0, 180, 200), background);
        });
    };
    floated();

    // Even an explicit fullscreen hint naming the preview cannot transfer
    // control. A maximize request during fullscreen takes effect on exit.
    app.client.fullscreen(Some(dock_name)).unwrap();
    accept(&mut app, 640, 480, ModeState::Fullscreen);
    expanded();
    assert_eq!(labels(), [RED; 2]);
    app.client.maximize(true).unwrap();
    app.sync();
    assert!(app.client.fullscreen_configured());
    assert!(!app.client.maximized());
    expanded();
    app.pending.clear();
    app.client.fullscreen(None).unwrap();
    accept(&mut app, 640, 480, ModeState::Maximized);
    expanded();
    assert_eq!(labels(), marked);
    app.client.maximize(false).unwrap();
    accept(&mut app, 240, 180, ModeState::Normal);
    floated();
    server.call(move |s| s.workspace_float(owner.placement, None).unwrap());
    accept(&mut app, 320, 480, ModeState::Normal);
    restored();

    peer.sync();
    assert!(
        !peer.pending.iter().any(|e| matches!(
            e,
            Event::Configure { .. }
                | Event::PreferredScale(_)
                | Event::LeftOutput(_)
                | Event::EnteredOutput(_)
        )),
        "unrelated client on output {peer_head} changed: {:?}",
        peer.pending
    );
    app.client.close().unwrap();
    peer.client.close().unwrap();
}
