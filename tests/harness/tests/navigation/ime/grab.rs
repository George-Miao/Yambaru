use std::fs::File;
use std::os::unix::fs::FileExt;

use wayland_client::WEnum;
use wayland_client::protocol::wl_keyboard::{KeyState, KeymapFormat};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_keyboard_grab_v2::Event as Grab;
use yambaru::TestInput::Key;
use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::native::Event as Input;

use super::super::{overview, send, status};
use super::{
    Client, Event, GREEN, Provider, RED, Server, Text, deactivated, editor, edits, enable, left,
    method, provider, rejected, run,
};

fn received(app: &mut Client, expected: &[(bool, u32)]) {
    app.sync();
    let keys = app.pending.iter().filter_map(|event| match event {
        Event::Key {
            key: 30,
            pressed,
            time,
            ..
        } => Some((*pressed, *time)),
        Event::Key { .. } | Event::EnterKey(_) => panic!("unexpected application input {event:?}"),
        _ => None,
    });
    assert!(keys.eq(expected.iter().copied()), "{:?}", app.pending);
    app.pending.clear();
}

fn grabbed(ime: &mut Provider) -> Vec<Grab> {
    ime.sync().unwrap();
    ime.take_grab()
}

fn keys(events: &[Grab], expected: &[(bool, u32)]) {
    let keys = events.iter().filter_map(|event| match event {
        Grab::Key {
            key: 30,
            time,
            state: WEnum::Value(state),
            ..
        } => Some((*state == KeyState::Pressed, *time)),
        Grab::Key { .. } => panic!("unexpected method input {event:?}"),
        _ => None,
    });
    assert!(keys.eq(expected.iter().copied()), "{events:?}");
}

fn metadata(app: &Client, events: &[Grab], rate: i32, delay: i32) {
    let [
        Grab::Keymap {
            fd,
            size,
            format: WEnum::Value(KeymapFormat::XkbV1),
        },
        Grab::RepeatInfo {
            rate: hz,
            delay: ms,
        },
        ..,
    ] = events
    else {
        panic!("missing grab keyboard metadata: {events:?}");
    };
    assert_eq!((*hz, *ms), (rate, delay));
    let mut bytes = vec![0; *size as usize];
    File::from(fd.try_clone().unwrap())
        .read_exact_at(&mut bytes, 0)
        .unwrap();
    assert_eq!(
        bytes.strip_suffix(&[0]).unwrap_or(&bytes),
        app.client.keymap().unwrap().as_bytes()
    );
}

