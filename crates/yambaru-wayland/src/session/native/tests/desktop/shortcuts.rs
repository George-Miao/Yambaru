use std::os::fd::OwnedFd;
use std::process;

use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, recv, send, socketpair,
};

use super::{Action, Binding, Event, Fixture, Key, Profile, Session, Trigger, press, two_tiles};
use crate::keyboard::Modifiers;

const SUPER: u32 = 125;
const TALK: u32 = 21;
const MUTE: u32 = 50;
const STOP: u32 = 31;
const REQUEST: &[u8] = b"Right\0missing\0talk\0";

fn binding(code: u32, action: Action) -> Binding {
    Binding {
        key: Key::Code(code),
        action,
        modifiers: Modifiers {
            logo: true,
            ..Modifiers::default()
        },
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    }
}

fn configured() -> Fixture {
    let mut f = two_tiles();
    let action = |id: &str| Action::GlobalShortcut {
        app_id: "Right".into(),
        name: id.into(),
    };
    let profile = Profile {
        layouts: vec!["us".into()],
        bindings: Some(vec![
            binding(
                30,
                Action::GlobalShortcut {
                    app_id: "Left".into(),
                    name: "talk".into(),
                },
            ),
            binding(TALK, action("talk")),
            binding(MUTE, action("mute")),
            binding(STOP, Action::StopGlobalShortcuts),
            binding(32, Action::StopSharing),
        ]),
        ..Default::default()
    };
    f.session.install_keyboard(profile.prepare().unwrap());
    f
}

fn incoming(epoch: u64, pid: u32, fields: &[u8]) -> (OwnedFd, OwnedFd) {
    let (client, server) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .unwrap();
    let message = [&epoch.to_ne_bytes()[..], &pid.to_ne_bytes(), fields].concat();
    send(&client, &message, SendFlags::NOSIGNAL).unwrap();
    (client, server)
}

fn expect(client: &OwnedFd, packet: &[u8]) {
    let mut received = [0; 64];
    let (_, n) = recv(client, &mut received, RecvFlags::TRUNC).unwrap();
    assert_eq!(&received[..n], packet);
}

fn quiet(client: &OwnedFd) {
    assert_eq!(
        recv(client, &mut [0], RecvFlags::empty()),
        Err(Errno::AGAIN)
    );
}

fn bind(s: &mut Session) -> OwnedFd {
    let (client, offer) = incoming(s.global_shortcuts_epoch(), process::id(), REQUEST);
    s.offer_global_shortcuts(offer);
    expect(&client, b"\x01Super+Y\0");
    client
}

fn edge(s: &mut Session, device: u64, code: u32, down: bool) {
    s.state.native_event(Event::Key {
        device,
        code,
        down,
        cancelled: false,
        time: 1,
    });
}

#[test]
fn only_the_focused_process_and_requested_actions_receive_a_pair() {
    let mut f = configured();
    let s = &mut f.session;
    for (pid, fields) in [
        (process::id() + 1, REQUEST),
        (process::id(), &b"Left\0talk\0"[..]),
        (process::id(), b"Right\0Talk\0"),
        (process::id(), b"Right\0talk\0talk\0"),
        (process::id(), b"Right\0talk"),
    ] {
        let (peer, offer) = incoming(s.global_shortcuts_epoch(), pid, fields);
        s.offer_global_shortcuts(offer);
        expect(&peer, &[]);
    }
    let peer = bind(s);
    edge(s, 1, SUPER, true);
    press(s, MUTE);
    press(s, 32); // ScreenCast's independent emergency stop.
    quiet(&peer);
    edge(s, 1, TALK, true);
    expect(&peer, &[0x81]);
    edge(s, 1, TALK, true);
    edge(s, 2, TALK, false);
    s.state.revoke_key(2, TALK);
    quiet(&peer);
    edge(s, 1, SUPER, false);
    edge(s, 1, TALK, false);
    expect(&peer, &[1]);
    quiet(&peer);
}

#[test]
fn suppression_and_source_removal_balance_once_without_consuming_a_later_press() {
    let mut f = configured();
    let s = &mut f.session;
    let peer = bind(s);
    edge(s, 1, SUPER, true);
    for unplugged in [true, false] {
        edge(s, 1, TALK, true);
        expect(&peer, &[0x81]);
        if unplugged {
            s.state.revoke_key(1, TALK);
        } else {
            s.state.suppress_shortcuts();
        }
        expect(&peer, &[1]);
        edge(s, 1, TALK, false);
        quiet(&peer);
    }
    press(s, TALK);
    expect(&peer, &[0x81]);
    expect(&peer, &[1]);
}

