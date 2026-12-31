use std::os::unix::net::UnixStream;

use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
use yambaru_core::control::Role;

use super::direct::{Direct, present};
use super::{
    Action, Binding, Fixture, HEAD, Key, Profile, Request, Session, Trigger, desktop, ms, press,
};
use crate::session::tests::configure_window;

const NOTES: u32 = 49;
const OTHER: u32 = 24;

fn setup() -> Fixture {
    let mut f = desktop();
    let mut profile = Profile::desktop();
    for (code, name) in [(NOTES, "notes"), (OTHER, "other")] {
        profile.bindings.as_mut().unwrap().push(Binding {
            key: Key::Code(code),
            action: Action::Scratchpad {
                name: name.into(),
                command: ["foot".to_owned()].into(),
            },
            modifiers: Default::default(),
            trigger: Trigger::Press,
            cooldown_ms: if code == OTHER { 60_000 } else { 0 },
            label: None,
        });
    }
    f.session.install_keyboard(profile.prepare().unwrap());
    f
}

fn request(s: &mut Session) {
    press(s, NOTES);
    press(s, NOTES);
    assert!(s.has_scratchpads());
    let Some(Request::Scratchpad { name, command }) = s.take_desktop_request() else {
        panic!("expected one launch");
    };
    assert_eq!(&*name, "notes");
    assert_eq!(&*command, ["foot"]);
    assert_eq!(s.take_desktop_request(), None);
}

fn start(s: &mut Session) -> UnixStream {
    request(s);
    assert!(s.open_scratchpad("other").unwrap().is_none());
    let socket = s.open_scratchpad("notes").unwrap().unwrap();
    assert!(s.open_scratchpad("notes").unwrap().is_none());
    press(s, NOTES);
    assert_eq!(s.take_desktop_request(), None);
    socket
}

fn configure(s: &mut Session) -> Direct {
    let socket = start(s);
    Direct::configure(s, socket, "notes")
}

#[test]
fn named_scratchpad_requires_its_own_connection_and_a_confirmed_first_frame() {
    let mut f = setup();
    let original = f.session.state.focused_target().unwrap();
    let mut pad = configure(&mut f.session);
    let s = &mut f.session;
    present(s);
    assert_eq!(
        s.workspace_scene()
            .unwrap()
            .desktop()
            .named_scratchpad("notes"),
        None
    );
    assert_eq!(s.state.focused_target(), Some(original));
    press(s, NOTES);
    assert_eq!(s.take_desktop_request(), None);
    pad.map(s);
    let scene = s.workspace_scene().unwrap();
    let id = scene.desktop().named_scratchpad("notes").unwrap();
    assert_ne!(id, original.placement.window);
    let target = scene.control().owner(id).unwrap();
    assert_eq!(scene.desktop().summoned(), Some(target.placement));
    assert_eq!(s.state.direct_launch_deadline(), None);
    assert_eq!(s.displayed_role(target), None);
    assert!(!pad.focused(s));
    s.present_workspaces().unwrap();
    assert!(pad.focused(s));
    assert_eq!(s.displayed_role(target), Some(Role::Owner));
    for shown in [false, true, false, true] {
        press(s, NOTES);
        assert_eq!(s.take_desktop_request(), None);
        present(s);
        assert_eq!(pad.focused(s), shown);
        assert_eq!(
            s.state.focused_target(),
            Some(if shown { target } else { original })
        );
        assert_eq!(
            s.workspace_scene()
                .unwrap()
                .desktop()
                .named_scratchpad("notes"),
            Some(id)
        );
    }
    pad.close(s);
    present(s);
    assert!(!s.has_scratchpads());
    assert_eq!(s.state.focused_target(), Some(original));
    request(s);
}

