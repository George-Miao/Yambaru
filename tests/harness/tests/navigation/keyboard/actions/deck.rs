use yambaru::TestInput::RemoveOutput;
use yambaru_core::layout::Mode;

use super::{
    A, Action, BLUE, Binding, Client, Event, GREEN, Key, Match, Modifiers, Motion, Path, Profile,
    RED, SPACE, SUPER, Server, Trigger, change, desktop, focus, head, install, keys, pair, pixel,
    reset, tap, window,
};

const D: u32 = 32;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;

fn toggle(server: &Server, app: &mut Client, code: u32, time: u32) {
    server.input(Key(SUPER, true, time));
    change(server, code, time + 1);
    server.input(Key(SUPER, false, time + 3));
    keys(app, &[(SUPER, true, time), (SUPER, false, time + 3)]);
}

fn deck(runtime: &Path, server: &Server) -> [Client; 3] {
    let mut profile = Profile::desktop();
    profile.bindings.as_mut().unwrap().push(Binding {
        key: Match::Code(D),
        modifiers: Modifiers {
            logo: true,
            ..Modifiers::default()
        },
        action: Action::ToggleDeck,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    });
    install(server, profile);
    let mut master = window(runtime, server, 0, "Master", RED);
    let mut first = window(runtime, server, 0, "First", GREEN);
    let mut last = window(runtime, server, 0, "Last", BLUE);
    last.expect(Event::KeyboardFocus(true));
    server.input(Motion(800., 240., 1));
    for client in [&mut master, &mut first, &mut last] {
        reset(client);
    }
    toggle(server, &mut last, D, 2);
    first.take("covered by the stack", |e| {
        matches!(e, Event::LeftOutput(_))
    });
    shown(server, BLUE);
    [master, first, last]
}

