use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_wayland::WorkspaceMode;

use self::View::{Fullscreen, Maximized, Normal, Simulated};
use super::{
    A, BLUE, BTN_LEFT, Button, Client, Event, GREEN, Key, Motion, RED, SHIFT, SUPER, Server,
    Surface, click, desktop, editor, keys, pair, pixel, reset, status, tap, window,
};
use crate::overview::ESC;

pub(super) const M: u32 = 50;
pub(super) const F: u32 = 33;
const O: u32 = 24;

pub(super) enum View {
    Normal(i32, i32),
    Maximized,
    Fullscreen,
    Simulated(i32, i32),
}

pub(super) fn accept(app: &mut Client, view: View) {
    // With no reservation the two sizes coincide. Require the wire flags and
    // paint a different frame so a retained maximize cannot pass as fullscreen.
    let (width, height, color) = match view {
        Normal(w, h) => (w, h, GREEN),
        Maximized => (640, 480, GREEN),
        Fullscreen => (640, 480, BLUE),
        Simulated(w, h) => (w, h, BLUE),
    };
    let Event::Configure { serial, .. } = app.take("view configure", |event| {
        matches!(*event, Event::Configure { width: w, height: h, .. } if (w, h) == (width, height))
    }) else {
        unreachable!()
    };
    assert_eq!(app.client.pending_configure(), Some(serial));
    assert_eq!(app.client.maximized(), matches!(view, Maximized));
    assert_eq!(
        app.client.fullscreen_configured(),
        matches!(view, Fullscreen | Simulated(..))
    );
    assert!(app.client.ack_configure());
    let id = app.client.commit_acked(width, height, color).unwrap();
    app.expect(Event::Frame(id));
}

pub(super) fn steady(app: &Client, focus: Surface) {
    assert_eq!(app.client.keyboard_focus(), Some(focus));
    assert!(
        !app.pending.iter().any(|e| matches!(
            e,
            Event::Configure { .. } | Event::KeyboardFocus(_) | Event::EnterKey(_) | Event::Close
        )),
        "unexpected feedback: {:?}",
        app.pending
    );
}

pub(super) fn toggle(server: &Server, app: &mut Client, code: u32, time: u32, view: View) {
    server.input(Key(SUPER, true, time));
    server.input(Key(code, true, time + 1));
    accept(app, view);
    // Repeat the down only once the new view could itself be toggled. Drop
    // Super first: the shortcut still owns its release.
    server.input(Key(code, true, time + 2));
    server.input(Key(SUPER, false, time + 3));
    server.input(Key(code, false, time + 4));
    keys(app, &[(SUPER, true, time), (SUPER, false, time + 3)]);
    steady(app, Surface::Toplevel);
}

