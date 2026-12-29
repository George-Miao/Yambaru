use std::task::Poll;

use super::{
    Action, Event, Fixture, GraphicsConfig, HEAD, Session, TestInput, add_tile, desktop_at, press,
    shortcut, two_tiles,
};
use crate::Feedback;

const LEFT: u32 = 0x110;
const ENTER: u32 = 28;

fn place() -> Fixture {
    let mut f = add_tile(desktop_at(320, 240));
    f.session.input(TestInput::Motion(80., 120., 1));
    f
}

fn click(s: &mut Session) {
    s.input(TestInput::Button(LEFT, true, 2));
    s.input(TestInput::Button(LEFT, false, 3));
}

fn consent(s: &mut Session) {
    assert!(s.begin_window_pick());
    s.present_workspaces().unwrap();
    click(s);
    s.present_workspaces().unwrap();
}

#[test]
fn only_a_fresh_enter_on_the_visible_selection_returns_the_clicked_owner() {
    let mut f = place();
    let s = &mut f.session;
    let focus = s.workspace_keyboard();
    let target = s.state.workspace_target_at((80., 120.).into()).unwrap();
    assert_ne!(s.state.focused_target(), Some(target));
    assert!(s.begin_window_pick());
    assert!(!s.begin_window_pick());
    assert_eq!(s.feedback(), Feedback::Pending);
    click(s);
    s.present_workspaces().unwrap();
    let Feedback::Say(select) = s.feedback() else {
        panic!("missing prompt");
    };
    assert_eq!(
        select.to_string(),
        "Window picker. Click a window to select it. Escape cancels."
    );
    press(s, ENTER);
    press(s, 46);
    assert_eq!(s.poll_window_pick(), Poll::Pending);
    click(s);
    assert_eq!(s.feedback(), Feedback::Pending);
    s.input(TestInput::Key(ENTER, true, 4));
    s.present_workspaces().unwrap();
    let Feedback::Say(share) = s.feedback() else {
        panic!("missing selection");
    };
    assert_eq!(
        share.to_string(),
        "Window selected. Enter shares its ID. Escape cancels."
    );
    s.input(TestInput::Key(ENTER, false, 5));
    assert_eq!(s.poll_window_pick(), Poll::Pending);
    press(s, ENTER);
    assert_eq!(s.poll_window_pick(), Poll::Ready(Some(target)));
    assert_eq!(s.poll_window_pick(), Poll::Ready(None));
    assert!(!s.begin_window_pick(), "old prompt is still displayed");
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_keyboard(), focus);
    assert!(s.take_screenshot().is_none());
}

#[test]
fn private_window_and_out_and_back_drag_never_arm_a_selection() {
    let mut f = place();
    let s = &mut f.session;
    s.configure_scene(
        GraphicsConfig {
            private_apps: vec!["Left".into()],
            ..Default::default()
        },
        None,
    )
    .unwrap();
    consent(s);
    press(s, ENTER);
    assert_eq!(s.poll_window_pick(), Poll::Pending);
    s.input(TestInput::Motion(240., 120., 4));
    s.present_workspaces().unwrap();
    s.input(TestInput::Button(LEFT, true, 5));
    s.input(TestInput::Motion(220., 120., 6));
    s.input(TestInput::Motion(240., 120., 7));
    s.input(TestInput::Button(LEFT, false, 8));
    s.present_workspaces().unwrap();
    press(s, ENTER);
    assert_eq!(s.poll_window_pick(), Poll::Pending);
    click(s);
    s.present_workspaces().unwrap();
    press(s, ENTER);
    let target = s.state.focused_target().unwrap();
    assert_eq!(s.poll_window_pick(), Poll::Ready(Some(target)));
    assert!(s.take_screenshot().is_none());
}

#[test]
fn a_late_boundary_in_the_same_dispatch_still_revokes_consent() {
    for boundary in 0..6 {
        let mut f = place();
        let s = &mut f.session;
        consent(s);
        s.input(TestInput::Key(ENTER, true, 4));
        match boundary {
            0 => s.input(TestInput::Motion(240., 120., 5)),
            1 => s.input(TestInput::Button(0x111, true, 5)),
            2 => s.state.native_event(Event::Key {
                device: 0,
                code: ENTER,
                down: false,
                time: 5,
                cancelled: true,
            }),
            3 => s.input(TestInput::RemoveOutput(HEAD)),
            4 => assert!(s.request_lock()),
            _ => s.cancel_window_pick(),
        }
        assert_eq!(
            s.poll_window_pick(),
            Poll::Ready(None),
            "boundary {boundary}"
        );
        assert!(s.take_screenshot().is_none());
    }
}

#[test]
fn a_small_head_or_busy_seat_never_swaps_in_an_invisible_prompt() {
    let mut tiny = two_tiles();
    tiny.session.input(TestInput::Motion(24., 40., 1));
    assert!(!tiny.session.begin_window_pick());
    tiny.session.input(TestInput::Button(LEFT, true, 2));
    assert_eq!(
        tiny.session.state.grab_owner(),
        Some(crate::GrabOwner::Implicit)
    );

    let mut f = place();
    let s = &mut f.session;
    s.input(TestInput::Button(LEFT, true, 2));
    assert!(!s.begin_window_pick());
    s.input(TestInput::Button(LEFT, false, 3));
    shortcut(s, Action::Screenshot);
    assert!(!s.begin_window_pick());
    s.cancel_window_pick();
    s.present_workspaces().unwrap();
    let Feedback::Say(notice) = s.feedback() else {
        panic!("dismissed screenshot");
    };
    assert!(notice.to_string().starts_with("Screenshot picker."));
    press(s, 1);
    assert!(s.take_screenshot().is_none());
}
