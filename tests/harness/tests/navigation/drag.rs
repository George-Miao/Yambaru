use std::path::Path;

use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_core::{Placement, Subscription};
use yambaru_harness::ClientEvent as Event;

use super::common::{BTN_LEFT, Client};
use super::overview::wheel;
use super::{GREEN, RED, Server, head, pixel, reset, run, send, window};

mod edges;
mod split;
mod strip;

const SUPER: u32 = 125;
const SHIFT: u32 = 42;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;

const GUIDE: [u8; 3] = [0x4c, 0xe6, 0xc2];
const INVALID: [u8; 3] = [0xff, 0x53, 0x6b];
const PASSIVE: [u8; 3] = [0xbf, 0x9b, 0xff];

// Release all modifiers before the first drag motion: neither the operation
// nor the matching button's owner may be reconstructed from release state.
fn press(server: &Server, button: u32, x: f64, y: f64, time: u32) {
    // The shelf itself must be confirmed before motion can select a chip.
    server.refresh(move |s| {
        s.input(Motion(x, y, time));
        s.input(Key(SUPER, true, time + 1));
        s.input(Button(button, true, time + 2));
    });
    server.input(Key(SUPER, false, time + 3));
}

fn share(server: &Server, time: u32) {
    server.input(Key(SHIFT, true, time));
    press(server, BTN_LEFT, 160., 240., time + 1);
    server.input(Key(SHIFT, false, time + 5));
}

fn hover(server: &Server, x: f64, y: f64, time: u32) {
    server.refresh(move |s| s.input(Motion(x, y, time)));
}

fn release(server: &Server, button: u32, time: u32) {
    server.refresh(move |s| s.input(Button(button, false, time)));
}

fn no_shell_edges(app: &mut Client) {
    app.sync();
    assert!(
        !app.pending.iter().any(|event| matches!(
            event,
            Event::Button { .. }
                | Event::Key {
                    key: 1 | 103 | 105 | 106 | 108,
                    ..
                }
                | Event::VerticalAxis { .. }
        )),
        "{} received shell input: {:?}",
        app.name,
        app.pending
    );
}