// Unlike an XDG request, this must not change what fullscreen restores.
fn maximize_while_fullscreen(server: &Server, app: &mut Client, time: u32) {
    server.input(Key(SUPER, true, time));
    tap(server, M, time + 1);
    server.input(Key(SUPER, false, time + 3));
    keys(app, &[(SUPER, true, time), (SUPER, false, time + 3)]);
    steady(app, Surface::Toplevel);
    assert!(app.client.fullscreen_configured());
    assert!(!app.client.maximized());
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn keyboard_owner_returns_from_fullscreen_to_maximized_then_tiled() {
    desktop(
        "keyboard::actions::expansion::keyboard_owner_returns_from_fullscreen_to_maximized_then_tiled",
        |runtime, server| {
            let mut peer = window(runtime, server, 0, "Peer", RED);
            let mut app = editor(runtime, server, GREEN);
            peer.expect(Event::KeyboardFocus(false));
            reset(&mut peer);
            reset(&mut app);
            server.input(Motion(800., 240., 1));
            server.input(Motion(100., 240., 2));
            peer.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            let colors = || server.call(|s| [pixel(s, 0, 100, 120), pixel(s, 0, 540, 360)]);
            assert_eq!(colors(), [RED, GREEN]);
            toggle(server, &mut app, M, 3, Maximized);
            assert_eq!(colors(), [GREEN, GREEN]);
            toggle(server, &mut app, F, 8, Fullscreen);
            assert_eq!(colors(), [BLUE, BLUE]);

            maximize_while_fullscreen(server, &mut app, 13);
            assert_eq!(colors(), [BLUE, BLUE]);
            toggle(server, &mut app, F, 17, Maximized);
            assert_eq!(colors(), [GREEN, GREEN]);
            toggle(server, &mut app, M, 22, Normal(320, 480));
            assert_eq!(colors(), [RED, GREEN]);
            tap(server, A, 27);
            pair(&mut app, A, 27);
            keys(&mut peer, &[]);
            assert!(!peer.pending.iter().any(|e| matches!(e, Event::KeyboardFocus(_) | Event::EnterKey(_))));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn covered_maps_cannot_block_the_exit_shortcut_or_claim_focus_on_restore() {
    desktop(
        "keyboard::actions::expansion::covered_maps_cannot_block_the_exit_shortcut_or_claim_focus_on_restore",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            for (key, view, time) in [(M, Maximized, 1), (F, Fullscreen, 15)] {
                toggle(server, &mut app, key, time, view);
                let mut other = Client::configured(runtime, "Behind", 0, 0);
                assert!(other.client.ack_configure());
                let id = other.client.commit_acked(320, 480, RED).unwrap();
                other.sync();
                assert_eq!(other.client.keyboard_focus(), None);
                assert!(!other.pending.contains(&Event::Frame(id)));
                tap(server, A, time + 5);
                pair(&mut app, A, time + 5);
                toggle(server, &mut app, key, time + 7, Normal(320, 480));
                other.expect(Event::Frame(id));
                keys(&mut other, &[]);
                assert!(!other.pending.contains(&Event::KeyboardFocus(true)));
                server.call(|s| {
                    assert_eq!(pixel(s, 0, 100, 120), GREEN);
                    assert_eq!(pixel(s, 0, 540, 360), RED);
                });
                other.client.surface().attach(None, 0, 0);
                other.client.surface().commit();
                other.sync();
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn both_shortcuts_restore_the_existing_float() {
    desktop(
        "keyboard::actions::expansion::both_shortcuts_restore_the_existing_float",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            server.call(|s| {
                let owner = s.workspace_keyboard().unwrap().1.unwrap();
                let bounds = Rect {
                    origin: Point { x: 180, y: 100 },
                    size: Size::new(240, 180).unwrap(),
                };
                s.workspace_float(owner.placement, Some(bounds)).unwrap();
            });
            accept(&mut app, Normal(240, 180));
            let colors = || {
                server.call(|s| {
                    [(179, 180), (180, 100), (419, 279), (420, 180), (240, 280)]
                        .map(|(x, y)| pixel(s, 0, x, y))
                })
            };
            let float = colors();
            assert_eq!(&float[1..3], &[GREEN, GREEN]);
            assert_ne!(float[0], GREEN);
            assert_ne!(float[3], GREEN);
            assert_ne!(float[4], GREEN);
            toggle(server, &mut app, M, 1, Maximized);
            assert_eq!(colors(), [GREEN; 5]);
            toggle(server, &mut app, M, 6, Normal(240, 180));
            assert_eq!(colors(), float);
            toggle(server, &mut app, F, 11, Fullscreen);
            assert_eq!(colors(), [BLUE; 5]);
            maximize_while_fullscreen(server, &mut app, 16);
            toggle(server, &mut app, F, 20, Normal(240, 180));
            assert_eq!(colors(), float);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn inhibition_grabs_and_attached_focus_protect_the_root() {
    desktop(
        "keyboard::actions::expansion::inhibition_grabs_and_attached_focus_protect_the_root",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            server.input(Motion(80., 240., 1));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            server.input(Key(SUPER, true, 2));
            tap(server, M, 3);
            server.input(Key(F, true, 5));
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(F, false, 6));
            server.input(Key(SUPER, false, 7));
            keys(
                &mut app,
                &[
                    (SUPER, true, 2),
                    (M, true, 3),
                    (M, false, 4),
                    (F, true, 5),
                    (F, false, 6),
                    (SUPER, false, 7),
                ],
            );
            steady(&app, Surface::Toplevel);

            let blocked = |app: &mut Client, focus, time| {
                assert_eq!(app.client.keyboard_focus(), Some(focus));
                server.input(Key(SUPER, true, time));
                tap(server, M, time + 1);
                tap(server, F, time + 3);
                server.input(Key(SHIFT, true, time + 5));
                tap(server, F, time + 6);
                server.input(Key(SHIFT, false, time + 8));
                server.input(Key(SUPER, false, time + 9));
                keys(
                    app,
                    &[
                        (SUPER, true, time),
                        (SHIFT, true, time + 5),
                        (SHIFT, false, time + 8),
                        (SUPER, false, time + 9),
                    ],
                );
                tap(server, A, time + 10);
                pair(app, A, time + 10);
                steady(app, focus);
            };
            server.input(Button(BTN_LEFT, true, 8));
            app.left_button(true, 8);
            blocked(&mut app, Surface::Toplevel, 9);
            server.input(Button(BTN_LEFT, false, 21));
            app.left_button(false, 21);

            let dialog = app.client.show_dialog(None, false, (80, 80), BLUE).unwrap();
            app.expect(Event::Frame(dialog));
            click(server, 160., 22);
            reset(&mut app);
            blocked(&mut app, Surface::Dialog(dialog), 25);
            click(server, 60., 37);
            reset(&mut app);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
            app.client.set_modal(dialog).unwrap();
            app.expect(Event::KeyboardFocus(true));
            reset(&mut app);
            blocked(&mut app, Surface::Dialog(dialog), 40);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 160, 240), BLUE);
                assert_ne!(pixel(s, 0, 540, 240), GREEN);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn overview_exit_requires_a_fresh_presentation_and_press() {
    desktop(
        "keyboard::actions::expansion::overview_exit_requires_a_fresh_presentation_and_press",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            reset(&mut app);
            server.input(Key(SUPER, true, 1));
            server.refresh(|s| s.input(Key(O, true, 2)));
            assert_eq!(status(server, 0).mode, WorkspaceMode::Overview);
            server.input(Key(O, false, 3));
            server.refresh(|s| {
                s.input(Key(M, true, 4));
                s.input(Key(ESC, true, 5));
                // Escape has cancelled the preview but the ordinary owner
                // has not been presented again yet.
                s.input(Key(F, true, 6));
            });
            assert_eq!(status(server, 0).mode, WorkspaceMode::Idle);
            server.input(Key(ESC, false, 7));
            tap(server, M, 8);
            tap(server, F, 10);
            server.input(Key(SUPER, false, 12));
            keys(&mut app, &[(SUPER, true, 1), (SUPER, false, 12)]);
            steady(&app, Surface::Toplevel);
            toggle(server, &mut app, F, 13, Fullscreen);
            server.call(|s| assert_eq!(pixel(s, 0, 540, 240), BLUE));
        },
    );
}
