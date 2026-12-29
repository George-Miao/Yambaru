use std::time::{Duration, Instant};

use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
use wayland_server::protocol::wl_surface::WlSurface;

use super::{Client, Event, Fixture, Profile, Session, add_tile, desktop_at, two_tiles};
use crate::native::{Sources, with_release};

const ALT: u32 = 56;
const TAB: u32 = 15;
const A: u32 = 30;

fn windows() -> (Fixture, WlSurface, WlSurface) {
    let f = desktop_at(320, 180);
    let first = f.session.state.keyboard.current_focus().unwrap();
    let f = add_tile(f);
    let second = f.session.state.keyboard.current_focus().unwrap();
    assert_ne!(first, second);
    (f, first, second)
}

fn key(device: u64, code: u32, down: bool) -> Event {
    Event::Key {
        device,
        code,
        down,
        time: 1,
        cancelled: false,
    }
}

fn open(s: &mut Session, sources: Sources<'_>) {
    s.install_keyboard(Profile::desktop().prepare().unwrap());
    for event in [key(1, ALT, true), key(1, TAB, true), key(1, TAB, false)] {
        s.state.source_event(event, Some(sources));
    }
}

fn release(s: &mut Session, sources: Sources<'_>) -> Instant {
    s.state.source_event(key(1, ALT, false), Some(sources));
    assert!(!s.state.keyboard.modifier_state().alt);
    s.state.release_deadline().expect("unsettled Alt release")
}

fn present(s: &mut Session, owner: &WlSurface) {
    s.state.update_workspaces().unwrap();
    s.present_workspaces().unwrap();
    assert_eq!(s.state.keyboard.current_focus().as_ref(), Some(owner));
}

#[test]
fn only_the_matching_alt_up_can_confirm_and_both_frames_must_present() {
    let (mut f, first, second) = windows();
    let s = &mut f.session;
    with_release(|sources, _peer| {
        open(s, sources);
        s.state.source_event(key(2, ALT, false), Some(sources));
        assert!(s.state.keyboard.modifier_state().alt);
        assert_eq!(s.state.release_deadline(), None);

        let due = release(s, sources);
        s.state
            .settle_releases(due - Duration::from_nanos(1), false, |r| sources.live(r));
        assert_eq!(s.state.release_deadline(), Some(due));
        s.state.settle_releases(due, false, |r| sources.live(r));
        assert_eq!(s.state.release_deadline(), None);
        assert_eq!(s.state.keyboard.current_focus().as_ref(), Some(&second));
        // The first frame shows the selected row, not the destination. Its
        // flip must schedule a fresh source check after the input drain.
        present(s, &second);
        let due = s.state.release_deadline().unwrap();
        s.state.settle_releases(due, false, |r| sources.live(r));
        present(s, &second);
        let due = s
            .state
            .release_deadline()
            .expect("destination needs a drained seat");
        s.state.settle_releases(due, false, |r| sources.live(r));
        assert_eq!(s.state.keyboard.current_focus().as_ref(), Some(&first));
    });
}

#[test]
fn a_completed_destination_cannot_outrun_an_unplug_in_the_same_dispatch() {
    let (mut f, _, second) = windows();
    let s = &mut f.session;
    with_release(|sources, peer| {
        open(s, sources);
        present(s, &second);
        let due = release(s, sources);
        s.state.settle_releases(due, false, |r| sources.live(r));
        drop(peer);
        present(s, &second);
        let due = s.state.release_deadline().unwrap();
        s.state.settle_releases(due, false, |r| sources.live(r));
        cancelled(s, &second);
    });
}

#[test]
fn a_source_lost_after_the_timer_cannot_confirm_at_the_first_flip() {
    let (mut f, _, second) = windows();
    let s = &mut f.session;
    with_release(|sources, peer| {
        open(s, sources);
        let due = release(s, sources);
        s.state.settle_releases(due, false, |r| sources.live(r));
        drop(peer);
        present(s, &second);
        let due = s.state.release_deadline().unwrap();
        s.state.settle_releases(due, false, |r| sources.live(r));
        cancelled(s, &second);
    });
}

