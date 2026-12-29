use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_harness::Surface;
use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::{
    InitialPlacement, OverviewCorners, PlacementRules, Session, WorkspaceMode, WorkspaceStatus,
};

use super::common::BTN_LEFT;
use super::{Client, Event, Server, head, isolated, server};

const PANEL: &str = "Yambaru-0";
const DOCK: &str = "Yambaru-1";
const ESC: u32 = 1;
const A: u32 = 30;
const F: u32 = 33;
const SHIFT: u32 = 42;
const SUPER: u32 = 125;

fn run(name: &str, test: fn(&Path, &Server, &mut Client)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let keys = Profile::desktop().prepare().unwrap();
                server.call(move |s| s.install_keyboard(keys));
                let mut app = Client::configured(runtime, "Editor", 320, 480);
                app.present(320, 480);
                app.expect(Event::KeyboardFocus(true));
                test(runtime, server, &mut app);
            });
        },
    );
}

fn enable(server: &Server, connector: &str) {
    let mut corners = OverviewCorners::default();
    corners
        .try_insert(connector.into(), &["bottom-left".into()])
        .unwrap();
    server.call(move |s| s.install_overview_corners(corners));
}

fn shown(s: &Session) -> [WorkspaceStatus; 2] {
    [0, 1].map(|head| s.workspace_status(head).unwrap())
}

// Drive the cursor repaint and any remaining timer through real dispatch.
// These static clients have no animation or outstanding frame requests.
fn stay_idle(server: &Server, x: f64, time: u32) {
    server.frames(
        move |s| s.input(Motion(x, 478., time)),
        |s| {
            for status in shown(s) {
                assert_eq!(status.mode, WorkspaceMode::Idle);
                assert_eq!(status.overview_number, None);
            }
            s.deadline().is_none()
        },
    );
}

fn expect_key(app: &mut Client, code: u32, down: bool, stamp: u32) {
    let event = app.take("keyboard input", |e| {
        matches!(
            e,
            Event::Key { .. } | Event::EnterKey(_) | Event::KeyboardFocus(_)
        )
    });
    let Event::Key {
        key, pressed, time, ..
    } = event
    else {
        panic!("{}: unexpected {event:?}", app.name);
    };
    assert_eq!((key, pressed, time), (code, down, stamp));
}

fn open_and_cancel(server: &Server, app: &mut Client, index: usize, time: u32) {
    let before = server.call(|s| shown(s));
    let mut overview = before;
    overview[index].mode = WorkspaceMode::Overview;
    overview[index].overview_number = Some(1);
    // The third logical pixel is outside a three-physical-pixel corner at 150%.
    let x = [2., 642.][index];
    server.frames(
        move |s| s.input(Motion(x, 477., time)),
        move |s| {
            let current = shown(s);
            if current == overview {
                return true;
            }
            assert_eq!(current, before);
            assert!(s.deadline().is_some(), "stationary pointer lost its dwell");
            false
        },
    );
    server.refresh(move |s| s.input(Key(ESC, true, time + 1)));
    server.input(Key(ESC, false, time + 2));
    assert_eq!(server.call(|s| shown(s)), before);
    stay_idle(server, x - 1., time + 3);

    // Escape belongs to the overview. The next physical pair still belongs
    // to the original client, without a keyboard leave or re-enter.
    for (pressed, stamp) in [(true, time + 4), (false, time + 5)] {
        server.input(Key(A, pressed, stamp));
        expect_key(app, A, pressed, stamp);
    }
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn scaled_corner_opens_on_the_pointed_output() {
    run(
        "corners::scaled_corner_opens_on_the_pointed_output",
        |runtime, server, app| {
            let mut rules = PlacementRules::default();
            rules
                .try_insert(
                    "dock".into(),
                    InitialPlacement {
                        output: Some(DOCK.into()),
                        new_workspace: false,
                        floating: false,
                    },
                )
                .unwrap();
            server.call(move |s| s.install_placement_rules(rules));
            let mut dock = Client::configured(runtime, "Dock", 320, 480);
            dock.client.set_app_id("dock");
            dock.present(320, 480);
            dock.expect(Event::PreferredScale(180));
            enable(server, DOCK);
            stay_idle(server, 1., 1);
            server.input(Motion(800., 220., 2));
            dock.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            server.call(|s| assert_eq!(s.workspace_keyboard().unwrap().0, head(s, 0).0));
            open_and_cancel(server, app, 1, 3);
            dock.sync();
            assert!(
                !dock
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::Key { .. } | Event::KeyboardFocus(_)))
            );
        },
    );
}

