use wayland_client::protocol::wl_pointer::{ButtonState, Event, WlPointer};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use yambaru_core::Subscription;
use yambaru_core::control::{Role, Target, Transfer};
use yambaru_core::layout::{Expansion, Mode};

use super::super::add_right;
use super::{
    Action, Fixture, HEAD, Session, TestInput, configure, focused, ms, ordinary, present, setup,
    slot, typing,
};
use crate::session::tests::receive;

#[test]
fn handoff_and_return_preserve_a_still_visible_manually_panned_slot() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let home = terminal.placement.workspace;
    s.workspace_layout(home, Mode::Scroll).unwrap();
    let _next = ordinary(s, "neighbor");
    let _last = ordinary(s, "tail");
    // The third map can leave the first column entirely outside the head.
    s.workspace_pan(home, -96).unwrap();
    present(s);
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    let centered = slot(s, terminal);
    s.workspace_pan(home, 12).unwrap();
    present(s);
    let panned = slot(s, terminal);
    assert_ne!(centered, panned);
    let mut viewer = configure(s, "viewer");
    viewer.map(s);
    present(s);
    assert!(viewer.focused(s));
    let child = s.state.focused_target().unwrap();
    // Process a second solve after the confirmed keyboard transition.
    present(s);
    assert_eq!(slot(s, child), panned);
    viewer.close(s);
    present(s);
    present(s);
    assert_eq!(slot(s, terminal), panned);
    typing(&mut f, terminal);
}

#[test]
fn a_viewer_leaving_fullscreen_does_not_consume_its_terminals_maximize_history() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let home = terminal.placement.workspace;
    for action in [Action::ToggleMaximized, Action::ToggleFullscreen] {
        s.state.shortcut(action, None);
        present(s);
    }
    assert!(s.state.fullscreen_presented(HEAD));
    let mut child = configure(s, "viewer");
    child.map(s);
    present(s);
    assert!(child.focused(s));
    assert!(s.state.fullscreen_presented(HEAD));
    s.state.shortcut(Action::ToggleFullscreen, None);
    present(s);
    assert!(!s.state.fullscreen_presented(HEAD));
    child.close(s);
    present(s);
    assert!(s.state.fullscreen_presented(HEAD));
    assert_eq!(s.state.focused_target(), Some(terminal));
    s.state.shortcut(Action::ToggleFullscreen, None);
    present(s);
    assert_eq!(
        s.workspace_scene()
            .unwrap()
            .layout(home)
            .unwrap()
            .active_expansion(),
        Some((terminal.placement.window, Expansion::Maximized))
    );
    typing(&mut f, terminal);
}

#[test]
fn a_focused_dialog_unmapping_after_its_viewer_does_not_handoff_to_a_neighbor() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut neighbor = ordinary(s, "neighbor");
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    let mut viewer = configure(s, "viewer");
    viewer.map(s);
    present(s);
    assert!(viewer.focused(s));
    let (dialog, hint) = viewer.client.dialog(&viewer.queue.handle());
    hint.set_modal();
    viewer.conn.flush().unwrap();
    s.dispatch().unwrap();
    receive(&mut viewer.queue, &mut viewer.client);
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    viewer
        .client
        .attach_buffer(&viewer.queue.handle(), &dialog, &file);
    viewer.conn.flush().unwrap();
    s.server.dispatch(&mut s.state).unwrap();
    present(s);
    assert!(!viewer.focused(s));
    assert_eq!(viewer.client.focused.as_ref(), Some(&dialog));
    assert!(!neighbor.focused(s));
    let edges = neighbor.client.focus_edges;
    for root in [&viewer.root, &dialog] {
        root.attach(None, 0, 0);
        root.commit();
    }
    viewer.conn.flush().unwrap();
    s.server.dispatch(&mut s.state).unwrap();
    s.state.update_workspaces().unwrap();
    f.submit(1, 1);
    assert!(!neighbor.focused(&mut f.session));
    assert!(!focused(&mut f));
    assert!(f.session.state.flipped(1, 1, ms(20)));
    typing(&mut f, terminal);
    assert!(!neighbor.focused(&mut f.session));
    assert_eq!(neighbor.client.focus_edges, edges);
}

