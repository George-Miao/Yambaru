use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::Path;

use wayland_client::{Connection, WEnum};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ChangeCause, ContentHint, ContentPurpose, Event as Text, ZwpTextInputV3,
};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event as Method;
use yambaru_harness::ime::Provider;

use super::{Client, Event, GREEN, RED, Server, run, window};

mod grab;
mod popup;

fn provider(server: &Server) -> Provider {
    let (stream, peer) = UnixStream::pair().unwrap();
    server.call(move |s| s.admit_input_method(stream)).unwrap();
    Provider::connect(Connection::from_socket(peer).unwrap()).unwrap()
}

fn rejected(server: &Server) {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let error = server
        .call(move |s| s.admit_input_method(stream))
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
}

fn editor(runtime: &Path, server: &Server, color: [u8; 3]) -> (Client, ZwpTextInputV3) {
    let mut app = window(runtime, server, 0, "Editor", color);
    app.expect(Event::KeyboardFocus(true));
    assert!(!app.client.input_method_advertised());
    let text = app.client.text_input().unwrap();
    entered(&mut app);
    (app, text)
}

fn entered(app: &mut Client) {
    app.sync();
    let events = app.client.take_text();
    assert!(
        matches!(events.as_slice(), [Text::Enter { surface }] if surface == app.client.surface()),
        "{events:?}"
    );
}

fn left(app: &mut Client) {
    app.sync();
    let events = app.client.take_text();
    assert!(
        matches!(events.as_slice(), [Text::Leave { surface }] if surface == app.client.surface()),
        "{events:?}"
    );
}

fn edits(app: &mut Client, provider: &mut Provider) -> Vec<Text> {
    provider.sync().unwrap();
    app.sync();
    app.client.take_text()
}

fn method(provider: &mut Provider) -> Vec<Method> {
    provider.sync().unwrap();
    provider
        .take_method()
        .into_iter()
        .map(|(object, event)| {
            assert_eq!(&object, provider.method());
            event
        })
        .collect()
}

fn enable(app: &mut Client, text: &ZwpTextInputV3, provider: &mut Provider) {
    commit_enable(app, text);
    activated(provider);
}

fn commit_enable(app: &mut Client, text: &ZwpTextInputV3) {
    text.enable();
    text.set_cursor_rectangle(32, 24, 1, 12);
    text.commit();
    app.sync();
}

fn activated(provider: &mut Provider) {
    let events = method(provider);
    assert!(
        matches!(events.as_slice(), [Method::Activate, Method::Done]),
        "{events:?}"
    );
}