fn tap(server: &Server, time: u32) {
    server.input(Key(30, true, time));
    server.input(Key(30, false, time + 1));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn grabbed_release_precedes_new_map_even_on_unplug() {
    run(
        "ime::grab::grabbed_release_precedes_new_map_even_on_unplug",
        |runtime, server| {
            let mut ime = provider(server);
            let (mut app, text) = editor(runtime, server, RED);
            let grab = ime.grab();
            let initial = grabbed(&mut ime);
            metadata(&app, &initial, 25, 400);
            assert_eq!(initial.len(), 2, "inactive grab: {initial:?}");
            tap(server, 1);
            received(&mut app, &[(true, 1), (false, 2)]);
            assert!(grabbed(&mut ime).is_empty());
            enable(&mut app, &text, &mut ime);
            let activation = grabbed(&mut ime);
            assert!(
                matches!(activation.as_slice(), [Grab::Modifiers { group: 0, .. }]),
                "{activation:?}"
            );
            send(
                server,
                [Input::Key {
                    device: 11,
                    code: 30,
                    down: true,
                    time: 3,
                    cancelled: false,
                }],
            );
            keys(&grabbed(&mut ime), &[(true, 3)]);
            let prepared = Profile {
                layouts: vec!["de".into()],
                repeat_rate_hz: 37,
                repeat_delay_ms: 250,
                ..Profile::default()
            }
            .prepare()
            .unwrap();
            server.call(move |s| s.install_keyboard(prepared));
            send(
                server,
                [Input::KeyRevoked {
                    device: 11,
                    code: 30,
                }],
            );
            assert!(grabbed(&mut ime).is_empty());
            send(
                server,
                [Input::Key {
                    device: 11,
                    code: 30,
                    down: false,
                    time: 4,
                    cancelled: true,
                }],
            );
            let events = grabbed(&mut ime);
            keys(&events, &[(false, 4)]);
            assert!(
                matches!(events.first(), Some(Grab::Key { .. })),
                "{events:?}"
            );
            app.expect(Event::RepeatInfo {
                rate: 37,
                delay: 250,
            });
            metadata(&app, &events[1..], 37, 250);
            assert!(matches!(
                events.last(),
                Some(Grab::Modifiers { group: 0, .. })
            ));
            received(&mut app, &[]);

            server.input(Key(30, true, 5));
            keys(&grabbed(&mut ime), &[(true, 5)]);
            grab.release();
            ime.sync().unwrap();
            server.input(Key(30, false, 6));
            tap(server, 7);
            received(&mut app, &[(true, 7), (false, 8)]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn overview_jump_bypasses_the_active_grab() {
    run(
        "ime::grab::overview_jump_bypasses_the_active_grab",
        |runtime, server| {
            const ONE: u32 = 2;

            let mut ime = provider(server);
            let (mut app, text) = editor(runtime, server, RED);
            enable(&mut app, &text, &mut ime);
            let _grab = ime.grab();
            ime.sync().unwrap();
            tap(server, 1);
            keys(&grabbed(&mut ime), &[(true, 1), (false, 2)]);

            let start = status(server, 0);
            overview::shortcut(server, 3);
            // Super belongs to the grab, but the overview chord does not.
            let shortcut = grabbed(&mut ime);
            assert!(
                shortcut
                    .iter()
                    .all(|event| !matches!(event, Grab::Key { key, .. } if *key != 125)),
                "{shortcut:?}"
            );
            server.refresh(|s| s.input(Key(ONE, true, 7)));
            assert_eq!(status(server, 0), start);

            // The editor is interactive again before the held label repeats
            // and releases. Neither edge belongs to the provider or editor.
            server.input(Key(ONE, true, 8));
            server.input(Key(ONE, false, 9));
            tap(server, 10);
            keys(&grabbed(&mut ime), &[(true, 10), (false, 11)]);
            received(&mut app, &[]);
            assert!(method(&mut ime).is_empty());
            assert!(app.client.take_text().is_empty());

            ime.method().commit_string("a".into());
            ime.method().commit(1);
            let events = edits(&mut app, &mut ime);
            assert!(
                matches!(events.as_slice(), [Text::CommitString { text: Some(value) }, Text::Done { serial: 1 }] if value == "a"),
                "{events:?}"
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn blur_and_disconnect_retire_held_routes() {
    run(
        "ime::grab::blur_and_disconnect_retire_held_routes",
        |runtime, server| {
            let mut ime = provider(server);
            let (mut first, a) = editor(runtime, server, RED);
            enable(&mut first, &a, &mut ime);
            let _grab = ime.grab();
            let initial = grabbed(&mut ime);
            metadata(&first, &initial, 25, 400);
            server.input(Key(30, true, 1));
            keys(&grabbed(&mut ime), &[(true, 1)]);
            let (mut second, b) = editor(runtime, server, GREEN);
            left(&mut first);
            deactivated(&mut ime);
            enable(&mut second, &b, &mut ime);
            server.input(Key(30, false, 2));
            tap(server, 3);
            keys(&grabbed(&mut ime), &[(true, 3), (false, 4)]);
            received(&mut first, &[]);
            received(&mut second, &[]);

            server.input(Key(30, true, 5));
            keys(&grabbed(&mut ime), &[(true, 5)]);
            ime.method().commit_string("abandoned".into());
            ime.sync().unwrap();
            drop(ime);
            // Cross the session loop after dropping the peer, not just the
            // other client's socket. Its own sync can overtake the disconnect.
            server.call(|_| ());
            left(&mut second);
            rejected(server);
            server.input(Key(30, false, 6));
            tap(server, 7);
            received(&mut second, &[(true, 7), (false, 8)]);
            assert!(second.client.take_text().is_empty());
        },
    );
}
