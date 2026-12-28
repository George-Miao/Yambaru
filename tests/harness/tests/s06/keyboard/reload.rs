use super::{
    A, CAPS, Client, Event, GREEN, Input, Key, Match, Profile, RED, SHIFT, Trigger, Y, Z, click,
    editor, idle_editor, install, keys, next_layout, pair, profile, run, send, tap, text,
};

const BUILTIN: u64 = 11;
const USB: u64 = 12;

fn edge(device: u64, code: u32, down: bool, time: u32) -> Input {
    Input::Key {
        device,
        code,
        down,
        time,
        cancelled: false,
    }
}

fn cancelled(device: u64, code: u32, time: u32) -> Input {
    Input::Key {
        device,
        code,
        down: false,
        time,
        cancelled: true,
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn ownership_survives_foreign_releases_and_transient_inhibition() {
    run(
        "keyboard::reload::ownership_survives_foreign_releases_and_transient_inhibition",
        |runtime, server| {
            install(
                server,
                profile(vec![next_layout(Match::Code(Z), Trigger::Release)]),
            );
            let mut app = editor(runtime, server, RED);
            send(
                server,
                [
                    edge(BUILTIN, SHIFT, true, 1),
                    edge(BUILTIN, SHIFT, true, 2),
                    edge(USB, SHIFT, true, 3),
                    cancelled(USB, SHIFT, 4),
                ],
            );
            keys(&mut app, &[(SHIFT, true, 1)]);
            text(&app, Y, "Y");
            send(
                server,
                [
                    edge(BUILTIN, SHIFT, false, 5),
                    edge(BUILTIN, Z, true, 6),
                    edge(USB, Z, false, 7),
                    Input::KeyRevoked {
                        device: USB,
                        code: Z,
                    },
                ],
            );
            keys(&mut app, &[(SHIFT, false, 5)]);
            text(&app, Y, "y");
            send(
                server,
                [edge(BUILTIN, Z, false, 8), cancelled(BUILTIN, Z, 9)],
            );
            keys(&mut app, &[]);
            text(&app, Y, "z");

            // Even a short-lived inhibitor must retire the latched action,
            // not turn its release into either a new action or a client up.
            server.input(Key(Z, true, 10));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.input(Key(Z, false, 11));
            keys(&mut app, &[]);
            text(&app, Y, "z");
            tap(server, Z, 12);
            keys(&mut app, &[]);
            text(&app, Y, "y");
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn lock_reload_waits_for_latched_level() {
    run(
        "keyboard::reload::lock_reload_waits_for_latched_level",
        |runtime, server| {
            let layout = |num_lock| Profile {
                variants: vec!["intl".into(), String::new()],
                options: vec!["lv3:caps_switch_latch".into(), "lv3:ralt_switch".into()],
                num_lock,
                ..profile(Vec::new())
            };
            install(server, layout(None));
            let mut app = editor(runtime, server, GREEN);
            const RIGHT_ALT: u32 = 100;
            const E: u32 = 18;
            const MOD5: u32 = 1 << 7;
            const NUM: u32 = 1 << 4;
            server.input(Key(RIGHT_ALT, true, 1));
            tap(server, CAPS, 2);
            server.input(Key(RIGHT_ALT, false, 4));
            keys(
                &mut app,
                &[
                    (RIGHT_ALT, true, 1),
                    (CAPS, true, 2),
                    (CAPS, false, 3),
                    (RIGHT_ALT, false, 4),
                ],
            );
            assert_eq!(masks(&app), (0, MOD5, 0));
            // No physical key is down, but the next key still owns the latch.
            install(server, layout(Some(true)));
            keys(&mut app, &[]);
            assert_eq!(masks(&app), (0, MOD5, 0));
            text(&app, E, "é");
            tap(server, E, 5);
            pair(&mut app, E, 5);
            assert_eq!(masks(&app), (0, 0, NUM));
            text(&app, E, "e");
        },
    );
}

fn masks(app: &Client) -> (u32, u32, u32) {
    app.pending
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Modifiers {
                depressed,
                latched,
                locked,
                ..
            } => Some((*depressed, *latched, *locked)),
            _ => None,
        })
        .expect("missing modifiers")
}

fn no_change(app: &mut Client) {
    assert!(
        !app.pending
            .iter()
            .any(|event| matches!(event, Event::Keymap | Event::RepeatInfo { .. })),
        "premature keyboard publication: {:?}",
        app.pending
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn publish_latest_map_after_last_release() {
    run(
        "keyboard::reload::publish_latest_map_after_last_release",
        |runtime, server| {
            let release = || next_layout(Match::Code(Z), Trigger::Release);
            install(server, profile(vec![release()]));
            let mut app = editor(runtime, server, RED);
            // Changing only bindings must not rematch an already consumed down.
            server.input(Key(Z, true, 1));
            install(server, profile(Vec::new()));
            server.input(Key(Z, false, 2));
            keys(&mut app, &[]);
            text(&app, Y, "z");
            tap(server, Z, 3);
            pair(&mut app, Z, 3);

            // Conversely, a new binding cannot steal an app's earlier press.
            server.input(Key(Z, true, 5));
            install(server, profile(vec![release()]));
            server.input(Key(Z, false, 6));
            pair(&mut app, Z, 5);
            text(&app, Y, "z");
            tap(server, Z, 7);
            keys(&mut app, &[]);
            text(&app, Y, "y");
            app.pending.clear();

            send(
                server,
                [edge(BUILTIN, SHIFT, true, 9), edge(USB, Y, true, 10)],
            );
            keys(&mut app, &[(SHIFT, true, 9), (Y, true, 10)]);
            text(&app, Y, "Y");
            let change = |layout: &str, rate| Profile {
                layouts: vec![layout.to_owned()],
                repeat_rate_hz: rate,
                repeat_delay_ms: 243,
                bindings: Some(Vec::new()),
                ..Profile::default()
            };
            install(server, change("fr", 20));
            install(server, change("de", 36));
            assert!(change("no-such-layout", 37).prepare().is_err());
            keys(&mut app, &[]);
            no_change(&mut app);
            send(server, [edge(BUILTIN, SHIFT, false, 11)]);
            keys(&mut app, &[(SHIFT, false, 11)]);
            no_change(&mut app);
            text(&app, Y, "y");
            send(server, [edge(USB, Y, false, 12)]);
            app.sync();
            let mut order = app
                .pending
                .iter()
                .filter(|e| matches!(e, Event::Key { .. } | Event::Keymap));
            assert!(
                matches!(
                    order.next(),
                    Some(Event::Key {
                        key: Y,
                        time: 12,
                        pressed: false,
                        ..
                    })
                ),
                "{:?}",
                app.pending
            );
            assert_eq!(order.next(), Some(&Event::Keymap));
            assert_eq!(order.next(), None);
            app.expect(Event::RepeatInfo {
                rate: 36,
                delay: 243,
            });
            app.expect(Event::Keymap);
            keys(&mut app, &[(Y, false, 12)]);
            no_change(&mut app);
            text(&app, Y, "z");
            tap(server, Z, 13);
            pair(&mut app, Z, 13);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn revoke_preserves_client_balance_not_shell_actions() {
    run(
        "keyboard::reload::revoke_preserves_client_balance_not_shell_actions",
        |runtime, server| {
            let mut repeated = next_layout(Match::Code(Y), Trigger::Repeat);
            repeated.cooldown_ms = 60_000;
            install(
                server,
                Profile {
                    repeat_delay_ms: 5000,
                    ..profile(vec![
                        next_layout(Match::Code(Z), Trigger::Release),
                        repeated,
                    ])
                },
            );
            let mut app = idle_editor(runtime, server);
            // The native seat already aggregates equal holders. Losing the
            // origin with another holder still down is not a logical up.
            send(
                server,
                [
                    edge(BUILTIN, A, true, 1),
                    edge(USB, Z, true, 2),
                    Input::KeyRevoked {
                        device: BUILTIN,
                        code: A,
                    },
                    Input::KeyRevoked {
                        device: USB,
                        code: Z,
                    },
                ],
            );
            keys(&mut app, &[(A, true, 1)]);
            text(&app, Y, "y");
            send(server, [cancelled(USB, Z, 3), cancelled(BUILTIN, A, 4)]);
            keys(&mut app, &[(A, false, 4)]);
            text(&app, Y, "y");
            send(
                server,
                [edge(BUILTIN, Z, true, 5), cancelled(BUILTIN, Z, 6)],
            );
            keys(&mut app, &[]);
            text(&app, Y, "y");
            send(server, [edge(USB, Z, true, 7), edge(USB, Z, false, 8)]);
            keys(&mut app, &[]);
            text(&app, Y, "z");

            send(server, [edge(USB, Y, true, 9)]);
            keys(&mut app, &[]);
            text(&app, Y, "y");
            assert!(server.call(|s| s.deadline().is_some()));
            send(
                server,
                [Input::KeyRevoked {
                    device: USB,
                    code: Y,
                }],
            );
            assert_eq!(server.call(|s| s.deadline()), None);
            send(
                server,
                [
                    cancelled(USB, Y, 10),
                    edge(USB, Y, true, 11),
                    edge(USB, Y, false, 12),
                ],
            );
            keys(&mut app, &[]);
            text(&app, Y, "y");
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn focus_enter_reports_only_forwarded_holds() {
    run(
        "keyboard::reload::focus_enter_reports_only_forwarded_holds",
        |runtime, server| {
            install(
                server,
                profile(vec![next_layout(Match::Code(Z), Trigger::Release)]),
            );
            let mut red = editor(runtime, server, RED);
            let mut green = editor(runtime, server, GREEN);
            red.expect(Event::KeyboardFocus(false));
            send(
                server,
                [
                    edge(BUILTIN, Z, true, 1),
                    edge(BUILTIN, SHIFT, true, 2),
                    edge(USB, A, true, 3),
                ],
            );
            keys(&mut green, &[(SHIFT, true, 2), (A, true, 3)]);
            click(server, 160., 4);
            green.expect(Event::KeyboardFocus(false));
            red.expect(Event::KeyboardFocus(true));
            red.sync();
            red.expect(Event::EnterKey(A));
            red.expect(Event::EnterKey(SHIFT));
            assert!(!red.pending.iter().any(|e| matches!(e, Event::EnterKey(_))));
            text(&red, Y, "Y");
            send(
                server,
                [
                    cancelled(BUILTIN, Z, 7),
                    cancelled(USB, A, 8),
                    edge(BUILTIN, SHIFT, false, 9),
                ],
            );
            keys(&mut red, &[(A, false, 8), (SHIFT, false, 9)]);
            text(&red, Y, "y");
            keys(&mut green, &[]);
            tap(server, Z, 10);
            keys(&mut red, &[]);
            text(&red, Y, "z");
        },
    );
}
