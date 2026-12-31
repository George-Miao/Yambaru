use std::path::Path;

use yambaru::TestInput::RemoveOutput;
use yambaru_core::{OutputId, WorkspaceId};
use yambaru_wayland::{InitialPlacement, PlacementRules, WorkspaceGroups, WorkspaceMode};

use super::super::{Client, click};
use super::{
    A, BLUE, Event, GREEN, Key, Motion, NINE, ONE, PAGE_DOWN, PAGE_UP, RED, SUPER, Server, TWO,
    bindings, change, desktop, editor, head, keys, pair, pixel, reset, tap,
};
use crate::{Phase, delta, end, frame, status, swipe};

pub(super) fn group(server: &Server, peer: Option<&str>) {
    let mut groups = WorkspaceGroups::default();
    if let Some(peer) = peer {
        groups
            .try_insert("Yambaru-0".into(), "Desk".into())
            .unwrap();
        groups.try_insert("Yambaru-1".into(), peer.into()).unwrap();
    }
    server.call(move |s| s.install_workspace_groups(groups));
}

pub(super) fn applications(runtime: &Path, server: &Server) -> [Client; 2] {
    bindings(server);
    server.input(Motion(160., 240., 1));
    let mut rules = PlacementRules::default();
    for (id, output) in [("test.dock", "Yambaru-1"), ("test.editor", "Yambaru-0")] {
        rules
            .try_insert(
                id.into(),
                InitialPlacement {
                    output: Some(output.into()),
                    new_workspace: false,
                    floating: false,
                },
            )
            .unwrap();
    }
    server.call(move |s| s.install_placement_rules(rules));
    let dock = Client::configured(runtime, "Dock", 320, 480);
    dock.client.set_app_id("test.dock");
    let mut dock = crate::map(dock, 1, BLUE);
    let mut first = editor(runtime, server, RED);
    reset(&mut dock);
    reset(&mut first);
    assert_eq!(dock.client.keyboard_focus(), None);
    [first, dock]
}