#[test]
fn recalling_a_named_pad_supersedes_a_submitted_hide_even_if_the_recall_flip_fails() {
    const A: u32 = 30;
    let mut f = setup();
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&f.queue.handle(), ());
    f.dispatch();
    let mut pad = configure(&mut f.session);
    pad.map(&mut f.session);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    assert!(pad.focused(&mut f.session));
    let target = f.session.state.focused_target().unwrap();
    assert_eq!(f.done(), []);
    f.queue.dispatch_pending(&mut f.client).unwrap();
    assert!(f.client.focused.is_none());
    let edges = f.client.focus_edges;

    press(&mut f.session, NOTES);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 2);
    press(&mut f.session, OTHER);
    press(&mut f.session, A);
    press(&mut f.session, NOTES);
    press(&mut f.session, OTHER);
    assert_eq!(f.session.take_desktop_request(), None);

    // The old frame can reach the display, but its fallback must never
    // receive even a transient keyboard enter.
    assert!(f.session.state.flipped(1, 2, ms(20)));
    assert_eq!(f.session.displayed_role(target), None);
    assert!(!pad.focused(&mut f.session));
    press(&mut f.session, A);
    press(&mut f.session, OTHER);
    assert_eq!(f.session.take_desktop_request(), None);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 3);
    assert!(f.session.state.discard_scanout(1, 3));
    assert!(!pad.focused(&mut f.session));
    press(&mut f.session, OTHER);
    assert_eq!(f.session.take_desktop_request(), None);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 4);
    assert!(!pad.focused(&mut f.session));
    assert!(f.session.state.flipped(1, 4, ms(40)));
    assert!(pad.focused(&mut f.session));
    assert_eq!(f.session.displayed_role(target), Some(Role::Owner));
    assert_eq!(f.done(), []);
    f.queue.dispatch_pending(&mut f.client).unwrap();
    assert_eq!(f.client.focus_edges, edges);
    assert!(pad.client.keys.is_empty());

    press(&mut f.session, A);
    assert!(pad.focused(&mut f.session));
    assert_eq!(pad.client.keys, [(A, Pressed), (A, Released)]);
    press(&mut f.session, NOTES);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 5);
    assert!(f.session.state.flipped(1, 5, ms(50)));
    assert!(!pad.focused(&mut f.session));
    assert_eq!(f.session.displayed_role(target), None);
    assert_eq!(f.done(), []);
    f.queue.dispatch_pending(&mut f.client).unwrap();
    assert_eq!(f.client.focused.as_ref(), Some(&f.surface));
    assert_eq!(f.session.take_desktop_request(), None);
    // The denied attempts did not spend the second binding's cooldown.
    press(&mut f.session, OTHER);
    assert!(
        matches!(f.session.take_desktop_request(), Some(Request::Scratchpad {name,..}) if &*name == "other")
    );
}

#[test]
fn super_pressed_during_a_hide_survives_the_recall_without_typing_minus() {
    let mut f = setup();
    let mut pad = configure(&mut f.session);
    let s = &mut f.session;
    pad.map(s);
    present(s);
    assert!(pad.focused(s));
    press(s, NOTES);
    let logo = |s: &mut Session, down| {
        s.state.native_event(super::Event::Key {
            device: 1,
            code: 125,
            down,
            time: 3,
            cancelled: false,
        })
    };
    logo(s, true);
    press(s, 12);
    present(s);
    assert!(pad.focused(s));
    press(s, 12);
    logo(s, false);
    present(s);
    assert!(!pad.focused(s));
    assert!(pad.client.keys.is_empty());
    press(s, NOTES);
    present(s);
    assert!(pad.focused(s));
    press(s, 12);
    assert!(pad.focused(s));
    assert_eq!(pad.client.keys, [(12, Pressed), (12, Released)]);
}

#[test]
fn scratchpad_failed_exec_slow_handshake_and_timeout_leave_the_same_empty_tail() {
    let mut f = setup();
    let s = &mut f.session;
    let output = s.workspace_output(HEAD).unwrap();
    let list = s
        .workspace_scene()
        .unwrap()
        .desktop()
        .list(output)
        .unwrap()
        .to_vec();
    let tail = *list.last().unwrap();
    s.workspace_activate(tail).unwrap();
    present(s);
    let empty = |s: &Session| {
        let desktop = s.workspace_scene().unwrap().desktop();
        assert_eq!(desktop.list(output).unwrap(), list);
        assert_eq!(desktop.active(output), Some(tail));
        assert!(desktop.members(tail).next().is_none());
        assert!(s.state.focused_target().is_none());
    };
    drop(start(s));
    s.dispatch().unwrap();
    assert!(!s.has_scratchpads());
    empty(s);
    let slow = configure(s);
    empty(s);
    press(s, NOTES);
    assert_eq!(s.take_desktop_request(), None);
    let until = s.state.direct_launch_deadline().unwrap();
    s.state.retire_direct_launches(|| until);
    // Repaint before libwayland delivers the destroyed callback. Even
    // this intermediate solve must preserve the *same* empty tail.
    s.state.update_workspaces().unwrap();
    empty(s);
    s.dispatch().unwrap();
    assert!(!s.has_scratchpads());
    empty(s);
    drop(slow);
    let mut retry = configure(s);
    retry.map(s);
    s.present_workspaces().unwrap();
    assert!(retry.focused(s));
    let desktop = s.workspace_scene().unwrap().desktop();
    let id = desktop.named_scratchpad("notes").unwrap();
    assert_eq!(desktop.home(id), Some(tail));
    assert_eq!(desktop.list(output).unwrap().len(), list.len() + 1);
}