fn shown(server: &Server, color: [u8; 3]) {
    server.call(move |s| {
        let (output, workspace) = head(s, 0);
        assert_eq!(
            s.displayed_workspace(output),
            Some((workspace, Mode::Deck, false))
        );
        for y in [60, 420] {
            assert_eq!(pixel(s, 0, 160, y), RED);
            assert_eq!(pixel(s, 0, 480, y), color);
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_late_first_buffer_cannot_displace_the_selected_stack_member() {
    desktop(
        "keyboard::actions::deck::a_late_first_buffer_cannot_displace_the_selected_stack_member",
        |runtime, server| {
            let [mut master, mut first, mut last] = deck(runtime, server);
            first.client.request_frame().unwrap();
            first.sync();
            focus(server, &mut last, &mut master, LEFT, 6);
            shown(server, BLUE);
            focus(server, &mut master, &mut last, RIGHT, 12);
            keys(&mut first, &[]);
            assert!(
                !first
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::Frame(_) | Event::KeyboardFocus(_)))
            );

            // Insert after the last member without committing a buffer. A
            // mapped-only traversal must wrap past the proposal to First.
            let mut late = Client::configured(runtime, "Late", 320, 480);
            assert!(late.client.ack_configure());
            focus(server, &mut last, &mut first, DOWN, 18);
            first.expect(Event::Frame(0));
            let yellow = [255, 255, 0];
            let frame = late.client.commit_acked(320, 480, yellow).unwrap();
            late.sync();
            master.client.request_frame().unwrap();
            master.expect(Event::Frame(0));
            shown(server, GREEN);
            tap(server, A, 24);
            pair(&mut first, A, 24);
            keys(&mut late, &[]);
            assert!(
                !late
                    .pending
                    .iter()
                    .any(|e| matches!(e, Event::Frame(_) | Event::KeyboardFocus(_)))
            );
            focus(server, &mut first, &mut late, UP, 26);
            late.expect(Event::Frame(frame));
            shown(server, yellow);

            toggle(server, &mut late, SPACE, 32);
            server.call(|s| {
                let (output, workspace) = head(s, 0);
                assert_eq!(
                    s.displayed_workspace(output),
                    Some((workspace, Mode::Scroll, false))
                );
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn letterboxing_on_first_map_preserves_the_selected_tab_and_requests_a_usable_size() {
    desktop(
        "keyboard::actions::deck::letterboxing_on_first_map_preserves_the_selected_tab_and_requests_a_usable_size",
        |runtime, server| {
            let [_master, mut first, mut last] = deck(runtime, server);
            let mut wide = Client::configured(runtime, "Wide", 320, 480);
            assert!(wide.client.ack_configure());
            wide.client.shell().1.set_min_size(1600, 1);
            let yellow = [255, 255, 0];
            // Only empty letterboxing of the square buffer fits inside the
            // 320-wide clip. It must still receive a new size proposal.
            let empty = wide.client.commit_acked(480, 480, yellow).unwrap();
            wide.configure(1600, 480);
            assert!(wide.client.ack_configure());
            shown(server, BLUE);
            tap(server, A, 6);
            pair(&mut last, A, 6);
            keys(&mut first, &[]);
            assert!(!first.pending.contains(&Event::KeyboardFocus(true)));
            assert!(!wide.pending.contains(&Event::Frame(empty)));
            let painted = wide.client.commit_acked(1600, 480, yellow).unwrap();
            wide.sync();
            shown(server, BLUE);
            tap(server, A, 8);
            pair(&mut last, A, 8);
            keys(&mut wide, &[]);
            assert!(!wide.pending.contains(&Event::Frame(painted)));
            assert!(!wide.pending.contains(&Event::KeyboardFocus(true)));
            focus(server, &mut last, &mut wide, DOWN, 10);
            wide.expect(Event::Frame(painted));
            shown(server, yellow);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_first_buffer_behind_fullscreen_does_not_select_a_different_tab() {
    use super::expansion::{self, F, View};

    desktop(
        "keyboard::actions::deck::a_first_buffer_behind_fullscreen_does_not_select_a_different_tab",
        |runtime, server| {
            let [_master, _first, mut last] = deck(runtime, server);
            reset(&mut last);
            expansion::toggle(server, &mut last, F, 6, View::Fullscreen);
            let mut behind = Client::configured(runtime, "Behind", 0, 0);
            assert!(behind.client.ack_configure());
            let yellow = [255, 255, 0];
            let frame = behind.client.commit_acked(320, 480, yellow).unwrap();
            behind.sync();
            tap(server, A, 11);
            pair(&mut last, A, 11);
            expansion::toggle(server, &mut last, F, 13, View::Normal(320, 480));
            shown(server, GREEN);
            tap(server, A, 18);
            pair(&mut last, A, 18);
            keys(&mut behind, &[]);
            assert!(!behind.pending.contains(&Event::Frame(frame)));
            assert!(!behind.pending.contains(&Event::KeyboardFocus(true)));
            focus(server, &mut last, &mut behind, DOWN, 20);
            behind.expect(Event::Frame(frame));
            shown(server, yellow);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_reconnected_output_restores_the_selected_tab_not_the_last_client() {
    desktop(
        "keyboard::actions::deck::a_reconnected_output_restores_the_selected_tab_not_the_last_client",
        |runtime, server| {
            let [_master, mut first, mut last] = deck(runtime, server);
            focus(server, &mut last, &mut first, DOWN, 6);
            shown(server, GREEN);
            let (old, home) = server.call(|s| head(s, 0));
            server.refresh(|s| s.input(RemoveOutput(0)));
            first.expect(Event::KeyboardFocus(false));
            server.refresh(move |s| {
                assert_eq!(s.displayed_workspace(old), None);
                assert_eq!(s.workspace_scene().unwrap().desktop().output(home), s.workspace_output(1));
                assert_ne!(s.workspace_replug(0).unwrap(), old);
            });
            server.call(move |s| assert_eq!(head(s, 0).1, home));
            shown(server, GREEN);
            first.expect(Event::KeyboardFocus(true));
            tap(server, A, 12);
            pair(&mut first, A, 12);
            keys(&mut last, &[]);
            assert!(!last.pending.contains(&Event::KeyboardFocus(true)));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn reconnect_cannot_take_back_the_keyboard_from_a_surviving_head() {
    desktop(
        "keyboard::actions::deck::reconnect_cannot_take_back_the_keyboard_from_a_surviving_head",
        |runtime, server| {
            let [_master, _first, mut last] = deck(runtime, server);
            server.refresh(|s| s.input(RemoveOutput(0)));
            last.expect(Event::KeyboardFocus(false));
            let mut peer = window(runtime, server, 1, "Peer", GREEN);
            peer.expect(Event::KeyboardFocus(true));
            server.refresh(|s| {
                s.workspace_replug(0).unwrap();
            });
            shown(server, BLUE);
            tap(server, A, 8);
            pair(&mut peer, A, 8);
            keys(&mut last, &[]);
            assert!(!last.pending.contains(&Event::KeyboardFocus(true)));
        },
    );
}
