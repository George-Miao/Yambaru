use super::grouping::columns;
use super::{
    A, Action, BLUE, Binding, Event, GREEN, Key, Match, Modifiers, Profile, RED, SHIFT, SUPER,
    Server, Trigger, change, desktop, head, install, keys, pair, pixel, reset, resize, resize_pair,
    tap, window,
};

fn bind(server: &Server, actions: impl IntoIterator<Item = (u32, Action)>) {
    let bindings = actions.into_iter().map(|(code, action)| Binding {
        key: Match::Code(code),
        modifiers: match action {
            Action::MoveColumnLeft | Action::MoveColumnRight => Modifiers {
                logo: true,
                shift: true,
                ..Modifiers::default()
            },
            _ => Modifiers::default(),
        },
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    });
    install(
        server,
        Profile {
            bindings: Some(bindings.collect()),
            ..Profile::default()
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn swap_and_column_boundaries_keep_the_keyboard_owner() {
    desktop(
        "keyboard::actions::columns::swap_and_column_boundaries_keep_the_keyboard_owner",
        |runtime, server| {
            bind(
                server,
                [
                    (105, Action::MoveColumnLeft),
                    (106, Action::MoveColumnRight),
                ],
            );
            let (mut left, mut right) = columns(runtime, server);
            let edges = || server.call(|s| [pixel(s, 0, 319, 240), pixel(s, 0, 320, 240)]);
            assert_eq!(edges(), [RED, GREEN]);
            server.input(Key(SUPER, true, 2));
            server.input(Key(SHIFT, true, 3));
            change(server, 105, 4);
            assert_eq!(edges(), [GREEN, RED]);
            // A second left at the boundary has no frame to wait for.
            tap(server, 105, 6);
            assert_eq!(edges(), [GREEN, RED]);
            change(server, 106, 8);
            assert_eq!(edges(), [RED, GREEN]);
            server.input(Key(SHIFT, false, 10));
            server.input(Key(SUPER, false, 11));
            keys(
                &mut right,
                &[
                    (SUPER, true, 2),
                    (SHIFT, true, 3),
                    (SHIFT, false, 10),
                    (SUPER, false, 11),
                ],
            );
            tap(server, A, 12);
            pair(&mut right, A, 12);
            keys(&mut left, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn endpoint_focus_reveals_the_requested_client_before_typing() {
    desktop(
        "keyboard::actions::columns::endpoint_focus_reveals_the_requested_client_before_typing",
        |runtime, server| {
            bind(
                server,
                [
                    (102, Action::FocusColumnFirst),
                    (107, Action::FocusColumnLast),
                ],
            );
            let (mut first, mut middle) = columns(runtime, server);
            let mut last = window(runtime, server, 0, "Last", BLUE);
            last.expect(Event::KeyboardFocus(true));
            reset(&mut first);
            reset(&mut middle);
            tap(server, 102, 2);
            first.expect(Event::KeyboardFocus(true));
            last.expect(Event::KeyboardFocus(false));
            server.call(|s| assert_eq!(pixel(s, 0, 240, 200), RED));
            tap(server, A, 4);
            pair(&mut first, A, 4);
            tap(server, 107, 6);
            first.expect(Event::KeyboardFocus(false));
            last.expect(Event::KeyboardFocus(true));
            server.call(|s| assert_eq!(pixel(s, 0, 400, 200), BLUE));
            tap(server, A, 8);
            pair(&mut last, A, 8);
            keys(&mut middle, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn resize_the_pair_then_center_its_painted_edges() {
    desktop(
        "keyboard::actions::columns::resize_the_pair_then_center_its_painted_edges",
        |runtime, server| {
            bind(
                server,
                [
                    (26, Action::ConsumeOrExpelLeft),
                    (13, Action::IncreaseColumnWidth),
                    (12, Action::DecreaseWindowHeight),
                    (46, Action::CenterColumn),
                ],
            );
            let (mut top, mut bottom) = columns(runtime, server);
            tap(server, 26, 2);
            resize_pair([(&mut top, RED, 240), (&mut bottom, GREEN, 240)]);
            tap(server, 13, 4);
            resize([(&mut top, RED, 384, 240), (&mut bottom, GREEN, 384, 240)]);
            tap(server, 12, 6);
            resize([(&mut top, RED, 384, 288), (&mut bottom, GREEN, 384, 192)]);
            change(server, 46, 8);
            server.call(|s| {
                for x in [128, 511] {
                    assert_eq!(pixel(s, 0, x, 287), RED);
                    assert_eq!(pixel(s, 0, x, 288), GREEN);
                }
                for x in [127, 512] {
                    assert!(![RED, GREEN].contains(&pixel(s, 0, x, 288)));
                }
            });
            tap(server, A, 10);
            pair(&mut bottom, A, 10);
            keys(&mut top, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn reorder_inside_the_stack_then_move_only_the_edge_row_to_the_tail() {
    desktop(
        "keyboard::actions::columns::reorder_inside_the_stack_then_move_only_the_edge_row_to_the_tail",
        |runtime, server| {
            bind(server, [
                (26, Action::ConsumeOrExpelLeft),
                (103, Action::MoveWindowUpOrToPreviousWorkspace),
                (108, Action::MoveWindowDownOrToNextWorkspace),
            ]);
            let (mut left, mut right) = columns(runtime, server);
            let (owner, tail) = server.call(|s| {
                let owner = s.workspace_keyboard().unwrap().1.unwrap();
                (owner, s.workspace_scene().unwrap().desktop().list(owner.output).unwrap()[1])
            });
            tap(server, 26, 2);
            resize_pair([(&mut left, RED, 240), (&mut right, GREEN, 240)]);
            let rows = || server.call(|s| [pixel(s, 0, 160, 239), pixel(s, 0, 160, 240)]);
            assert_eq!(rows(), [RED, GREEN]);
            change(server, 103, 4);
            assert_eq!(rows(), [GREEN, RED]);
            change(server, 108, 6);
            assert_eq!(rows(), [RED, GREEN]);
            server.call(move |s| assert_eq!(head(s, 0), (owner.output, owner.placement.workspace)));
            tap(server, 108, 8);
            resize([(&mut right, GREEN, 320, 480)]);
            left.take("old workspace", |e| matches!(e, Event::LeftOutput(_)));
            server.call(move |s| {
                assert_eq!(head(s, 0), (owner.output, tail));
                assert_eq!(s.workspace_scene().unwrap().desktop().home(owner.placement.window), Some(tail));
            });
            assert_eq!(rows(), [GREEN, GREEN]);
            tap(server, A, 10);
            pair(&mut right, A, 10);
            keys(&mut left, &[]);
        },
    );
}
