use std::path::Path;
use std::process::Command;

use yambaru::TestInput::Button;
use yambaru_harness::Surface;
use yambaru_wayland::Session;
use yambaru_wayland::keyboard::Request;

use super::{
    A, Action, Binding, Client, Event, GREEN, Input, Key, Match, Modifiers, Motion, Profile, RED,
    SHIFT, SUPER, Server, Trigger, click, editor, install, keys, pair, pixel, run, send, tap, text,
    window,
};
use crate::{BLUE, BTN_LEFT, head, isolated, reset, server, status};

mod columns;
mod deck;
mod desktops;
mod expansion;
mod floating;
mod grid;
mod grouping;
mod master;
mod minimize;
mod monocle;
mod pin;
mod scratchpad;
mod simulated;
mod sizing;
mod split;
mod sticky;
mod tabs;
mod tags;
mod vertical;
mod zoom;

const Q: u32 = 16;
const ENTER: u32 = 28;
const SPACE: u32 = 57;
const PAGE_UP: u32 = 104;
const PAGE_DOWN: u32 = 109;

// Wait for a real frame when no client configure or focus event can serve
// as a presentation barrier. Do not use for no-op boundary keys.
pub(super) fn change(server: &Server, key: u32, time: u32) {
    server.refresh(move |s| s.input(Key(key, true, time)));
    server.input(Key(key, false, time + 1));
}

fn focus(server: &Server, from: &mut Client, to: &mut Client, arrow: u32, time: u32) {
    server.input(Key(SUPER, true, time));
    tap(server, arrow, time + 1);
    from.expect(Event::KeyboardFocus(false));
    to.expect(Event::KeyboardFocus(true));
    to.expect(Event::EnterKey(SUPER));
    server.input(Key(SUPER, false, time + 3));
    keys(to, &[(SUPER, false, time + 3)]);
    tap(server, A, time + 4);
    pair(to, A, time + 4);
    keys(from, &[(SUPER, true, time)]);
    assert_eq!(from.client.keyboard_focus(), None);
    assert_eq!(to.client.keyboard_focus(), Some(Surface::Toplevel));
}

