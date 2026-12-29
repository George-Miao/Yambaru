use std::path::Path;
use std::process::Command;

use support::{BTN_LEFT, Client, Input, isolated, session};
use yambaru::TestInput::{Button, Motion};
use yambaru::{Backend, Driver};
use yambaru_harness::ClientEvent as Event;

mod support;

#[test]
#[ignore = "requires an isolated Wayland session; run cargo xtask input"]
fn interactive_move() {
    isolated(
        "interactive_move",
        |_, exe| Command::new(exe),
        |runtime| {
            session(runtime, Driver::Auto, Backend::Headless, |input| {
                drag(runtime, input);
            });
        },
    );
}

fn drag(runtime: &Path, input: &Input) {
    let mut a = Client::new(runtime, "A");
    a.present(220, 160);
    a.expect(Event::KeyboardFocus(true));
    let mut b = Client::new(runtime, "B");
    b.present(220, 160);
    b.expect(Event::KeyboardFocus(true));
    assert_ne!(a.output(), b.output());
    input.send(Motion(740.0, 150.0, 1));
    b.expect(Event::PointerEnter { x: 100.0, y: 150.0 });
    input.send(Motion(85.0, 65.0, 2));
    a.expect(Event::PointerEnter { x: 85.0, y: 65.0 });
    input.send(Button(BTN_LEFT, true, 3));
    let stale = a.left_button(true, 3);
    a.expect(Event::KeyboardFocus(true));
    input.send(Button(BTN_LEFT, false, 4));
    a.left_button(false, 4);
    a.pending
        .retain(|event| !matches!(event, Event::PointerFocus(_)));

    // The press and first motion can arrive before the client requests a move.
    input.send(Button(BTN_LEFT, true, 5));
    input.send(Motion(91.0, 70.0, 5));
    let live = a.left_button(true, 5);
    a.expect(Event::Motion { x: 91.0, y: 70.0 });
    assert_ne!(live, stale);

    // Neither a past press nor the right serial on a foreign connection can
    // take the grab. Sync the requesting connection before testing each one.
    a.client.request_move(stale).unwrap();
    a.sync();
    input.send(Motion(94.0, 72.0, 6));
    a.expect(Event::Motion { x: 94.0, y: 72.0 });
    b.client.request_move(live).unwrap();
    b.sync();
    input.send(Motion(96.0, 76.0, 7));
    a.expect(Event::Motion { x: 96.0, y: 76.0 });
    assert!(!a.pending.contains(&Event::PointerFocus(None)));

    a.client.request_move(live).unwrap();
    a.sync();
    input.send(Motion(285.0, 175.0, 8));
    a.expect(Event::PointerFocus(None));
    a.present(220, 160);
    input.send(Button(BTN_LEFT, false, 9));
    // The new position is outside A's old bounds. Its local offset must be
    // measured from the press, not the later point when the request arrived.
    a.expect(Event::PointerEnter { x: 85.0, y: 65.0 });
    input.send(Motion(287.0, 176.0, 10));
    a.expect(Event::Motion { x: 87.0, y: 66.0 });
    input.send(Button(BTN_LEFT, true, 11));
    a.left_button(true, 11);
    input.send(Button(BTN_LEFT, false, 12));
    a.left_button(false, 12);
    b.sync();
    assert!(
        !b.pending
            .iter()
            .any(|event| matches!(event, Event::Button { .. }))
    );
    a.close(input);
    b.expect(Event::KeyboardFocus(true));
    b.close(input);
}