fn client_click(server: &Server, app: &mut Client, time: u32) {
    server.input(Button(BTN_LEFT, true, time));
    server.input(Button(BTN_LEFT, false, time + 1));
    app.left_button(true, time);
    app.left_button(false, time + 1);
    no_shell_edges(app);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn share_and_move_to_tail() {
    run("drag::share_and_move_to_tail", share_then_move);
}

fn share_then_move(runtime: &Path, server: &Server) {
    let mut app = window(runtime, server, 0, "Source", RED);
    app.expect(Event::KeyboardFocus(true));
    let ((panel, home), (dock, other), window) = server.call(|s| {
        assert_eq!(pixel(s, 0, 8, 18), RED);
        assert_eq!(pixel(s, 1, 12, 27), pixel(s, 1, 720, 27));
        let desktop = s.workspace_scene().unwrap().desktop();
        (head(s, 0), head(s, 1), desktop.windows().next().unwrap())
    });
    // No implicit subscription, even on a genuine empty destination.
    share(server, 1);
    hover(server, 696., 18., 7);
    server.call(|s| assert_eq!(pixel(s, 1, 12, 27), INVALID));
    release(server, BTN_LEFT, 8);
    server.refresh(move |s| {
        let d = s.workspace_scene().unwrap().desktop();
        assert_eq!(d.home(window), Some(home));
        assert_eq!(d.tags(window).next(), None);
        assert_eq!(d.subscriptions(other).next(), None);
        for tag in ["docs", "mail"] {
            s.workspace_subscribe(other, tag, Subscription::Saved)
                .unwrap();
        }
    });

    // Two choices cannot silently select the first one. Pick the second tag
    // using the physical 150% chip actually painted on the target head.
    share(server, 10);
    hover(server, 696., 18., 16);
    server.call(|s| {
        assert_eq!(pixel(s, 1, 12, 27), INVALID);
        assert_eq!(pixel(s, 1, 12, 72), PASSIVE);
        assert_eq!(pixel(s, 1, 12, 111), PASSIVE);
    });
    hover(server, 696., 74., 17);
    server.call(move |s| {
        assert_eq!(pixel(s, 1, 12, 111), GUIDE);
        assert_eq!(pixel(s, 1, 12, 672), pixel(s, 1, 720, 672));
        assert_eq!(
            s.workspace_scene().unwrap().desktop().tags(window).next(),
            None
        );
    });
    release(server, BTN_LEFT, 18);
    let second = app.output();
    app.expect(Event::OutputScale(second, 2));
    app.sync();
    let modifiers = app.pending.iter().filter_map(|event| match event {
        Event::Key { key, pressed, .. } => Some((*key, *pressed)),
        _ => None,
    });
    let pair = [(SHIFT, true), (SUPER, true), (SUPER, false), (SHIFT, false)];
    assert!(
        modifiers.eq(pair.into_iter().chain(pair)),
        "{:?}",
        app.pending
    );
    let tail = server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        let d = scene.desktop();
        assert_eq!(d.home(window), Some(home));
        assert!(d.tags(window).eq(["mail"]));
        assert!(d.members(other).eq([window]));
        assert_eq!(scene.control().owner(window).unwrap().output, panel);
        assert_eq!(pixel(s, 0, 311, 9), RED);
        assert_eq!(pixel(s, 1, 466, 14), RED);
        assert_eq!(pixel(s, 1, 12, 111), RED);
        assert_eq!(pixel(s, 1, 220, 360), RED);
        d.list(dock).unwrap()[1]
    });
    // A shell chord on a passive view must not be reinterpreted as the
    // ordinary click that would explicitly transfer ownership.
    press(server, BTN_LEFT, 800., 240., 20);
    hover(server, 200., 250., 24);
    server.input(Button(BTN_LEFT, false, 25));
    no_shell_edges(&mut app);
    assert!(!app.pending.iter().any(|event| matches!(
        event,
        Event::PreferredScale(_) | Event::KeyboardFocus(_) | Event::LeftOutput(_)
    )));
    server.call(move |s| {
        assert_eq!(
            s.workspace_scene()
                .unwrap()
                .control()
                .owner(window)
                .unwrap()
                .output,
            panel
        );
    });

    // A move to the second workspace must consume exactly that tail, leave
    // the passive reference intact, and replenish the destination list.
    press(server, BTN_LEFT, 160., 240., 30);
    hover(server, 800., 18., 34);
    server.call(move |s| {
        assert_eq!(pixel(s, 1, 168, 36), GUIDE);
        assert_eq!(
            s.workspace_scene().unwrap().desktop().home(window),
            Some(home)
        );
    });
    release(server, BTN_LEFT, 35);
    app.expect(Event::PreferredScale(180));
    server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        let d = scene.desktop();
        assert_eq!(head(s, 1), (dock, tail));
        assert_eq!(d.home(window), Some(tail));
        let list = d.list(dock).unwrap();
        assert_eq!(&list[..2], &[other, tail]);
        assert_eq!(list.len(), 3);
        assert_eq!(d.members(list[2]).next(), None);
        assert!(d.members(other).eq([window]));
        assert!(d.tags(window).eq(["mail"]));
        let owner = scene.control().owner(window).unwrap();
        assert_eq!(owner.output, dock);
        assert_eq!(owner.placement.workspace, tail);
        assert_eq!(pixel(s, 1, 220, 360), RED);
        assert_eq!(pixel(s, 1, 466, 14), RED);
        assert_eq!(pixel(s, 1, 168, 36), RED);
        assert_ne!(pixel(s, 0, 180, 240), RED);
    });
    no_shell_edges(&mut app);
    // The retired shelf must leave the client clickable at the drop point.
    server.input(Motion(800., 18., 36));
    client_click(server, &mut app, 37);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn page_subscription_targets_without_client_scroll() {
    run(
        "drag::page_subscription_targets_without_client_scroll",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Source", RED);
            server.refresh(|s| {
                let (_, other) = head(s, 1);
                for i in 1..=19 {
                    s.workspace_subscribe(other, &format!("team{i:02}"), Subscription::Saved)
                        .unwrap();
                }
            });
            share(server, 1);
            hover(server, 736., 48., 7);
            // Compare glyphs inside the stationary first chip, excluding
            // the frame and the pointer at physical x=144.
            let row = || {
                server.call(|s| {
                    assert_eq!(pixel(s, 1, 12, 72), GUIDE);
                    let background = pixel(s, 1, 18, 58);
                    std::array::from_fn::<_, 120, _>(|i| {
                        (58..86).fold(0u32, |mask, y| {
                            mask << 1 | u32::from(pixel(s, 1, 18 + i, y) != background)
                        })
                    })
                })
            };
            let first = row();
            // A page change first publishes its new targets. A second
            // presentation reselects the stationary pointer against them.
            let mut published = false;
            server.frames(
                |s| s.workspace_input(wheel(8, 15.)),
                move |s| {
                    if published {
                        return true;
                    }
                    assert_eq!(pixel(s, 1, 12, 72), PASSIVE);
                    assert_eq!(pixel(s, 1, 12, 240), [0x61, 0x71, 0x86]);
                    published = true;
                    false
                },
            );
            assert!(row() != first, "first tag label did not change");
            release(server, BTN_LEFT, 9);
            no_shell_edges(&mut app);
            server.call(|s| {
                let d = s.workspace_scene().unwrap().desktop();
                let (_, home) = head(s, 0);
                let (_, other) = head(s, 1);
                let id = d.members(home).next().unwrap();
                assert!(d.tags(id).eq(["team05"]));
                assert_eq!(d.home(id), Some(home));
                assert!(d.members(other).eq([id]));
            });
            server.input(Motion(200., 240., 10));
            send(server, [wheel(11, 15.)]);
            app.expect(Event::VerticalAxis {
                time: 11,
                value: 15.,
            });
            no_shell_edges(&mut app);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn reject_then_insert_across_generations() {
    run("drag::reject_then_insert_across_generations", move_window);
}

fn move_window(runtime: &Path, server: &Server) {
    let mut anchor = window(runtime, server, 1, "Anchor", GREEN);
    let mut app = window(runtime, server, 0, "Source", RED);
    app.expect(Event::KeyboardFocus(true));
    let (dock, destination, home, window) = server.call(|s| {
        let (dock, destination) = head(s, 1);
        let (_, home) = head(s, 0);
        let d = s.workspace_scene().unwrap().desktop();
        (dock, destination, home, d.members(home).next().unwrap())
    });
    let target = Placement {
        window,
        workspace: destination,
    };
    server.refresh(move |s| {
        s.workspace_subscribe(destination, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(window, "docs").unwrap();
        s.workspace_hide(target).unwrap();
    });
    let unchanged = move |s: &mut yambaru_wayland::Session| {
        let scene = s.workspace_scene().unwrap();
        let d = scene.desktop();
        assert_eq!(d.home(window), Some(home));
        assert_eq!(
            scene.control().owner(window).unwrap().placement.workspace,
            home
        );
        assert_eq!(pixel(s, 0, 160, 180), RED);
        assert_eq!(pixel(s, 1, 180, 270), GREEN);
    };
    // A locally hidden placement cannot be resurrected by a valid-looking
    // insertion over a different live tile.
    press(server, BTN_LEFT, 160., 240., 1);
    hover(server, 704., 240., 5);
    server.call(|s| {
        // The rejected ghost ends at physical x=336.
        assert_eq!(pixel(s, 1, 334, 180), INVALID);
        assert_eq!(pixel(s, 1, 336, 180), GREEN);
        assert_eq!(pixel(s, 1, 12, 672), pixel(s, 1, 180, 270));
    });
    release(server, BTN_LEFT, 6);
    server.call(unchanged);
    server.refresh(move |s| {
        s.workspace_unshare(window, "docs").unwrap();
        s.workspace_unhide(target).unwrap();
    });
    let guide = |s: &mut yambaru_wayland::Session| {
        assert_eq!(pixel(s, 1, 1, 180), GUIDE);
        let [r, g, b] = pixel(s, 1, 180, 270);
        assert_eq!(pixel(s, 1, 12, 672), [r, g, b]);
        assert!(
            r.abs_diff(140) <= 2 && g.abs_diff(115) <= 2 && b == 0,
            "55% red ghost over green: {r} {g} {b}"
        );
    };
    press(server, BTN_LEFT, 160., 240., 10);
    hover(server, 704., 240., 14);
    server.call(guide);
    server.refresh(|s| s.input(RemoveOutput(1)));
    server.refresh(move |s| assert_ne!(s.workspace_replug(1).unwrap(), dock));
    hover(server, 704., 240., 15);
    server.input(Button(BTN_LEFT, false, 16));
    server.call(unchanged);
    no_shell_edges(&mut app);
    no_shell_edges(&mut anchor);
    reset(&mut app);

    // A fresh grab on the replacement head must still succeed. Its left
    // insertion zone is independent of the source's logical scale.
    press(server, BTN_LEFT, 160., 240., 20);
    hover(server, 704., 240., 24);
    server.input(Button(RIGHT, true, 25));
    server.input(Button(RIGHT, false, 26));
    server.call(guide);
    server.call(move |s| {
        assert_eq!(
            s.workspace_scene().unwrap().desktop().home(window),
            Some(home)
        )
    });
    release(server, BTN_LEFT, 27);
    app.expect(Event::PreferredScale(180));
    server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        assert_eq!(scene.desktop().home(window), Some(destination));
        assert_eq!(scene.control().owner(window).unwrap().output, head(s, 1).0);
        assert_eq!(pixel(s, 1, 240, 270), RED);
        assert_eq!(pixel(s, 1, 720, 270), GREEN);
    });
    // The local reverse reorder changes positions, not home or scale.
    press(server, BTN_LEFT, 800., 240., 30);
    hover(server, 1216., 240., 34);
    server.call(|s| assert_eq!(pixel(s, 1, 958, 210), GUIDE));
    release(server, BTN_LEFT, 35);
    server.call(move |s| {
        assert_eq!(
            s.workspace_scene().unwrap().desktop().home(window),
            Some(destination)
        );
        assert_eq!(pixel(s, 1, 240, 270), GREEN);
        assert_eq!(pixel(s, 1, 720, 270), RED);
    });
    no_shell_edges(&mut app);
    no_shell_edges(&mut anchor);
    assert!(
        !app.pending
            .iter()
            .any(|e| matches!(e, Event::PreferredScale(_)))
    );
    server.input(Motion(1080., 240., 36));
    client_click(server, &mut app, 37);
    no_shell_edges(&mut anchor);
}
