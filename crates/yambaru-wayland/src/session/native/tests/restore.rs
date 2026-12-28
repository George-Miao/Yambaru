use wayland_client::Proxy;
use wayland_server::Resource;
use yambaru_core::control::{Role, Target};

use super::{Event, Fixture, HEAD, Session, attach, ms};
use crate::keyboard::Profile;
use crate::session::tests::{attach_window, configure_window};
use crate::{InitialPlacement, PlacementRules};

fn shortcut(f: &mut Fixture, key: u32) {
    for (code, down) in [(125, true), (key, true), (key, false), (125, false)] {
        f.session.state.native_event(Event::Key {
            device: 1,
            code,
            down,
            time: 1,
            cancelled: false,
        });
    }
}

fn switch(f: &mut Fixture, key: u32) {
    shortcut(f, key);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
}

fn first_workspace() -> (Fixture, Target, u64) {
    let mut f = Fixture::with_session(|listener| {
        let mut session = Session::new(
            listener,
            super::Target::Virtual {
                width: 96,
                height: 64,
            },
            || {},
        )
        .unwrap();
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        let state = &mut session.state;
        state.pointer_inside = false;
        state.keyboard_active = false;
        state.enable_desktop().unwrap();
        state
            .connect_workspace(HEAD, &session.outputs[0].head, "Virtual-1")
            .unwrap();
        session
    });
    f.session.present_workspaces().unwrap();
    assert_eq!(f.session.state.focus_id(), None);
    f.session.state.enter_scanout();
    let first = f.session.state.focused_target().unwrap();
    let original = f.session.state.focus_id().unwrap();
    (f, first, original)
}

#[test]
fn late_flip_of_a_relocated_first_map_preserves_the_resident_and_future_focus() {
    let (mut f, first, original) = first_workspace();
    let mut rules = PlacementRules::default();
    rules
        .try_insert(
            "Delayed".into(),
            InitialPlacement {
                output: Some("Virtual-1".into()),
                ..Default::default()
            },
        )
        .unwrap();
    f.session.install_placement_rules(rules);

    switch(&mut f, 109);
    let tail = f.session.displayed_workspace(first.output).unwrap().0;
    let waiting = configure_window(&mut f.session, &f.conn, &mut f.queue, &mut f.client);
    f.client
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("Delayed".into());
    f.dispatch();
    let app = f
        .session
        .workspace_scene()
        .unwrap()
        .desktop()
        .members(tail)
        .next()
        .unwrap();
    assert!(
        f.session
            .workspace_surface(app)
            .unwrap()
            .committed()
            .is_none()
    );
    switch(&mut f, 104);
    assert_eq!(
        f.session.workspace_keyboard(),
        Some((first.output, Some(first)))
    );

    // Submit the return to the provisional home while it is still empty.
    shortcut(&mut f, 109);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 1);
    assert_eq!(
        f.session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(first.output),
        Some(tail)
    );
    assert_eq!(
        f.session.displayed_workspace(first.output).unwrap().0,
        first.placement.workspace
    );

    // The explicit connector still displays the resident's workspace. Moving
    // the only member there retires the submitted destination before its flip.
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    f.client.attach_buffer(&f.queue.handle(), &waiting, &file);
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    let desktop = f.session.workspace_scene().unwrap().desktop();
    assert_eq!(desktop.output(tail), None);
    assert_eq!(desktop.home(app), Some(first.placement.workspace));
    assert_eq!(
        desktop.active(first.output),
        Some(first.placement.workspace)
    );
    assert!(f.session.state.flipped(1, 1, ms(10)));
    assert_eq!(f.session.workspace_keyboard(), None);
    assert_eq!(f.session.state.focus_id(), Some(original));

    f.submit(1, 2);
    assert_eq!(f.session.displayed_role(first), None);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    assert_eq!(
        f.session.workspace_keyboard(),
        Some((first.output, Some(first)))
    );
    assert_eq!(f.session.state.focus_id(), Some(original));

    // No input or new navigation may be needed to free the next ordinary map.
    let next = attach_window(&mut f.session, &file, &f.conn, &mut f.queue, &mut f.client);
    f.submit(1, 3);
    assert!(f.session.state.flipped(1, 3, ms(30)));
    let focused = f.session.state.keyboard.current_focus().unwrap();
    assert_eq!(focused.id().protocol_id(), next.id().protocol_id());
}

// Leave a replacement for the closed workspace in flight, not yet
// authoritative.
fn closing_second_workspace() -> (Fixture, Target, u64) {
    let (mut f, first, original) = first_workspace();
    let output = first.output;
    switch(&mut f, 109); // Super+PageDown to the empty tail.
    assert_eq!(f.session.workspace_keyboard(), Some((output, None)));
    assert_eq!(f.session.state.focus_id(), None);

    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let client = attach(&mut f.session, &file);
    f.session.present_workspaces().unwrap();
    let second = f.session.state.focused_target().unwrap();
    assert_ne!(first.placement.workspace, second.placement.workspace);
    assert_ne!(first.placement.window, second.placement.window);
    switch(&mut f, 104); // Super+PageUp.
    assert_eq!(f.session.workspace_keyboard(), Some((output, Some(first))));
    switch(&mut f, 109);
    assert_eq!(f.session.workspace_keyboard(), Some((output, Some(second))));
    assert_eq!(f.session.displayed_role(first), None);

    // Super+Q requests close; the live client destroys its role before exiting.
    // Stop between server dispatch and presentation. No more input follows.
    shortcut(&mut f, 16);
    f.dispatch();
    client.2.toplevel.as_ref().unwrap().destroy();
    client.0.flush().unwrap();
    f.dispatch();
    drop(client);
    f.dispatch();
    assert_eq!(f.session.state.focus_id(), None);
    f.session.state.update_workspaces().unwrap();
    let scene = f.session.workspace_scene().unwrap();
    assert_eq!(scene.desktop().output(second.placement.workspace), None);
    assert_eq!(
        scene.desktop().active(output),
        Some(first.placement.workspace)
    );
    assert_eq!(f.session.state.focus_id(), None);
    f.submit(1, 1);
    assert_eq!(f.session.displayed_role(first), None);
    assert_eq!(f.session.state.focus_id(), None);
    (f, first, original)
}