#[test]
fn a_new_press_settles_alt_without_leaking_either_edge_across_the_transfer() {
    let (mut f, first, second) = windows();
    let mut keys = f.conn.new_event_queue();
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&keys.handle(), ());
    let mut client = Client::default();
    assert_eq!(f.done(), []);
    keys.dispatch_pending(&mut client).unwrap();

    with_release(|sources, _peer| {
        open(&mut f.session, sources);
        present(&mut f.session, &second);
        release(&mut f.session, sources);
        // The original keyboard owner gets both Alt edges immediately.
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut client).unwrap();
        assert_eq!(client.keys, [(ALT, Pressed), (ALT, Released)]);
        client.keys.clear();

        let s = &mut f.session;
        s.state.source_event(key(1, A, true), Some(sources));
        assert_eq!(s.state.release_deadline(), None);
        assert_eq!(s.state.keyboard.current_focus().as_ref(), Some(&second));
        present(s, &second);
        let due = s
            .state
            .release_deadline()
            .expect("destination needs a drained seat");
        s.state.settle_releases(due, false, |r| sources.live(r));
        assert_eq!(s.state.keyboard.current_focus().as_ref(), Some(&first));
        s.state.source_event(key(1, A, false), Some(sources));
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut client).unwrap();
        assert!(client.keys.is_empty());

        for down in [true, false] {
            f.session.state.source_event(key(1, A, down), Some(sources));
        }
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut client).unwrap();
        assert_eq!(client.keys, [(A, Pressed), (A, Released)]);
    });
}

fn cancelled(s: &mut Session, owner: &WlSurface) {
    assert_eq!(s.state.release_deadline(), None);
    assert!(!s.state.keyboard.modifier_state().alt);
    present(s, owner);
    // A cancelled preview must not leave the keyboard trapped in the modal.
    assert!(s.state.keyboard.pressed_keys().is_empty());
    s.state.native_event(key(1, A, true));
    assert!(!s.state.keyboard.pressed_keys().is_empty());
    s.state.native_event(key(1, A, false));
}

#[test]
fn neither_the_timer_nor_a_new_press_can_confirm_a_hung_up_source() {
    for press in [false, true] {
        let (mut f, _, second) = windows();
        let s = &mut f.session;
        with_release(|sources, peer| {
            open(s, sources);
            present(s, &second);
            let due = release(s, sources);
            drop(peer);
            if press {
                for down in [true, false] {
                    s.state.source_event(key(2, A, down), Some(sources));
                }
            } else {
                s.state.settle_releases(due, false, |r| sources.live(r));
            }
            cancelled(s, &second);
        });
    }
}

#[test]
fn withdrawal_of_another_device_cancels_on_either_side_of_alt_up() {
    for released in [false, true] {
        let (mut f, _, second) = windows();
        let s = &mut f.session;
        with_release(|sources, _peer| {
            open(s, sources);
            present(s, &second);
            let due = released.then(|| release(s, sources));
            s.state
                .source_event(Event::DeviceLost { device: 2 }, Some(sources));
            if let Some(due) = due {
                s.state.settle_releases(due, false, |r| sources.live(r));
            } else {
                s.state.source_event(key(1, ALT, false), Some(sources));
            }
            cancelled(s, &second);
        });
    }
}

#[test]
fn a_reset_balances_alt_without_confirming_the_visible_choice() {
    let (mut f, _, second) = windows();
    let s = &mut f.session;
    with_release(|sources, _peer| {
        open(s, sources);
        present(s, &second);
        s.state.native_event(Event::Key {
            device: 1,
            code: ALT,
            down: false,
            time: 2,
            cancelled: true,
        });
        cancelled(s, &second);
    });
}

#[test]
fn a_live_release_cannot_authorize_a_row_that_did_not_fit() {
    let mut f = two_tiles();
    let s = &mut f.session;
    let second = s.state.keyboard.current_focus().unwrap();
    with_release(|sources, _peer| {
        open(s, sources);
        s.state.source_event(key(1, ALT, false), Some(sources));
        s.state
            .settle_releases(Instant::now(), true, |r| sources.live(r));
        present(s, &second);
        cancelled(s, &second);
    });
}