// Ending a suppression while parked, even with further in-corner motion,
// must not substitute for leaving and deliberately entering again.
fn reenter(server: &Server, app: &mut Client, time: u32) {
    stay_idle(server, 2., time);
    server.input(Motion(100., 240., time + 1));
    open_and_cancel(server, app, 0, time + 2);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn loading_and_unloading_do_not_activate_a_parked_pointer() {
    run(
        "corners::loading_and_unloading_do_not_activate_a_parked_pointer",
        |_, server, app| {
            stay_idle(server, 1., 1);
            enable(server, PANEL);
            stay_idle(server, 2., 2);
            server.input(Motion(100., 240., 3));
            // Withdraw the setting before dispatching the next due work, which
            // can be either the cursor redraw or the dwell itself.
            server.at_deadline(
                |s| s.input(Motion(1., 478., 4)),
                |s| s.install_overview_corners(OverviewCorners::default()),
            );
            stay_idle(server, 2., 5);
            server.input(Motion(100., 240., 6));
            stay_idle(server, 1., 7);
            enable(server, PANEL);
            reenter(server, app, 8);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn held_button_and_shortcut_inhibition_require_reentry() {
    run(
        "corners::held_button_and_shortcut_inhibition_require_reentry",
        |_, server, app| {
            enable(server, PANEL);
            server.input(Motion(100., 240., 1));
            server.input(Button(BTN_LEFT, true, 2));
            app.left_button(true, 2);
            stay_idle(server, 1., 3);
            server.input(Button(BTN_LEFT, false, 4));
            app.left_button(false, 4);
            reenter(server, app, 5);

            server.input(Motion(100., 240., 13));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            stay_idle(server, 1., 14);
            app.client.release_shortcuts().unwrap();
            app.sync();
            reenter(server, app, 15);
        },
    );
}

fn restore(server: &Server, app: &mut Client, width: i32, time: u32) {
    app.configure(width, 480);
    assert!(app.client.fullscreen_configured());
    app.present(width, 480);
    server.input(Motion(100., 240., time));
    stay_idle(server, 1., time + 1);
    app.client.fullscreen(None).unwrap();
    app.configure(320, 480);
    assert!(!app.client.fullscreen_configured());
    app.present(320, 480);
    reenter(server, app, time + 2);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn fullscreen_and_simulated_fullscreen_require_reentry_after_restore() {
    run(
        "corners::fullscreen_and_simulated_fullscreen_require_reentry_after_restore",
        |_, server, app| {
            enable(server, PANEL);
            let output = app.output();
            app.sync();
            app.pending.clear();
            app.client.fullscreen(Some(output)).unwrap();
            restore(server, app, 640, 1);

            server.input(Key(SUPER, true, 11));
            server.input(Key(SHIFT, true, 12));
            server.input(Key(F, true, 13));
            server.input(Key(F, false, 14));
            server.input(Key(SHIFT, false, 15));
            server.input(Key(SUPER, false, 16));
            expect_key(app, SUPER, true, 11);
            expect_key(app, SHIFT, true, 12);
            expect_key(app, SHIFT, false, 15);
            expect_key(app, SUPER, false, 16);
            restore(server, app, 320, 17);
        },
    );
}