#[test]
fn closing_the_last_window_restores_focus_only_on_the_replacement_flip() {
    let (mut f, first, original) = closing_second_workspace();
    assert!(!f.session.state.flipped(2, 1, ms(1)));
    assert_eq!(f.session.state.focus_id(), None);
    assert!(f.session.state.flipped(1, 1, ms(2)));
    assert_eq!(f.session.displayed_role(first), Some(Role::Owner));
    assert_eq!(f.session.state.focus_id(), Some(original));
    assert_eq!(
        f.session.workspace_keyboard(),
        Some((first.output, Some(first)))
    );
}

#[test]
fn removing_the_output_cancels_the_in_flight_focus_recovery() {
    let (mut f, first, _) = closing_second_workspace();
    f.session.state.retire_scanout(HEAD);
    assert!(!f.session.state.flipped(1, 1, ms(2)));
    assert_eq!(f.session.displayed_role(first), None);
    assert_eq!(f.session.state.focus_id(), None);
    assert_eq!(f.session.workspace_keyboard(), None);
}

enum BeforeSecondClose {
    SameDispatch,
    Submitted,
    Reselected,
}

// The second connection owns two independent toplevels, not a parent/dialog
// pair. Retire the focused one before the hidden one in protocol order.
fn close_chain(order: BeforeSecondClose) -> (Fixture, Target, u64) {
    let (mut f, first, original) = first_workspace();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    switch(&mut f, 109);
    let (conn, mut queue, mut client, _surface) = attach(&mut f.session, &file);
    f.session.present_workspaces().unwrap();
    let second = f.session.state.focused_target().unwrap();
    let second_role = client.toplevel.take().unwrap();
    switch(&mut f, 109);
    let _third_surface = attach_window(&mut f.session, &file, &conn, &mut queue, &mut client);
    f.session.present_workspaces().unwrap();
    let third = f.session.state.focused_target().unwrap();
    assert_ne!(first.placement.workspace, second.placement.workspace);
    assert_ne!(second.placement.workspace, third.placement.workspace);
    assert_eq!(f.session.displayed_role(second), None);
    assert_eq!(
        f.session.workspace_keyboard(),
        Some((first.output, Some(third)))
    );

    client.toplevel.unwrap().destroy();
    if !matches!(order, BeforeSecondClose::SameDispatch) {
        conn.flush().unwrap();
        f.dispatch();
        f.session.state.update_workspaces().unwrap();
        let active = |f: &Fixture| {
            f.session
                .workspace_scene()
                .unwrap()
                .desktop()
                .active(first.output)
        };
        assert_eq!(active(&f), Some(second.placement.workspace));
        assert_eq!(f.session.state.focus_id(), None);
        if matches!(order, BeforeSecondClose::Submitted) {
            f.submit(1, 1);
        } else {
            // Keyboard shortcuts are blocked until the replacement presents.
            // Explicit workspace commands can supersede that automatic choice.
            f.session
                .workspace_activate(first.placement.workspace)
                .unwrap();
            assert_eq!(active(&f), Some(first.placement.workspace));
            f.session
                .workspace_activate(second.placement.workspace)
                .unwrap();
            assert_eq!(active(&f), Some(second.placement.workspace));
            assert_eq!(f.session.state.focus_id(), None);
        }
    }
    second_role.destroy();
    conn.flush().unwrap();
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    let desktop = f.session.workspace_scene().unwrap().desktop();
    assert_eq!(desktop.output(third.placement.workspace), None);
    assert_eq!(desktop.output(second.placement.workspace), None);
    assert_eq!(
        desktop.active(first.output),
        Some(first.placement.workspace)
    );
    assert_eq!(f.session.state.focus_id(), None);
    if matches!(order, BeforeSecondClose::Submitted) {
        assert!(f.session.state.flipped(1, 1, ms(1)));
        assert_eq!(f.session.displayed_role(first), None);
        assert_eq!(f.session.state.focus_id(), None);
    }
    f.submit(1, 2);
    assert_eq!(f.session.state.focus_id(), None);
    (f, first, original)
}

fn confirm_survivor((mut f, first, original): (Fixture, Target, u64)) {
    assert!(f.session.state.flipped(1, 2, ms(2)));
    assert_eq!(f.session.displayed_role(first), Some(Role::Owner));
    assert_eq!(f.session.state.focus_id(), Some(original));
    assert_eq!(
        f.session.workspace_keyboard(),
        Some((first.output, Some(first)))
    );
}

#[test]
fn two_workspace_closes_in_one_dispatch_restore_the_survivor() {
    confirm_survivor(close_chain(BeforeSecondClose::SameDispatch));
}

#[test]
fn a_late_flip_of_the_retired_middle_workspace_cannot_consume_recovery() {
    confirm_survivor(close_chain(BeforeSecondClose::Submitted));
}

#[test]
fn explicit_navigation_to_a_retired_workspace_does_not_retarget() {
    let (mut f, first, _) = close_chain(BeforeSecondClose::Reselected);
    assert!(f.session.state.flipped(1, 2, ms(2)));
    assert_eq!(f.session.displayed_role(first), Some(Role::Owner));
    assert_eq!(f.session.state.focus_id(), None);
}
