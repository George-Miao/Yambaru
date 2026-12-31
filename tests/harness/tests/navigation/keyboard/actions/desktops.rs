use std::num::NonZeroU16;

use yambaru_core::{Placement, Subscription};
use yambaru_wayland::{InitialPlacement, PlacementRules};

use super::grouping::{LEFT_BRACE, columns};
use super::{
    A, Action, BLUE, Binding, Event, GREEN, Key, Match, Modifiers, Motion, PAGE_DOWN, PAGE_UP,
    Profile, RED, SHIFT, SPACE, SUPER, Server, Surface, Trigger, change, desktop, editor, head,
    install, keys, pair, pixel, reset, resize, resize_pair, tap, window,
};

mod groups;
mod scratch;

const ONE: u32 = 2;
const TWO: u32 = 3;
const NINE: u32 = 10;
const CTRL: u32 = 29;
const U: u32 = 22;
const I: u32 = 23;
const J: u32 = 36;
const K: u32 = 37;
const BACKSLASH: u32 = 43;

fn bindings(server: &Server) {
    let mut profile = Profile::desktop();
    let bind = |key, shift, action| Binding {
        key,
        modifiers: Modifiers {
            logo: true,
            shift,
            ..Modifiers::default()
        },
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    };
    let first = NonZeroU16::MIN;
    let second = NonZeroU16::new(2).unwrap();
    let ninth = NonZeroU16::new(9).unwrap();
    let entries = profile.bindings.as_mut().unwrap();
    for entry in &mut *entries {
        match entry.action {
            Action::FocusUp => entry.action = Action::FocusUpOrPreviousWorkspace,
            Action::FocusDown => entry.action = Action::FocusDownOrNextWorkspace,
            _ => (),
        }
    }
    let column = |code, action| {
        let mut entry = bind(Match::Code(code), false, action);
        entry.modifiers.ctrl = true;
        entry
    };
    entries.extend([
        bind(Match::Code(I), false, Action::PreviousWorkspace),
        bind(Match::Code(U), false, Action::NextWorkspace),
        bind(Match::Code(ONE), false, Action::FocusWorkspace(first)),
        bind(Match::Code(TWO), false, Action::FocusWorkspace(second)),
        bind(Match::Code(NINE), false, Action::FocusWorkspace(ninth)),
        bind(Match::Code(K), false, Action::MoveWorkspaceUp),
        bind(Match::Code(J), false, Action::MoveWorkspaceDown),
        bind(
            Match::Code(BACKSLASH),
            false,
            Action::MoveToWorkspace(first),
        ),
        column(I, Action::MoveColumnToPreviousWorkspace),
        column(U, Action::MoveColumnToNextWorkspace),
        bind(Match::Code(ONE), true, Action::MoveColumnToWorkspace(first)),
        bind(
            Match::Code(NINE),
            true,
            Action::MoveColumnToWorkspace(ninth),
        ),
    ]);
    install(server, profile);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn letter_and_page_keys_stop_at_the_keyboard_heads_empty_tail() {
    desktop(
        "keyboard::actions::desktops::letter_and_page_keys_stop_at_the_keyboard_heads_empty_tail",
        |runtime, server| {
            bindings(server);
            let initial = server.call(|s| [head(s, 0), head(s, 1)]);
            server.input(Motion(160., 240., 1));
            server.input(Key(SUPER, true, 2));
            for (time, code) in [(3, I), (5, U), (7, PAGE_DOWN), (9, PAGE_UP)] {
                tap(server, code, time);
                server.call(move |s| {
                    for (index, (output, tail)) in initial.into_iter().enumerate() {
                        assert_eq!(head(s, index), (output, tail));
                        assert_eq!(
                            s.workspace_scene().unwrap().desktop().list(output).unwrap(),
                            &[tail]
                        );
                    }
                });
            }
            server.input(Key(SUPER, false, 11));

            // Unlike the lab, a desktop opens new clients on the keyboard
            // head unless an actual placement rule selects another display.
            let mut rules = PlacementRules::default();
            for (app, output) in [("test.dock", "Yambaru-1"), ("test.editor", "Yambaru-0")] {
                rules
                    .try_insert(
                        app.into(),
                        InitialPlacement {
                            output: Some(output.into()),
                            new_workspace: false,
                            floating: false,
                        },
                    )
                    .unwrap();
            }
            server.call(move |s| s.install_placement_rules(rules));
            let dock = super::Client::configured(runtime, "Dock", 320, 480);
            dock.client.set_app_id("test.dock");
            let mut dock = crate::map(dock, 1, BLUE);
            let mut first = editor(runtime, server, RED);
            // A rule can map the dock without ever giving it the keyboard.
            dock.sync();
            assert_eq!(dock.client.keyboard_focus(), None);
            server.input(Motion(800., 240., 12));
            // Initial placement can prune the empty source. Bind the return
            // assertion to the workspace the editor actually populated.
            let (output, home) = server.call(|s| head(s, 0));
            assert_eq!(output, initial[0].0);
            let tail = server
                .call(move |s| s.workspace_scene().unwrap().desktop().list(output).unwrap()[1]);
            server.input(Key(SUPER, true, 13));
            for (time, next, previous) in [(14, U, I), (20, PAGE_DOWN, PAGE_UP), (26, 108, 103)] {
                change(server, next, time);
                first.expect(Event::KeyboardFocus(false));
                tap(server, next, time + 2);
                server.call(move |s| {
                    assert_eq!(head(s, 0), (output, tail));
                    assert_eq!(s.workspace_keyboard(), Some((output, None)));
                    assert_ne!(pixel(s, 0, 160, 120), RED);
                    assert_eq!(head(s, 1), initial[1]);
                    assert_eq!(pixel(s, 1, 120, 360), BLUE);
                });
                change(server, previous, time + 4);
                first.expect(Event::KeyboardFocus(true));
                server.call(move |s| {
                    assert_eq!(head(s, 0), (output, home));
                    assert_eq!(pixel(s, 0, 160, 120), RED);
                });
            }
            server.input(Key(SUPER, false, 32));
            keys(&mut first, &[(SUPER, true, 13), (SUPER, false, 32)]);
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn numbers_follow_reorders_but_never_move_or_duplicate_the_tail() {
    desktop(
        "keyboard::actions::desktops::numbers_follow_reorders_but_never_move_or_duplicate_the_tail",
        |runtime, server| {
            bindings(server);
            let mut first = editor(runtime, server, RED);
            let (output, a) = server.call(|s| head(s, 0));
            server.input(Motion(800., 240., 1));
            server.input(Key(SUPER, true, 2));
            change(server, NINE, 3);
            first.expect(Event::KeyboardFocus(false));
            server.input(Key(SUPER, false, 5));
            let mut second = editor(runtime, server, GREEN);
            let (b, tail) = server.call(move |s| {
                let list = s.workspace_scene().unwrap().desktop().list(output).unwrap();
                let [_, b, tail] = *list else {
                    panic!("unexpected workspaces: {list:?}")
                };
                (b, tail)
            });
            let check = |active, order| {
                server.call(move |s| {
                    assert_eq!(head(s, 0), (output, active));
                    assert_eq!(s.displayed_workspace(output).unwrap().0, active);
                    assert_eq!(
                        s.workspace_scene().unwrap().desktop().list(output).unwrap(),
                        order
                    );
                })
            };
            server.input(Key(SUPER, true, 6));
            change(server, K, 7);
            check(b, [b, a, tail]);
            change(server, J, 9);
            tap(server, J, 11);
            check(b, [a, b, tail]);
            change(server, K, 13);
            change(server, NINE, 15);
            second.expect(Event::KeyboardFocus(false));
            tap(server, K, 17);
            check(tail, [b, a, tail]);
            change(server, ONE, 19);
            second.expect(Event::KeyboardFocus(true));
            change(server, TWO, 21);
            first.expect(Event::KeyboardFocus(true));
            check(a, [b, a, tail]);
            change(server, BACKSLASH, 23);
            server.input(Key(SUPER, false, 25));
            server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                let target = s.workspace_keyboard().unwrap().1.unwrap();
                assert_eq!(d.list(output).unwrap(), &[b, tail]);
                assert_eq!(d.home(target.placement.window), Some(b));
                assert_eq!(pixel(s, 0, 480, 120), RED);
            });
            reset(&mut first);
            tap(server, A, 26);
            pair(&mut first, A, 26);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_column_moves_in_row_order_or_stays_intact() {
    desktop(
        "keyboard::actions::desktops::a_column_moves_in_row_order_or_stays_intact",
        |runtime, server| {
            bindings(server);
            let _resident = window(runtime, server, 0, "Resident", BLUE);
            let (output, home, source) = server.call(|s| {
                let (output, home) = head(s, 0);
                (
                    output,
                    home,
                    s.workspace_scene().unwrap().desktop().list(output).unwrap()[1],
                )
            });
            server.refresh(move |s| s.workspace_activate(source).unwrap());
            let (mut top, mut bottom) = columns(runtime, server);
            server.input(Key(SUPER, true, 2));
            tap(server, LEFT_BRACE, 3);
            resize_pair([(&mut top, RED, 240), (&mut bottom, GREEN, 240)]);
            let (upper, lower) = server.call(move |s| {
                let mut rows = s.workspace_scene().unwrap().desktop().members(source);
                (rows.next().unwrap(), rows.next().unwrap())
            });
            let shared = Placement {
                window: lower,
                workspace: home,
            };
            server.refresh(move |s| {
                s.workspace_share(lower, "docs").unwrap();
                s.workspace_subscribe(home, "docs", Subscription::Saved)
                    .unwrap();
            });
            let check = |workspace, x| {
                server.call(move |s| {
                    let scene = s.workspace_scene().unwrap();
                    let d = scene.desktop();
                    assert_eq!(head(s, 0), (output, workspace));
                    assert_eq!(d.home(upper), Some(workspace));
                    assert_eq!(d.home(lower), Some(workspace));
                    assert!(d.tags(lower).eq(["docs"]));
                    let owner = s.workspace_keyboard().unwrap().1.unwrap();
                    assert_eq!(
                        owner.placement,
                        Placement {
                            window: lower,
                            workspace
                        }
                    );
                    assert_eq!(pixel(s, 0, x, 120), RED);
                    assert_eq!(pixel(s, 0, x, 360), GREEN);
                })
            };
            server.input(Key(CTRL, true, 5));
            tap(server, I, 6);
            check(source, 160);
            // A hide outlives the shared placement. Reject the entire move
            // even though the first row has a clear destination.
            server.refresh(move |s| {
                s.workspace_hide(shared).unwrap();
                s.workspace_unsubscribe(home, "docs").unwrap();
            });
            server.input(Key(CTRL, false, 8));
            server.input(Key(SHIFT, true, 9));
            tap(server, ONE, 10);
            check(source, 160);
            server.refresh(move |s| s.workspace_unhide(shared).unwrap());
            server.input(Key(SHIFT, false, 12));
            server.input(Key(CTRL, true, 13));
            for (time, code, ordinal, x) in [
                (14, I, 0, 480),
                (16, U, 1, 160),
                (20, ONE, 0, 480),
                (22, NINE, 1, 160),
            ] {
                if code == ONE {
                    server.input(Key(CTRL, false, 18));
                    server.input(Key(SHIFT, true, 19));
                }
                change(server, code, time);
                let workspace = server.call(move |s| {
                    let d = s.workspace_scene().unwrap().desktop();
                    let list = d.list(output).unwrap();
                    assert_eq!(list.len(), ordinal + 2);
                    assert_eq!(list[0], home);
                    assert_eq!(d.members(*list.last().unwrap()).next(), None);
                    list[ordinal]
                });
                check(workspace, x);
            }
            server.input(Key(SHIFT, false, 24));
            server.input(Key(SUPER, false, 25));
            keys(
                &mut bottom,
                &[
                    (SUPER, true, 2),
                    (CTRL, true, 5),
                    (CTRL, false, 8),
                    (SHIFT, true, 9),
                    (SHIFT, false, 12),
                    (CTRL, true, 13),
                    (CTRL, false, 18),
                    (SHIFT, true, 19),
                    (SHIFT, false, 24),
                    (SUPER, false, 25),
                ],
            );
            assert_eq!(bottom.client.keyboard_focus(), Some(Surface::Toplevel));
            tap(server, A, 26);
            pair(&mut bottom, A, 26);
            keys(&mut top, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_hidden_row_blocks_the_group_but_not_an_independent_float() {
    desktop(
        "keyboard::actions::desktops::a_hidden_row_blocks_the_group_but_not_an_independent_float",
        |runtime, server| {
            bindings(server);
            let (mut top, mut bottom) = columns(runtime, server);
            server.input(Key(SUPER, true, 2));
            tap(server, LEFT_BRACE, 3);
            resize_pair([(&mut top, RED, 240), (&mut bottom, GREEN, 240)]);
            let (owner, upper, tail) = server.call(|s| {
                let owner = s.workspace_keyboard().unwrap().1.unwrap();
                let d = s.workspace_scene().unwrap().desktop();
                let upper = d.members(owner.placement.workspace).next().unwrap();
                (owner, upper, d.list(owner.output).unwrap()[1])
            });
            let workspace = owner.placement.workspace;
            server.call(move |s| {
                s.workspace_hide(Placement {
                    window: upper,
                    workspace,
                })
                .unwrap()
            });
            resize([(&mut bottom, GREEN, 320, 480)]);
            top.take("hidden row", |e| matches!(e, Event::LeftOutput(_)));
            server.input(Key(SHIFT, true, 5));
            tap(server, NINE, 6);
            server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                assert_eq!(d.home(upper), Some(workspace));
                assert_eq!(d.home(owner.placement.window), Some(workspace));
                assert_eq!(s.workspace_keyboard().unwrap().1, Some(owner));
                assert_eq!(pixel(s, 0, 160, 120), GREEN);
            });

            tap(server, SPACE, 8);
            resize([(&mut bottom, GREEN, 320, 360)]);
            tap(server, NINE, 10);
            resize([(&mut bottom, GREEN, 320, 480)]);
            server.input(Key(SHIFT, false, 12));
            server.input(Key(SUPER, false, 13));
            server.call(move |s| {
                let d = s.workspace_scene().unwrap().desktop();
                assert_eq!(d.home(upper), Some(workspace));
                assert_eq!(d.home(owner.placement.window), Some(tail));
                assert_eq!(head(s, 0), (owner.output, tail));
                assert_eq!(pixel(s, 0, 160, 120), GREEN);
            });
            reset(&mut bottom);
            tap(server, A, 14);
            pair(&mut bottom, A, 14);
        },
    );
}