fn shown(server: &Server) -> [(OutputId, WorkspaceId); 2] {
    server.call(|s| {
        [0, 1].map(|id| {
            let (output, workspace) = head(s, id);
            assert_eq!(s.displayed_workspace(output).unwrap().0, workspace);
            (output, workspace)
        })
    })
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn numbers_clamp_in_both_directions() {
    desktop(
        "keyboard::actions::desktops::groups::numbers_clamp_in_both_directions",
        |runtime, server| {
            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            group(server, Some("Desk"));
            server.input(Motion(800., 240., 2));
            server.input(Key(SUPER, true, 3));
            change(server, TWO, 4);
            server.input(Key(SUPER, false, 6));
            first.expect(Event::KeyboardFocus(false));
            let tails = shown(server);
            for i in 0..2 {
                assert_ne!(tails[i], homes[i]);
            }
            let mut second = editor(runtime, server, GREEN);
            assert_eq!(shown(server), tails);
            server.input(Key(SUPER, true, 7));
            change(server, NINE, 8);
            second.expect(Event::KeyboardFocus(false));
            let third = shown(server);
            assert_ne!(third[0], tails[0]);
            assert_eq!(third[1], tails[1]);
            server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                assert_eq!(
                    d.list(homes[0].0).unwrap(),
                    &[homes[0].1, tails[0].1, third[0].1]
                );
                assert_eq!(d.list(homes[1].0).unwrap(), &[homes[1].1, tails[1].1]);
                assert_eq!(s.workspace_keyboard(), Some((homes[0].0, None)));
            });
            change(server, PAGE_UP, 10);
            assert_eq!(shown(server), tails);
            second.expect(Event::KeyboardFocus(true));
            change(server, ONE, 12);
            server.input(Key(SUPER, false, 14));
            assert_eq!(shown(server), homes);
            first.expect(Event::KeyboardFocus(true));
            server.call(|s| {
                assert_eq!(pixel(s, 0, 160, 240), RED);
                assert_eq!(pixel(s, 1, 120, 360), BLUE);
            });
            reset(&mut first);
            tap(server, A, 15);
            pair(&mut first, A, 15);
            keys(&mut dock, &[]);
            assert!(!dock.pending.contains(&Event::KeyboardFocus(true)));

            // From the shorter list, the same number resolves to position
            // two. The longer peer shows its second page, not its own tail.
            click(server, 800., 18);
            dock.expect(Event::KeyboardFocus(true));
            server.input(Key(SUPER, true, 22));
            change(server, NINE, 23);
            assert_eq!(shown(server), tails);
            server.call(move |s| {
                assert_eq!(pixel(s, 0, 160, 240), GREEN);
                assert_eq!(s.workspace_keyboard(), Some((homes[1].0, None)));
            });
            change(server, ONE, 25);
            server.input(Key(SUPER, false, 27));
            assert_eq!(shown(server), homes);
            dock.expect(Event::KeyboardFocus(false));
            dock.expect(Event::KeyboardFocus(true));
            reset(&mut dock);
            tap(server, A, 28);
            pair(&mut dock, A, 28);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn reload_waits_for_numbered_reselection() {
    desktop(
        "keyboard::actions::desktops::groups::reload_waits_for_numbered_reselection",
        |runtime, server| {
            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            group(server, Some("desk"));
            server.input(Key(SUPER, true, 3));
            change(server, PAGE_DOWN, 4);
            first.expect(Event::KeyboardFocus(false));
            let split = shown(server);
            assert_ne!(split[0], homes[0]);
            assert_eq!(split[1], homes[1]);
            group(server, Some("Desk"));
            assert_eq!(shown(server), split);
            change(server, TWO, 6);
            let both = shown(server);
            assert_eq!(both[0], split[0]);
            assert_ne!(both[1], homes[1]);
            group(server, None);
            change(server, ONE, 8);
            first.expect(Event::KeyboardFocus(true));
            assert_eq!(shown(server), [homes[0], both[1]]);
            group(server, Some("Desk"));
            reset(&mut first);
            change(server, ONE, 10);
            assert_eq!(shown(server), homes);
            server.input(Key(SUPER, false, 12));
            keys(&mut first, &[(SUPER, false, 12)]);
            assert!(!first.pending.contains(&Event::KeyboardFocus(false)));
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn only_confirmed_navigation_switches_peers() {
    desktop(
        "keyboard::actions::desktops::groups::only_confirmed_navigation_switches_peers",
        |runtime, server| {
            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            group(server, Some("Desk"));
            for (time, cancel) in [(3, true), (6, false)] {
                frame(
                    server,
                    [
                        swipe(1, Phase::Begin, time),
                        swipe(1, delta(0., -120.), time + 1),
                    ],
                );
                assert_eq!(status(server, 0).mode, WorkspaceMode::Switch);
                assert_eq!(status(server, 1).mode, WorkspaceMode::Idle);
                assert_eq!(shown(server), homes);
                server.call(|s| assert_eq!(pixel(s, 1, 120, 360), BLUE));
                frame(server, [swipe(1, end(cancel), time + 2)]);
                if cancel {
                    assert_eq!(shown(server), homes);
                }
            }
            let tails = shown(server);
            for i in 0..2 {
                assert_ne!(tails[i], homes[i]);
            }
            first.expect(Event::KeyboardFocus(false));
            server.input(Key(SUPER, true, 12));
            change(server, 24, 13);
            server.input(Key(SUPER, false, 15));
            assert_eq!(status(server, 0).mode, WorkspaceMode::Overview);
            change(server, 103, 16);
            assert_eq!(shown(server), tails);
            change(server, 28, 18);
            first.expect(Event::KeyboardFocus(true));
            assert_eq!(shown(server), homes);
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn rules_and_window_moves_are_local() {
    desktop(
        "keyboard::actions::desktops::groups::rules_and_window_moves_are_local",
        |runtime, server| {
            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            group(server, Some("Desk"));
            let mut rules = PlacementRules::default();
            rules
                .try_insert(
                    "test.editor".into(),
                    InitialPlacement {
                        output: None,
                        new_workspace: true,
                        floating: false,
                    },
                )
                .unwrap();
            server.call(move |s| s.install_placement_rules(rules));
            let mut app = editor(runtime, server, GREEN);
            first.expect(Event::KeyboardFocus(false));
            let placed = shown(server);
            assert_ne!(placed[0], homes[0]);
            assert_eq!(placed[1], homes[1]);
            // First align the peer to the second slot, then follow only the
            // focused window back to its neighbor on the first display.
            server.input(Key(SUPER, true, 4));
            change(server, TWO, 5);
            let aligned = shown(server);
            assert_ne!(aligned[1], homes[1]);
            change(server, super::BACKSLASH, 7);
            server.input(Key(SUPER, false, 9));
            assert_eq!(shown(server), [homes[0], aligned[1]]);
            reset(&mut app);
            tap(server, A, 11);
            pair(&mut app, A, 11);
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn replug_joins_the_next_switch() {
    desktop(
        "keyboard::actions::desktops::groups::replug_joins_the_next_switch",
        |runtime, server| {
            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            group(server, Some("Desk"));
            server.refresh(|s| s.input(RemoveOutput(1)));
            server.call(move |s| {
                assert_eq!(s.displayed_workspace(homes[1].0), None);
                let desktop = s.workspace_scene().unwrap().desktop();
                assert_eq!(desktop.output(homes[1].1), Some(homes[0].0));
            });
            server.input(Key(SUPER, true, 3));
            change(server, NINE, 4);
            first.expect(Event::KeyboardFocus(false));
            server.refresh(move |s| assert_ne!(s.workspace_replug(1).unwrap(), homes[1].0));
            let reconnected = shown(server);
            assert_ne!(reconnected[0], homes[0]);
            assert_eq!(reconnected[1].1, homes[1].1);
            server.call(|s| assert_eq!(pixel(s, 1, 120, 360), BLUE));
            change(server, TWO, 6);
            let tails = shown(server);
            assert_eq!(tails[0], reconnected[0]);
            assert_ne!(tails[1], reconnected[1]);
            change(server, PAGE_UP, 8);
            server.input(Key(SUPER, false, 10));
            first.expect(Event::KeyboardFocus(true));
            assert_eq!(shown(server), [homes[0], reconnected[1]]);
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn only_confirming_the_current_card_resyncs() {
    desktop(
        "keyboard::actions::desktops::groups::only_confirming_the_current_card_resyncs",
        |runtime, server| {
            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            server.input(Key(SUPER, true, 3));
            change(server, TWO, 4);
            first.expect(Event::KeyboardFocus(false));
            let split = shown(server);
            assert_ne!(split[0], homes[0]);
            assert_eq!(split[1], homes[1]);
            group(server, Some("Desk"));
            change(server, 24, 6);
            change(server, 1, 8);
            assert_eq!(shown(server), split);
            change(server, 24, 10);
            change(server, 28, 12);
            let both = shown(server);
            assert_eq!(both[0], split[0]);
            assert_ne!(both[1], homes[1]);
            change(server, ONE, 14);
            server.input(Key(SUPER, false, 16));
            assert_eq!(shown(server), homes);
            first.expect(Event::KeyboardFocus(true));
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn reselecting_by_pinch_retires_peer_focus() {
    desktop(
        "keyboard::actions::desktops::groups::reselecting_by_pinch_retires_peer_focus",
        |runtime, server| {
            use yambaru_wayland::native::Gesture;

            let [mut first, mut dock] = applications(runtime, server);
            let homes = shown(server);
            server.input(Key(SUPER, true, 3));
            change(server, TWO, 4);
            server.input(Key(SUPER, false, 6));
            first.expect(Event::KeyboardFocus(false));
            click(server, 800., 7);
            dock.expect(Event::KeyboardFocus(true));
            server.input(Key(SUPER, true, 11));
            change(server, TWO, 12);
            server.input(Key(SUPER, false, 14));
            dock.expect(Event::KeyboardFocus(false));
            let second = shown(server);
            let client = Client::configured(runtime, "Dock second", 320, 480);
            client.client.set_app_id("test.dock");
            let mut new_dock = crate::map(client, 1, GREEN);
            new_dock.expect(Event::KeyboardFocus(true));
            server.input(Key(SUPER, true, 16));
            change(server, ONE, 17);
            server.input(Key(SUPER, false, 19));
            new_dock.expect(Event::KeyboardFocus(false));
            dock.expect(Event::KeyboardFocus(true));
            assert_eq!(shown(server), [second[0], homes[1]]);
            group(server, Some("Desk"));
            server.input(Motion(160., 240., 20));
            let update = Phase::Update {
                delta: (0., 0.),
                scale: 0.75,
                rotation: 0.,
            };
            frame(
                server,
                [Phase::Begin, update, end(false)]
                    .into_iter()
                    .enumerate()
                    .map(|(i, phase)| crate::gesture(7, Gesture::Pinch, phase, 21 + i as u32)),
            );
            assert_eq!(status(server, 0).mode, WorkspaceMode::Overview);
            reset(&mut new_dock);
            change(server, 28, 25);
            assert_eq!(shown(server), second);
            dock.expect(Event::KeyboardFocus(false));
            server.call(move |s| assert_eq!(s.workspace_keyboard(), Some((second[0].0, None))));
            tap(server, A, 27);
            keys(&mut new_dock, &[]);
            assert!(!new_dock.pending.contains(&Event::KeyboardFocus(true)));
            click(server, 800., 30);
            new_dock.expect(Event::KeyboardFocus(true));
        },
    );
}