fn share(s: &mut Session) -> Target {
    add_right(s);
    let terminal = s.state.focused_target().unwrap();
    let other = s.workspace_output(1).unwrap();
    let page = s
        .workspace_scene()
        .unwrap()
        .desktop()
        .active(other)
        .unwrap();
    s.workspace_subscribe(page, "shared", Subscription::Saved)
        .unwrap();
    s.workspace_share(terminal.placement.window, "shared")
        .unwrap();
    present(s);
    assert_eq!(s.displayed_role(terminal), Some(Role::Owner));
    let copy = s
        .workspace_scene()
        .unwrap()
        .views(other)
        .next()
        .unwrap()
        .target;
    assert_eq!(s.displayed_role(copy), Some(Role::Preview));
    assert_eq!(s.state.workspace_target_at((120., 32.).into()), Some(copy));
    copy
}

fn submit(s: &mut Session, head: usize, generation: u64, frame: u64) {
    let output = s.outputs.iter_mut().find(|o| o.id == head).unwrap();
    s.state
        .draw_head(head, &mut s.renderer, &output.head, &mut output.image)
        .unwrap();
    assert!(
        s.state
            .submitted(head, generation, frame, Ok(true))
            .unwrap()
    );
}

#[derive(Default)]
struct Pointer(Vec<Event>);

impl Dispatch<WlPointer, ()> for Pointer {
    fn event(
        pointer: &mut Self,
        _: &WlPointer,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        pointer.0.push(event);
    }
}

fn pointer(f: &mut Fixture) -> wayland_client::EventQueue<Pointer> {
    // The first scroll column covers x in [96,144). Bind inside the
    // preview, not on its excluded right edge or the interactive home.
    f.session.input(TestInput::Motion(120., 32., 0));
    let queue = f.conn.new_event_queue();
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&queue.handle(), ());
    f.dispatch();
    queue
}

#[test]
fn a_tagged_terminal_needs_its_own_owner_flip_before_receiving_input() {
    let mut f = setup();
    let copy = share(&mut f.session);
    let mut queue = pointer(&mut f);
    let s = &mut f.session;
    let mut child = configure(s, "viewer");
    // An already submitted preview can still scan out after the viewer maps.
    submit(s, 1, 1, 1);
    child.map(s);
    assert_eq!(
        s.workspace_scene()
            .unwrap()
            .control()
            .owner(copy.placement.window),
        Some(copy)
    );
    s.input(TestInput::Motion(119., 32., 1));
    s.input(TestInput::Button(0x110, true, 2));
    s.input(TestInput::Button(0x110, false, 3));
    assert!(s.state.flipped(1, 1, ms(10)));
    submit(s, HEAD, 1, 2);
    assert!(s.state.flipped(1, 2, ms(20)));
    assert!(child.focused(s));
    submit(s, 1, 1, 3);
    assert!(s.state.discard_scanout(1, 3));
    submit(s, 1, 1, 4);
    assert_eq!(s.displayed_role(copy), Some(Role::Preview));
    s.input(TestInput::Relative(1., 0., 21_000));
    s.input(TestInput::Button(0x110, true, 22));
    s.input(TestInput::Button(0x110, false, 23));
    assert!(child.focused(s));
    assert!(!focused(&mut f));
    let mut events = Pointer::default();
    queue.dispatch_pending(&mut events).unwrap();
    assert!(events.0.is_empty(), "{:?}", events.0);

    let s = &mut f.session;
    assert!(s.state.flipped(1, 4, ms(40)));
    assert_eq!(s.displayed_role(copy), Some(Role::Owner));
    s.input(TestInput::Button(0x110, true, 41));
    s.input(TestInput::Button(0x110, false, 42));
    typing(&mut f, copy);
    queue.dispatch_pending(&mut events).unwrap();
    assert!(
        events.0.iter().any(|event| {
            matches!(event, Event::Enter { surface, .. } if *surface == f.surface)
        })
    );
    let buttons = events.0.iter().filter_map(|event| match event {
        Event::Button {
            state: WEnum::Value(state),
            ..
        } => Some(*state),
        _ => None,
    });
    assert!(buttons.eq([ButtonState::Pressed, ButtonState::Released]));
}