fn request(server: &Server) -> Option<Request> {
    server.call(|s| s.take_desktop_request())
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn close_targets_only_the_uninhibited_keyboard_owner() {
    run(
        "keyboard::actions::close_targets_only_the_uninhibited_keyboard_owner",
        |runtime, server| {
            install(server, Profile::desktop());
            let mut peer = editor(runtime, server, RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            server.input(Motion(120., 240., 1));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            server.input(Key(SUPER, true, 2));
            tap(server, Q, 3);
            server.input(Key(SHIFT, true, 5));
            tap(server, Q, 6);
            server.input(Key(SHIFT, false, 8));
            keys(
                &mut app,
                &[
                    (SUPER, true, 2),
                    (Q, true, 3),
                    (Q, false, 4),
                    (SHIFT, true, 5),
                    (Q, true, 6),
                    (Q, false, 7),
                    (SHIFT, false, 8),
                ],
            );
            assert!(!app.pending.contains(&Event::Close));
            assert_eq!(request(server), None);

            // The pointer is over the other window. The focused client may
            // decline a close and must remain able to receive ordinary keys.
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(Q, true, 9));
            app.expect(Event::Close);
            server.input(Key(Q, true, 10));
            server.input(Key(SUPER, false, 11));
            server.input(Key(Q, false, 12));
            keys(&mut app, &[(SUPER, false, 11)]);
            tap(server, A, 13);
            pair(&mut app, A, 13);
            keys(&mut peer, &[]);
            for client in [&app, &peer] {
                assert!(!client.pending.contains(&Event::Close), "{}", client.name);
            }
            assert_eq!(request(server), None);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn empty_tail_can_launch_and_return_on_the_keyboard_output() {
    run(
        "keyboard::actions::empty_tail_can_launch_and_return_on_the_keyboard_output",
        |runtime, server| {
            install(server, Profile::desktop());
            let mut dock = window(runtime, server, 1, "Dock", BLUE);
            let mut app = editor(runtime, server, RED);
            dock.expect(Event::KeyboardFocus(false));
            server.input(Motion(800., 240., 1));
            dock.expect(Event::PointerEnter { x: 160., y: 240. });
            reset(&mut dock);
            server.input(Key(SUPER, true, 2));
            server.refresh(|s| {
                s.input(Key(PAGE_DOWN, true, 3));
                // A new command cannot use a destination not yet presented.
                s.input(Key(ENTER, true, 4));
            });
            server.input(Key(ENTER, false, 5));
            server.input(Key(PAGE_DOWN, false, 6));
            app.expect(Event::KeyboardFocus(false));
            app.take("left workspace", |e| matches!(e, Event::LeftOutput(_)));
            keys(&mut app, &[(SUPER, true, 2)]);
            assert_eq!(request(server), None);
            server.call(|s| {
                assert_ne!(pixel(s, 0, 160, 240), RED);
                // The 1.5x head paints the pointer at (240, 360).
                assert_eq!(pixel(s, 1, 120, 360), BLUE);
            });

            server.input(Key(ENTER, true, 7));
            assert!(matches!(request(server), Some(Request::Spawn(argv)) if *argv == ["foot"]));
            server.input(Key(ENTER, false, 8));
            server.refresh(|s| s.input(Key(PAGE_UP, true, 9)));
            app.output();
            app.expect(Event::KeyboardFocus(true));
            app.expect(Event::EnterKey(SUPER));
            server.input(Key(PAGE_UP, false, 10));
            server.input(Key(SUPER, false, 11));
            keys(&mut app, &[(SUPER, false, 11)]);
            assert!(!app.pending.iter().any(|e| matches!(e, Event::EnterKey(_))));
            tap(server, A, 12);
            pair(&mut app, A, 12);
            keys(&mut dock, &[]);
            assert!(
                !dock
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::LeftOutput(_)))
            );
            server.call(|s| assert_eq!(pixel(s, 0, 160, 240), RED));
            assert_eq!(request(server), None);
        },
    );
}

pub(crate) fn desktop(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                install(server, Profile::desktop());
                test(runtime, server);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn move_follows_the_keyboard_owner_to_the_tail_and_back() {
    desktop(
        "keyboard::actions::move_follows_the_keyboard_owner_to_the_tail_and_back",
        |runtime, server| {
            let mut left = window(runtime, server, 0, "Left", RED);
            let mut peer = window(runtime, server, 0, "Middle", BLUE);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut left);
            reset(&mut peer);
            let (source, tail) = server.call(|s| {
                let target = s.workspace_keyboard().unwrap().1.unwrap();
                let pages = s
                    .workspace_scene()
                    .unwrap()
                    .desktop()
                    .list(target.output)
                    .unwrap();
                (target, pages[1])
            });
            let home = source.placement.workspace;
            let id = source.placement.window;
            server.refresh(move |s| s.workspace_share(id, "docs").unwrap());
            server.input(Motion(300., 240., 1));
            server.input(Motion(100., 240., 2));
            peer.expect(Event::PointerFocus(Some(Surface::Toplevel)));

            let mut follow = |code, reverse, destination, time| {
                let before = status(server, 0);
                server.input(Key(SUPER, true, time));
                server.input(Key(SHIFT, true, time + 1));
                server.refresh(move |s| {
                    s.input(Key(code, true, time + 2));
                    // Neither the old owner nor the future placement can
                    // authorize another move or a client key in this batch.
                    s.input(Key(reverse, true, time + 3));
                    s.input(Key(A, true, time + 4));
                });
                let mut target = source;
                target.placement.workspace = destination;
                server.call(move |s| {
                    let d = s.workspace_scene().unwrap().desktop();
                    assert_eq!(d.home(id), Some(destination));
                    assert!(d.tags(id).eq(["docs"]));
                    assert_eq!(head(s, 0), (target.output, destination));
                    assert_eq!(s.workspace_keyboard(), Some((target.output, Some(target))));
                });
                // A second down after presentation cannot advance another
                // page. Releasing both modifiers first must not leak an up.
                server.input(Key(code, true, time + 5));
                server.input(Key(SHIFT, false, time + 6));
                server.input(Key(SUPER, false, time + 7));
                server.input(Key(code, false, time + 8));
                server.input(Key(reverse, false, time + 9));
                server.input(Key(A, false, time + 10));
                keys(
                    &mut app,
                    &[
                        (SUPER, true, time),
                        (SHIFT, true, time + 1),
                        (SHIFT, false, time + 6),
                        (SUPER, false, time + 7),
                    ],
                );
                assert_eq!(status(server, 0).switches, before.switches + 1);
                tap(server, A, time + 11);
                pair(&mut app, A, time + 11);
                text(&app, A, "a");
                assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::EnterKey(PAGE_UP | PAGE_DOWN | A)))
                );
            };
            follow(PAGE_DOWN, PAGE_UP, tail, 3);
            peer.take("peer stayed behind", |e| matches!(e, Event::LeftOutput(_)));
            let empty = server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                let pages = d.list(source.output).unwrap();
                assert_eq!(&pages[..2], &[home, tail]);
                assert_eq!(pages.len(), 3);
                assert_eq!(d.members(pages[2]).next(), None);
                assert!(d.members(tail).eq([id]));
                assert_eq!(pixel(s, 0, 200, 120), GREEN);
                pages[2]
            });

            // Pin the old strip at its left edge. A third column inserted
            // after the two residents needs a reveal before it can own input.
            server.refresh(move |s| s.workspace_pan(home, -1000).unwrap());
            server.input(Motion(800., 240., 16));
            follow(PAGE_UP, PAGE_DOWN, home, 17);
            server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                assert_eq!(d.list(source.output).unwrap(), &[home, empty]);
                assert_eq!(pixel(s, 0, 400, 120), GREEN);
            });
            for client in [&mut left, &mut peer] {
                keys(client, &[]);
                assert!(
                    !client
                        .pending
                        .iter()
                        .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::EnterKey(_)))
                );
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn move_keeps_the_focused_parent_until_a_dialog_becomes_modal() {
    desktop(
        "keyboard::actions::move_keeps_the_focused_parent_until_a_dialog_becomes_modal",
        |runtime, server| {
            let mut app = editor(runtime, server, RED);
            let child = app.client.show_dialog(None, false, (80, 80), BLUE).unwrap();
            app.expect(Event::Frame(child));
            click(server, 60., 1);
            reset(&mut app);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
            let start = status(server, 0);
            server.input(Key(SUPER, true, 4));
            server.input(Key(SHIFT, true, 5));
            server.refresh(|s| s.input(Key(PAGE_DOWN, true, 6)));
            server.input(Key(PAGE_DOWN, false, 7));
            server.input(Key(SHIFT, false, 8));
            server.input(Key(SUPER, false, 9));
            let moved = status(server, 0);
            assert_eq!(moved.switches, start.switches + 1);
            keys(
                &mut app,
                &[
                    (SUPER, true, 4),
                    (SHIFT, true, 5),
                    (SHIFT, false, 8),
                    (SUPER, false, 9),
                ],
            );
            tap(server, A, 10);
            pair(&mut app, A, 10);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
            assert!(
                !app.pending
                    .iter()
                    .any(|e| matches!(e, Event::KeyboardFocus(_)))
            );

            app.client.set_modal(child).unwrap();
            app.expect(Event::KeyboardFocus(true));
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(child)));
            server.input(Key(SUPER, true, 12));
            server.input(Key(SHIFT, true, 13));
            tap(server, PAGE_DOWN, 14);
            server.input(Key(SHIFT, false, 16));
            server.input(Key(SUPER, false, 17));
            keys(
                &mut app,
                &[
                    (SUPER, true, 12),
                    (SHIFT, true, 13),
                    (SHIFT, false, 16),
                    (SUPER, false, 17),
                ],
            );
            assert_eq!(status(server, 0), moved);
            tap(server, A, 18);
            pair(&mut app, A, 18);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(child)));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn move_respects_boundaries_inhibition_grabs_and_clear_focus() {
    desktop(
        "keyboard::actions::move_respects_boundaries_inhibition_grabs_and_clear_focus",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            let start = status(server, 0);
            let source = server.call(|s| s.workspace_keyboard().unwrap().1.unwrap());
            let unchanged = |app: &mut Client, focused: bool| {
                app.sync();
                assert_eq!(status(server, 0), start);
                server.call(move |s| {
                    let d = s.workspace_scene().unwrap().desktop();
                    assert_eq!(
                        d.home(source.placement.window),
                        Some(source.placement.workspace)
                    );
                    assert_eq!(
                        s.workspace_keyboard().and_then(|(_, t)| t),
                        focused.then_some(source)
                    );
                });
                assert_eq!(
                    app.client.keyboard_focus(),
                    focused.then_some(Surface::Toplevel)
                );
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::KeyboardFocus(_) | Event::EnterKey(_)))
                );
            };
            server.input(Motion(160., 240., 1));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            server.input(Key(SUPER, true, 2));
            server.input(Key(SHIFT, true, 3));
            server.input(Key(PAGE_DOWN, true, 4));
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(PAGE_DOWN, false, 5));
            // The first page has no predecessor. Do not wrap into the tail.
            tap(server, PAGE_UP, 6);
            server.input(Key(SHIFT, false, 8));
            server.input(Key(SUPER, false, 9));
            keys(
                &mut app,
                &[
                    (SUPER, true, 2),
                    (SHIFT, true, 3),
                    (PAGE_DOWN, true, 4),
                    (PAGE_DOWN, false, 5),
                    (SHIFT, false, 8),
                    (SUPER, false, 9),
                ],
            );
            unchanged(&mut app, true);

            server.input(Button(BTN_LEFT, true, 10));
            app.left_button(true, 10);
            server.input(Key(SUPER, true, 11));
            server.input(Key(SHIFT, true, 12));
            server.input(Key(PAGE_DOWN, true, 13));
            server.input(Button(BTN_LEFT, false, 14));
            app.left_button(false, 14);
            server.input(Key(PAGE_DOWN, false, 15));
            server.input(Key(SHIFT, false, 16));
            server.input(Key(SUPER, false, 17));
            keys(
                &mut app,
                &[
                    (SUPER, true, 11),
                    (SHIFT, true, 12),
                    (SHIFT, false, 16),
                    (SUPER, false, 17),
                ],
            );
            tap(server, A, 18);
            pair(&mut app, A, 18);
            unchanged(&mut app, true);

            // A background click clears authority. Hovering the old owner
            // does not restore it, even though it remains on screen.
            click(server, 530., 20);
            app.expect(Event::KeyboardFocus(false));
            server.input(Motion(160., 240., 23));
            server.input(Key(SUPER, true, 24));
            server.input(Key(SHIFT, true, 25));
            tap(server, PAGE_DOWN, 26);
            server.input(Key(SHIFT, false, 28));
            server.input(Key(SUPER, false, 29));
            tap(server, A, 30);
            keys(&mut app, &[]);
            unchanged(&mut app, false);
        },
    );
}