#[test]
fn revocation_rejects_queued_offers_and_does_not_redirect_late_releases() {
    let mut f = configured();
    let s = &mut f.session;
    let old = bind(s);
    let (pending, offer) = incoming(s.global_shortcuts_epoch(), process::id(), REQUEST);
    edge(s, 1, SUPER, true);
    edge(s, 1, TALK, true);
    expect(&old, &[0x81]);
    press(s, STOP);
    expect(&old, &[]);
    s.offer_global_shortcuts(offer);
    expect(&pending, &[]);
    let next = bind(s);
    edge(s, 1, TALK, false);
    quiet(&next);
    press(s, TALK);
    expect(&next, &[0x81]);
    expect(&next, &[1]);
    drop(next);
    let final_peer = bind(s);
    edge(s, 1, TALK, true);
    expect(&final_peer, &[0x81]);
    // The old keymap is still draining. Permission ends at publication,
    // not when the held Super and Y finally reach their up events.
    let replacement = Profile {
        layouts: vec!["de".into()],
        ..Profile::desktop()
    };
    s.install_keyboard(replacement.prepare().unwrap());
    assert_eq!(s.state.keys.status().name, "English (US)");
    expect(&final_peer, &[]);
    edge(s, 1, TALK, false);
    edge(s, 1, SUPER, false);
    assert_eq!(s.state.keys.status().name, "German");
}

#[test]
fn a_transient_rename_or_role_loss_closes_the_grant_even_before_another_key() {
    let mut f = configured();
    let right = f.client.toplevel.clone().unwrap();
    let first = bind(&mut f.session);
    right.set_app_id("Other".into());
    right.set_app_id("Right".into());
    f.dispatch();
    expect(&first, &[]);
    let second = bind(&mut f.session);
    right.destroy();
    f.dispatch();
    expect(&second, &[]);
}

#[test]
fn backpressure_closes_the_grant_instead_of_losing_an_up_and_forwarding_more() {
    let mut f = configured();
    let s = &mut f.session;
    let (client, offer) = incoming(s.global_shortcuts_epoch(), process::id(), REQUEST);
    rustix::net::sockopt::set_socket_send_buffer_size(&offer, 4096).unwrap();
    s.offer_global_shortcuts(offer);
    expect(&client, b"\x01Super+Y\0");
    edge(s, 1, SUPER, true);
    for _ in 0..128 {
        press(s, TALK);
    }
    let mut edge = [0];
    let mut n = 0;
    while recv(&client, &mut edge, RecvFlags::empty()).unwrap().1 != 0 {
        assert_eq!(edge[0], if n % 2 == 0 { 0x81 } else { 1 });
        n += 1;
    }
    assert!((1..256).contains(&n));
    let fresh = bind(s);
    press(s, TALK);
    expect(&fresh, &[0x81]);
    expect(&fresh, &[1]);
}

#[test]
fn only_role_loss_allows_a_second_eligible_owner_to_take_the_channel() {
    let mut f = configured();
    let right = f.client.toplevel.clone().unwrap();
    let old = bind(&mut f.session);
    let left = |s: &mut Session| {
        let (peer, offer) = incoming(s.global_shortcuts_epoch(), process::id(), b"Left\0talk\0");
        s.offer_global_shortcuts(offer);
        peer
    };
    f.session.state.shortcut(Action::FocusLeft, None);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    let rejected = left(&mut f.session);
    assert!(matches!(
        recv(&rejected, &mut [0], RecvFlags::empty()),
        Ok((_, 0)) | Err(Errno::CONNRESET)
    ));
    edge(&mut f.session, 1, SUPER, true);
    edge(&mut f.session, 1, TALK, true);
    expect(&old, &[0x81]);
    right.destroy();
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    expect(&old, &[]);
    let new = left(&mut f.session);
    expect(&new, b"\x00Super+A\0");
    edge(&mut f.session, 1, TALK, false);
    quiet(&new);
    press(&mut f.session, 30);
    expect(&new, &[0x80]);
    expect(&new, &[0]);
}