#[test]
fn a_deliberate_preview_press_transfers_control_but_neither_button_edge() {
    let mut f = setup();
    let copy = share(&mut f.session);
    let mut queue = pointer(&mut f);
    let s = &mut f.session;
    s.input(TestInput::Motion(120., 32., 1));
    s.input(TestInput::Button(0x110, true, 2));
    present(s);
    s.input(TestInput::Button(0x110, false, 3));
    assert_eq!(s.displayed_role(copy), Some(Role::Owner));
    typing(&mut f, copy);
    let mut events = Pointer::default();
    queue.dispatch_pending(&mut events).unwrap();
    assert!(events.0.iter().any(|e| matches!(e, Event::Enter { .. })));
    assert!(!events.0.iter().any(|e| matches!(e, Event::Button { .. })));
}

#[test]
fn replug_before_first_flip_does_not_steer_the_keyboard_to_a_tagged_copy() {
    let mut f = setup();
    let s = &mut f.session;
    share(s);
    let terminal = s.state.focused_target().unwrap();
    let mut child = configure(s, "viewer");
    child.map(s);
    submit(s, HEAD, 1, 1);
    s.outputs.remove(0);
    // The other output is still presenting. Only losing the final head
    // retires the entire native keyboard seat.
    s.state.remove_output(HEAD);
    present(s);
    assert!(!child.focused(s));
    assert!(!focused(&mut f));
    let s = &mut f.session;
    let output = s.state.virtual_output(HEAD, 0, 1., 96, 64).unwrap();
    s.state
        .connect_workspace(HEAD, &output.head, "Virtual-1")
        .unwrap();
    s.outputs.insert(0, output);
    let fresh = s.workspace_output(HEAD).unwrap();
    assert_ne!(fresh, terminal.output);
    assert!(!s.state.flipped(1, 1, ms(20)));
    present(s);
    assert!(child.focused(s));
    assert_eq!(s.state.focused_target().unwrap().output, fresh);
    child.close(s);
    present(s);
    let returned = Target {
        output: fresh,
        ..terminal
    };
    assert_eq!(s.displayed_role(returned), Some(Role::Owner));
    typing(&mut f, returned);
}

#[test]
fn closing_the_unpresented_child_while_unplugged_recovers_only_its_home() {
    for move_on in [false, true] {
        let mut f = setup();
        let s = &mut f.session;
        share(s);
        let home = s.state.focused_target().unwrap();
        let mut child = configure(s, "viewer");
        child.map(s);
        submit(s, HEAD, 1, 1);
        s.outputs.remove(HEAD);
        s.state.remove_output(HEAD);
        present(s);
        assert!(!child.focused(s));
        child.close(s);
        present(s);
        assert!(!focused(&mut f));
        let s = &mut f.session;
        let chosen = move_on.then(|| ordinary(s, "different"));
        let newer = s.state.focused_target();
        assert_eq!(newer.is_some(), move_on);
        let output = s.state.virtual_output(HEAD, 0, 1., 96, 64).unwrap();
        s.state
            .connect_workspace(HEAD, &output.head, "Virtual-1")
            .unwrap();
        s.outputs.insert(HEAD, output);
        let fresh = s.workspace_output(HEAD).unwrap();
        assert_ne!(fresh, home.output);
        s.state.update_workspaces().unwrap();
        submit(s, HEAD, 2, 2);
        assert!(!f.session.state.flipped(1, 1, ms(11)));
        assert!(!focused(&mut f));
        assert!(f.session.state.discard_scanout(2, 2));
        assert!(!focused(&mut f));
        submit(&mut f.session, HEAD, 2, 3);
        assert!(f.session.state.flipped(2, 3, ms(23)));
        if let Some(mut chosen) = chosen {
            assert_eq!(f.session.state.focused_target(), newer);
            assert!(chosen.focused(&mut f.session));
            assert!(!focused(&mut f));
        } else {
            typing(
                &mut f,
                Target {
                    output: fresh,
                    ..home
                },
            );
        }
    }
}