fn resize_pair(windows: [(&mut Client, [u8; 3], i32); 2]) {
    resize_tiles(320, windows);
}

fn resize_tiles(width: i32, windows: [(&mut Client, [u8; 3], i32); 2]) {
    resize(windows.map(|(app, color, height)| (app, color, width, height)));
}

// Submit all resizes before waiting for any frame. A configure alone
// does not show what the user actually saw.
fn resize<const N: usize>(windows: [(&mut Client, [u8; 3], i32, i32); N]) {
    let frames = windows.map(|(app, color, width, height)| {
        // A client re-entering the strip can have an older activation
        // configure with the same dimensions. Only ack the matching serial.
        loop {
            let Event::Configure { serial, .. } = app.take("tile resize", |event| {
                matches!(*event, Event::Configure { width: w, height: h, .. }
                     if (w, h) == (width, height))
            }) else {
                unreachable!()
            };
            if app.client.pending_configure() == Some(serial) {
                break;
            }
        }
        assert!(!app.client.maximized());
        assert!(!app.client.fullscreen_configured());
        assert!(app.client.ack_configure());
        let id = app.client.commit_acked(width, height, color).unwrap();
        (app, id)
    });
    for (app, id) in frames {
        app.expect(Event::Frame(id));
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn toggle_stacks_clients_then_restores_the_scrolled_strip() {
    run(
        "keyboard::actions::toggle_stacks_clients_then_restores_the_scrolled_strip",
        |runtime, server| {
            install(server, Profile::desktop());
            let _left = window(runtime, server, 0, "Left", RED);
            let mut middle = window(runtime, server, 0, "Middle", GREEN);
            let mut right = window(runtime, server, 0, "Right", BLUE);
            right.expect(Event::KeyboardFocus(true));
            reset(&mut middle);
            reset(&mut right);
            let colors = || {
                server
                    .call(|s| [(100, 120), (400, 120), (400, 360)].map(|(x, y)| pixel(s, 0, x, y)))
            };
            let strip = colors();
            assert_eq!(strip, [GREEN, BLUE, BLUE]);
            server.input(Key(SUPER, true, 1));
            for (time, height, expected) in [(2, 240, [RED, GREEN, BLUE]), (4, 480, strip)] {
                tap(server, SPACE, time);
                resize_pair([(&mut middle, GREEN, height), (&mut right, BLUE, height)]);
                assert_eq!(colors(), expected);
            }
            server.input(Key(SUPER, false, 6));
            keys(&mut right, &[(SUPER, true, 1), (SUPER, false, 6)]);
            keys(&mut middle, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn release_preserves_argv_but_not_revoked_authority() {
    run(
        "keyboard::actions::release_preserves_argv_but_not_revoked_authority",
        |runtime, server| {
            let bind = |action| Profile {
                bindings: Some(vec![Binding {
                    key: Match::Code(ENTER),
                    modifiers: Modifiers::default(),
                    action,
                    trigger: Trigger::Release,
                    cooldown_ms: 0,
                    label: None,
                }]),
                ..Profile::default()
            };
            let argv = ["foot", "--title", "one two", "$HOME"];
            install(server, Profile::desktop());
            let mut app = editor(runtime, server, GREEN);
            // Publishing a release binding must not steal an application's
            // ordinary Return press, or turn a disconnect into a launch.
            server.input(Key(ENTER, true, 1));
            install(server, bind(Action::Spawn(argv.map(String::from).into())));
            server.input(Key(ENTER, false, 2));
            pair(&mut app, ENTER, 1);
            send(
                server,
                [true, false].map(|down| Input::Key {
                    device: 7,
                    code: ENTER,
                    down,
                    time: if down { 3 } else { 4 },
                    cancelled: !down,
                }),
            );
            assert_eq!(request(server), None);
            server.input(Key(ENTER, true, 5));
            install(server, bind(Action::Quit));
            assert_eq!(request(server), None);
            server.input(Key(ENTER, false, 6));
            assert!(matches!(request(server), Some(Request::Spawn(command)) if *command == argv));
            keys(&mut app, &[]);

            // Revoking shortcut authority even briefly retires the pending
            // quit. Neither its action nor an orphan key-up may escape.
            server.input(Key(ENTER, true, 7));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(ENTER, false, 8));
            keys(&mut app, &[]);
            assert_eq!(request(server), None);
            server.input(Key(ENTER, true, 9));
            assert_eq!(request(server), None);
            server.input(Key(ENTER, false, 10));
            assert_eq!(request(server), Some(Request::Quit));
            assert_eq!(request(server), None);
            keys(&mut app, &[]);
        },
    );
}