#[test]
fn an_unrelated_first_map_with_the_same_app_id_cannot_claim_a_launch() {
    let mut f = setup();
    let s = &mut f.session;
    let original = s.state.focused_target().unwrap();
    let mut pad = configure(s);
    let other = configure_window(s, &f.conn, &mut f.queue, &mut f.client);
    f.client
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("notes".into());
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    f.client.attach_buffer(&f.queue.handle(), &other, &file);
    f.conn.flush().unwrap();
    s.server.dispatch(&mut s.state).unwrap();
    present(s);
    let next = s.state.focused_target().unwrap();
    assert_ne!(next, original);
    assert!(
        s.workspace_scene()
            .unwrap()
            .desktop()
            .named_scratchpad("notes")
            .is_none()
    );
    pad.map(s);
    s.present_workspaces().unwrap();
    let desktop = s.workspace_scene().unwrap().desktop();
    let pad_id = desktop.named_scratchpad("notes").unwrap();
    assert_ne!(pad_id, next.placement.window);
    assert_eq!(desktop.summoned(), None);
    assert_eq!(s.state.focused_target(), Some(next));
    assert!(!pad.focused(s));
}

#[test]
fn a_late_scratchpad_map_does_not_steal_the_new_workspace() {
    let mut f = setup();
    let s = &mut f.session;
    let mut pad = configure(s);
    let output = s.workspace_output(HEAD).unwrap();
    let tail = *s
        .workspace_scene()
        .unwrap()
        .desktop()
        .list(output)
        .unwrap()
        .last()
        .unwrap();
    s.workspace_activate(tail).unwrap();
    present(s);
    pad.map(s);
    s.present_workspaces().unwrap();
    assert!(!pad.focused(s));
    let scene = s.workspace_scene().unwrap();
    let id = scene.desktop().named_scratchpad("notes").unwrap();
    assert_eq!(scene.desktop().summoned(), None);
    assert_eq!(scene.control().owner(id), None);
    assert_eq!(scene.desktop().active(output), Some(tail));
    press(s, NOTES);
    assert_eq!(s.take_desktop_request(), None);
    present(s);
    assert!(pad.focused(s));
    assert_eq!(s.state.focused_target().unwrap().placement.window, id);
}

#[test]
fn lock_cancels_a_queued_launch_and_prevents_a_late_grant() {
    let mut queued = setup();
    let s = &mut queued.session;
    request(s);
    assert!(s.request_lock());
    assert!(s.open_scratchpad("notes").unwrap().is_none());
    assert!(!s.has_scratchpads());
    let mut started = setup();
    let s = &mut started.session;
    let mut pad = configure(s);
    assert!(s.request_lock());
    pad.map(s);
    assert!(!pad.focused(s));
    assert!(s.has_scratchpads());
    assert_eq!(s.workspace_scene().unwrap().desktop().summoned(), None);
    press(s, NOTES);
    assert_eq!(s.take_desktop_request(), None);
}

#[test]
fn another_root_in_the_same_dispatch_keeps_its_own_floating_rule() {
    use crate::{InitialPlacement, PlacementRules};
    let mut f = setup();
    let s = &mut f.session;
    let original = s.state.focused_target().unwrap().placement;
    let mut rules = PlacementRules::default();
    rules
        .try_insert(
            "sibling".to_owned(),
            InitialPlacement {
                floating: true,
                ..Default::default()
            },
        )
        .unwrap();
    s.install_placement_rules(rules);
    let mut pad = configure(s);
    pad.map_pair(s, false, false);
    assert!(pad.focused(s));
    let scene = s.workspace_scene().unwrap();
    let desktop = scene.desktop();
    let notes = desktop.named_scratchpad("notes").unwrap();
    let other = desktop
        .windows()
        .find(|&w| w != notes && w != original.window)
        .unwrap();
    assert!(!desktop.is_scratchpad(other));
    let tile = scene
        .layout(original.workspace)
        .unwrap()
        .placement(other)
        .unwrap();
    assert!(tile.float_bounds().is_some());
    assert_eq!(
        s.displayed_role(scene.control().owner(other).unwrap()),
        Some(Role::Owner)
    );
}