#[test]
fn a_previous_transfer_to_the_same_copy_does_not_authorize_a_later_election() {
    let mut f = setup();
    let copy = share(&mut f.session);
    let mut queue = pointer(&mut f);
    let s = &mut f.session;
    let home = s.state.focused_target().unwrap();
    let mut child = configure(s, "viewer");
    // Select the still-displayed copy and then its home without presenting
    // another frame. Switching between copies keeps the same keyboard client.
    for (time, x, target) in [(1, 120., copy), (4, 24., home)] {
        s.input(TestInput::Motion(x, 32., time));
        s.input(TestInput::Button(0x110, true, time + 1));
        s.input(TestInput::Button(0x110, false, time + 2));
        assert_eq!(s.state.focused_target(), Some(target));
    }
    assert_eq!(s.displayed_role(copy), Some(Role::Preview));
    assert!(focused(&mut f));
    let mut events = Pointer::default();
    queue.dispatch_pending(&mut events).unwrap();
    events.0.clear();
    let s = &mut f.session;
    child.map(s);
    assert_eq!(
        s.workspace_scene()
            .unwrap()
            .control()
            .owner(copy.placement.window),
        Some(copy)
    );
    submit(s, HEAD, 1, 1);
    assert!(s.state.flipped(1, 1, ms(10)));
    assert!(child.focused(s));
    s.input(TestInput::Motion(120., 32., 11));
    s.input(TestInput::Button(0x110, true, 12));
    s.input(TestInput::Button(0x110, false, 13));
    assert!(child.focused(s));
    assert!(!focused(&mut f));
    queue.dispatch_pending(&mut events).unwrap();
    assert!(
        !events
            .0
            .iter()
            .any(|ev| matches!(ev, Event::Enter { .. } | Event::Button { .. })),
        "{:?}",
        events.0
    );
}

#[test]
fn an_interrupted_handoff_survives_chained_unplug_and_reversed_first_flips() {
    enum Home {
        Return,
        Unplug,
        Park,
        AlreadyParked,
    }
    for home in [Home::Return, Home::Unplug, Home::Park, Home::AlreadyParked] {
        let mut f = setup();
        let s = &mut f.session;
        add_right(s);
        let terminal = s.state.focused_target().unwrap();
        let other = s.workspace_output(1).unwrap();
        let page = s
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(other)
            .unwrap();
        let mut peer = ordinary(s, "other-output");
        let id = s.state.focused_target().unwrap().placement.window;
        s.workspace_move_home(id, page).unwrap();
        present(s);
        assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
        present(s);
        let mut child = configure(s, "viewer");
        child.map(s);
        submit(s, HEAD, 1, 1);
        s.outputs.remove(HEAD);
        s.state.remove_output(HEAD);
        present(s);
        assert!(!peer.focused(s));
        s.outputs.clear();
        s.state.retire_scanout(1);
        s.state.update_workspaces().unwrap();
        for i in 0..2 {
            let output = s
                .state
                .virtual_output(i, i as i32 * 96, 1., 96, 64)
                .unwrap();
            s.state
                .connect_workspace(i, &output.head, &format!("Virtual-{}", i + 1))
                .unwrap();
            s.outputs.push(output);
        }
        s.state.update_workspaces().unwrap();
        submit(s, 1, 2, 1);
        submit(s, HEAD, 2, 2);
        assert!(s.state.flipped(2, 1, ms(19)));
        if matches!(home, Home::AlreadyParked) {
            assert!(s.state.discard_scanout(2, 2));
            s.state.park_workspace(HEAD);
            s.state.enter_scanout();
            assert!(peer.focused(s));
            assert!(!child.focused(s));
            continue;
        }
        s.state.enter_scanout();
        assert!(!peer.focused(s));
        assert!(!child.focused(s));
        assert!(!s.state.flipped(1, 1, ms(20)));
        // A second receipt on the peer must not cut ahead of the home.
        submit(s, 1, 2, 3);
        assert!(s.state.flipped(2, 3, ms(21)));
        assert!(!peer.focused(s));
        if !matches!(home, Home::Return) {
            if matches!(home, Home::Unplug) {
                s.outputs.remove(HEAD);
                s.state.remove_output(HEAD);
            } else {
                assert!(s.state.discard_scanout(2, 2));
                s.state.park_workspace(HEAD);
            }
            s.state.update_workspaces().unwrap();
            assert!(!s.state.flipped(2, 2, ms(22)));
            submit(s, 1, 2, 4);
            assert!(!peer.focused(s));
            assert!(s.state.flipped(2, 4, ms(25)));
            assert!(peer.focused(s));
            assert!(!child.focused(s));
        } else {
            assert!(s.state.flipped(2, 2, ms(22)));
            assert!(child.focused(s));
            assert!(!peer.focused(s));
            assert_eq!(
                s.state.focused_target().unwrap().placement.workspace,
                terminal.placement.workspace
            );
        }
    }
}