fn deactivated(provider: &mut Provider) {
    let events = method(provider);
    assert!(
        matches!(events.as_slice(), [Method::Deactivate, Method::Done]),
        "{events:?}"
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn private_method_and_editor_commit_independently() {
    run(
        "ime::private_method_and_editor_commit_independently",
        compose,
    );
}

fn compose(runtime: &Path, server: &Server) {
    let mut ime = provider(server);
    rejected(server);
    let duplicate = ime.duplicate();
    ime.sync().unwrap();
    let events = ime.take_method();
    assert!(
        matches!(events.as_slice(), [(rejected, Method::Unavailable)] if *rejected == duplicate),
        "{events:?}"
    );
    duplicate.destroy();

    let (mut app, text) = editor(runtime, server, RED);
    // A commit before enable advances only the application counter. The
    // provider must see neither pending context nor a premature activation.
    text.commit();
    text.enable();
    text.set_surrounding_text("あい。".into(), 6, 3);
    text.set_text_change_cause(ChangeCause::Other);
    text.set_content_type(ContentHint::Completion, ContentPurpose::Normal);
    text.set_cursor_rectangle(32, 24, 1, 12);
    app.sync();
    assert!(method(&mut ime).is_empty());
    text.commit();
    app.sync();
    let events = method(&mut ime);
    assert!(
        matches!(events.as_slice(), [
        Method::Activate,
        Method::SurroundingText { text, cursor: 6, anchor: 3 },
        Method::TextChangeCause { cause: WEnum::Value(ChangeCause::Other) },
        Method::ContentType { hint: WEnum::Value(ContentHint::Completion), purpose: WEnum::Value(ContentPurpose::Normal) },
        Method::Done,
    ] if text == "あい。"),
        "{events:?}"
    );

    ime.method().set_preedit_string("にほん".into(), 9, 9);
    assert!(edits(&mut app, &mut ime).is_empty());
    ime.method().commit(1);
    let events = edits(&mut app, &mut ime);
    assert!(
        matches!(events.as_slice(), [Text::PreeditString { text: Some(value), cursor_begin: 9, cursor_end: 9 }, Text::Done { serial: 2 }] if value == "にほん"),
        "{events:?}"
    );

    text.set_cursor_rectangle(48, 24, 1, 12);
    text.commit();
    app.sync();
    assert!(matches!(method(&mut ime).as_slice(), [Method::Done]));
    // An edit racing a cursor update in this activation still applies.
    // The editor's done counter counts all of its commits.
    ime.method().commit_string("遅".into());
    ime.method().commit(1);
    let events = edits(&mut app, &mut ime);
    assert!(
        matches!(events.as_slice(), [Text::CommitString { text: Some(value) }, Text::Done { serial: 3 }] if value == "遅"),
        "{events:?}"
    );
    ime.method().commit_string("future".into());
    ime.method().delete_surrounding_text(6, 0);
    ime.method().commit(3);
    assert!(edits(&mut app, &mut ime).is_empty());
    ime.method().commit(2);
    assert!(matches!(
        edits(&mut app, &mut ime).as_slice(),
        [Text::Done { serial: 3 }]
    ));
    ime.method().delete_surrounding_text(3, 0);
    ime.method().commit_string("日本".into());
    assert!(edits(&mut app, &mut ime).is_empty());
    ime.method().commit(2);
    let events = edits(&mut app, &mut ime);
    assert!(
        matches!(events.as_slice(), [Text::DeleteSurroundingText { before_length: 3, after_length: 0 }, Text::CommitString { text: Some(value) }, Text::Done { serial: 3 }] if value == "日本"),
        "{events:?}"
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn pending_edits_belong_to_one_activation() {
    run(
        "ime::pending_edits_belong_to_one_activation",
        |runtime, server| {
            let mut ime = provider(server);
            let (mut first, a) = editor(runtime, server, RED);
            enable(&mut first, &a, &mut ime);
            ime.method().commit_string("previous activation".into());
            ime.sync().unwrap();
            a.disable();
            first.sync();
            assert!(method(&mut ime).is_empty());
            a.commit();
            first.sync();
            deactivated(&mut ime);
            enable(&mut first, &a, &mut ime);
            ime.method().commit(3);
            assert!(matches!(
                edits(&mut first, &mut ime).as_slice(),
                [Text::Done { serial: 3 }]
            ));

            ime.method().set_preedit_string("old".into(), 3, 3);
            ime.sync().unwrap();
            let (mut second, b) = editor(runtime, server, GREEN);
            left(&mut first);
            deactivated(&mut ime);
            enable(&mut second, &b, &mut ime);
            ime.method().commit(5);
            assert!(matches!(
                edits(&mut second, &mut ime).as_slice(),
                [Text::Done { serial: 1 }]
            ));
            ime.method().commit_string("stale".into());
            ime.method().commit(3);
            assert!(edits(&mut second, &mut ime).is_empty());
            ime.method().commit_string("新".into());
            ime.method().commit(5);
            let events = edits(&mut second, &mut ime);
            assert!(
                matches!(events.as_slice(), [Text::CommitString { text: Some(value) }, Text::Done { serial: 1 }] if value == "新"),
                "{events:?}"
            );
            assert!(edits(&mut first, &mut ime).is_empty());
        },
    );
}
