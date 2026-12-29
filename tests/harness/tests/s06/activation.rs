use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_harness::{ClientEvent as Event, Surface};

use super::common::{BTN_LEFT, Client, isolated};
use super::{BLUE, GREEN, RED, Server, attach, head, pixel, reset, server, window};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn activation_and_attention() {
    isolated(
        "activation::activation_and_attention",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| activation(runtime, server)),
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn grabs_block_activation() {
    isolated(
        "activation::grabs_block_activation",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| grabs(runtime, server)),
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn withdrawn_issuer_revokes_activation() {
    isolated(
        "activation::withdrawn_issuer_revokes_activation",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| revoke(runtime, server)),
    );
}

fn revoke(runtime: &Path, server: &Server) {
    let (mut a, mut b) = pair(runtime, server);
    let mut issuer = window(runtime, server, 1, "Issuer on second output", BLUE);
    a.expect(Event::KeyboardFocus(false));
    issuer.expect(Event::KeyboardFocus(true));
    let [press, _] = key(server, &mut issuer, 1);
    let grant = token(&mut issuer, Some(press));
    let (survivor, (output, withdrawn)) = server.call(|s| (head(s, 0), head(s, 1)));

    // Keep the issuing connection alive. Revoking only on disconnect leaves
    // a withdrawn root able to request attention for an unrelated client.
    let root = issuer.client.surface();
    root.attach(None, 0, 0);
    root.commit();
    issuer.sync();
    issuer.expect(Event::KeyboardFocus(false));

    // Keyboard leave retires the issuer immediately. Clicks on either head
    // wait for the second output to present its replacement empty workspace.
    server.frames(
        |s| s.input(Motion(490., 230., 3)),
        move |s| {
            assert_eq!(head(s, 0), survivor);
            let (current, replacement) = head(s, 1);
            assert_eq!(current, output);
            assert_ne!(replacement, withdrawn);
            let shown = s.workspace_status(1).unwrap();
            (shown.slot, shown.generation) == (replacement.slot(), replacement.generation())
        },
    );
    quiet(&mut a, None);
    for (down, time) in [(true, 4), (false, 5)] {
        server.input(Button(BTN_LEFT, down, time));
        a.left_button(down, time);
    }
    a.expect(Event::KeyboardFocus(true));
    quiet(&mut b, None);
    b.client.activate(grant).unwrap();
    attention(server, &mut b, false);
    key(server, &mut a, 6);
    attention(server, &mut b, false);
    quiet(&mut a, Some(Surface::Toplevel));
    quiet(&mut b, None);
    quiet(&mut issuer, None);
}

fn pair(runtime: &Path, server: &Server) -> (Client, Client) {
    let mut b = window(runtime, server, 0, "Target", RED);
    b.expect(Event::KeyboardFocus(true));
    let mut a = window(runtime, server, 0, "Issuer", GREEN);
    b.expect(Event::KeyboardFocus(false));
    a.expect(Event::KeyboardFocus(true));
    reset(&mut a);
    reset(&mut b);
    (a, b)
}

// Preserve the real release serial too: it must not authorize another app.
fn key(server: &Server, client: &mut Client, start: u32) -> [u32; 2] {
    [(true, start), (false, start + 1)].map(|(down, stamp)| {
        server.input(Key(30, down, stamp));
        let Event::Key {
            serial,
            time,
            key,
            pressed,
        } = client.take("key", |event| matches!(event, Event::Key { .. }))
        else {
            unreachable!()
        };
        assert_eq!((time, key, pressed), (stamp, 30, down));
        serial
    })
}

fn token(client: &mut Client, serial: Option<u32>) -> String {
    let (token, events) = client.client.activation_token(serial).unwrap();
    client.pending.extend_from_slice(events);
    assert!(!token.is_empty());
    token
}

fn click(server: &Server, from: &mut Client, to: &mut Client, x: f64, time: u32) {
    server.input(Motion(x, 230., time));
    for (down, stamp) in [(true, time + 1), (false, time + 2)] {
        server.input(Button(BTN_LEFT, down, stamp));
        to.left_button(down, stamp);
    }
    from.expect(Event::KeyboardFocus(false));
    to.expect(Event::KeyboardFocus(true));
}

fn quiet(client: &mut Client, focus: Option<Surface>) {
    client.sync();
    assert_eq!(client.client.keyboard_focus(), focus, "{}", client.name);
    assert!(
        !client.pending.iter().any(|event| matches!(
            event,
            Event::KeyboardFocus(_) | Event::Button { .. } | Event::Key { .. }
        )),
        "extra delivery to {}: {:?}",
        client.name,
        client.pending
    );
}

// Pace with a real target frame after the activation request. This also
// checks that a passive redraw neither grants keyboard focus nor clears
// attention. The samples straddle two independent tiled owners.
fn attention(server: &Server, target: &mut Client, urgent: bool) {
    attach(target, 320, RED);
    server.call(move |s| {
        assert_eq!(pixel(s, 0, 140, 200), RED);
        assert_eq!(pixel(s, 0, 490, 200), GREEN);
        assert_eq!(pixel(s, 0, 8, 9), RED);
        assert_eq!(pixel(s, 0, 311, 9), RED);
        let scene = s.workspace_scene().unwrap();
        let target = scene
            .views(head(s, 0).0)
            .find(|view| view.slot.origin.x == 0)
            .unwrap()
            .target;
        assert_eq!(s.workspace_urgent(target.placement.window), urgent);
        assert_eq!(scene.control().pending(), None);
    });
}

fn activation(runtime: &Path, server: &Server) {
    let (mut a, mut b) = pair(runtime, server);
    let membership = || {
        server.call(|s| {
            let scene = s.workspace_scene().unwrap();
            let mut owners = scene
                .desktop()
                .windows()
                .map(|id| scene.control().owner(id).unwrap());
            let pair = [owners.next().unwrap(), owners.next().unwrap()];
            assert_eq!(owners.next(), None);
            pair
        })
    };
    let original = membership();
    let [press, _] = key(server, &mut a, 1);
    let grant = token(&mut a, Some(press));
    b.client.activate(grant.clone()).unwrap();
    b.expect(Event::KeyboardFocus(true));
    a.expect(Event::KeyboardFocus(false));
    key(server, &mut b, 3);
    attention(server, &mut b, false);
    click(server, &mut b, &mut a, 490., 5);

    // Replay is tested with B unfocused, not immediately after its success.
    for invalid in [grant, "unissued".to_owned()] {
        b.client.activate(invalid).unwrap();
        attention(server, &mut b, false);
        quiet(&mut a, Some(Surface::Toplevel));
        quiet(&mut b, None);
    }

    // Obtain each denied token immediately before use. A focus change or
    // superseding input must not accidentally mask a broken serial check.
    for index in 0..4 {
        let time = 20 + index * 10;
        let [press, release] = key(server, &mut a, time - 2);
        let claim = match index {
            0 => token(&mut a, Some(press.wrapping_add(1 << 30))),
            1 => token(&mut a, Some(release)),
            2 => token(&mut a, None),
            // The exact serial delivered to A is not B's to claim.
            _ => token(&mut b, Some(press)),
        };
        b.client.activate(claim.clone()).unwrap();
        attention(server, &mut b, true);
        server.input(Motion(140., 230., time));
        attention(server, &mut b, true);
        quiet(&mut a, Some(Surface::Toplevel));
        quiet(&mut b, None);
        assert_eq!(membership(), original);
        click(server, &mut a, &mut b, 140., time + 1);
        attention(server, &mut b, false);
        click(server, &mut b, &mut a, 490., time + 4);
        b.client.activate(claim).unwrap();
        attention(server, &mut b, false);
        quiet(&mut a, Some(Surface::Toplevel));
        quiet(&mut b, None);
    }

    // Even a fresh valid grant cannot steal focus after its issuer lost the
    // seat. A newly presented C changes focus without fabricating a new press.
    let [press, _] = key(server, &mut a, 61);
    let stale = token(&mut a, Some(press));
    let mut c = window(runtime, server, 1, "Other", BLUE);
    c.expect(Event::KeyboardFocus(true));
    a.expect(Event::KeyboardFocus(false));
    b.client.activate(stale).unwrap();
    attention(server, &mut b, true);
    key(server, &mut c, 64);
    quiet(&mut c, Some(Surface::Toplevel));
    quiet(&mut b, None);
    quiet(&mut a, None);
}

fn grabs(runtime: &Path, server: &Server) {
    let (mut a, mut b) = pair(runtime, server);
    server.input(Motion(490., 230., 1));
    server.input(Button(BTN_LEFT, true, 2));
    let serial = a.left_button(true, 2);
    let permit = token(&mut a, Some(serial));
    b.client.activate(permit.clone()).unwrap();
    attention(server, &mut b, true);
    server.input(Motion(140., 230., 3));
    server.input(Button(BTN_LEFT, false, 4));
    a.left_button(false, 4);
    attention(server, &mut b, true);
    b.client.activate(permit).unwrap();
    attention(server, &mut b, true);
    quiet(&mut a, Some(Surface::Toplevel));
    quiet(&mut b, None);
    click(server, &mut a, &mut b, 140., 5);
    click(server, &mut b, &mut a, 490., 8);
    attention(server, &mut b, false);

    server.input(Button(BTN_LEFT, true, 12));
    let serial = a.left_button(true, 12);
    let permit = token(&mut a, Some(serial));
    let (_, _, popup) = a.client.show_grabbed_children(serial).unwrap();
    a.expect(Event::Frame(popup));
    server.input(Button(BTN_LEFT, false, 13));
    a.left_button(false, 13);
    reset(&mut a);
    b.client.activate(permit).unwrap();
    attention(server, &mut b, true);
    let mut newcomer = window(runtime, server, 1, "Newcomer", BLUE);
    server.input(Motion(401., 81., 14));
    a.expect(Event::PointerFocus(Some(Surface::Popup)));
    a.expect(Event::PointerEnter { x: 16., y: 12. });
    key(server, &mut a, 15);
    quiet(&mut a, Some(Surface::Popup));
    quiet(&mut b, None);
    quiet(&mut newcomer, None);
    a.client.dismiss_popup().unwrap();
    a.sync();
    attention(server, &mut b, true);
    key(server, &mut a, 18);
    quiet(&mut b, None);
    quiet(&mut newcomer, None);
}
