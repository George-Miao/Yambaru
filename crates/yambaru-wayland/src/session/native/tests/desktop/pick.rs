use std::task::Poll;

use super::{
    Action, Event, Fixture, GraphicsConfig, HEAD, Session, TestInput, add_tile, desktop_at, press,
    shortcut, two_tiles,
};
use crate::{Feedback, Picked};

const LEFT: u32 = 0x110;
const ENTER: u32 = 28;

fn place() -> Fixture {
    let mut f = add_tile(desktop_at(320, 240));
    f.session.input(TestInput::Motion(80., 120., 1));
    f
}

fn place_with_private_app(app: &str) -> Fixture {
    let mut f = place();
    f.session
        .configure_scene(
            GraphicsConfig {
                private_apps: vec![app.into()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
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

fn present_sample(s: &mut Session) {
    s.state.paint_cast();
    s.present_workspaces().unwrap();
    s.state.paint_cast();
    assert!(s.take_screenshot().is_none());
    assert!(s.take_export().is_none());
}

fn confirm_color(s: &mut Session) {
    assert!(s.begin_color_pick());
    s.present_workspaces().unwrap();
    click(s);
    present_sample(s);
    s.present_workspaces().unwrap();
    press(s, ENTER);
}

#[test]
fn only_the_sample_the_user_saw_can_be_shared() {
    use std::io::Write;

    let mut f = place();
    let s = &mut f.session;
    let target = s.state.workspace_target_at((80., 120.).into()).unwrap();
    let focus = s.workspace_keyboard();
    assert!(s.begin_color_pick());
    assert!(!s.begin_window_pick());
    s.present_workspaces().unwrap();
    let Feedback::Say(prompt) = s.feedback() else {
        panic!("no picking prompt")
    };
    assert_eq!(
        prompt.to_string(),
        "Color picker. Click a pixel on a window. Escape cancels."
    );
    click(s);
    press(s, ENTER);
    present_sample(s);
    assert_eq!(s.feedback(), Feedback::Pending);
    s.input(TestInput::Key(ENTER, true, 4));
    s.present_workspaces().unwrap();
    let Feedback::Say(prompt) = s.feedback() else {
        panic!("missing preview")
    };
    assert_eq!(
        prompt.to_string(),
        "Color selected. Enter shares the sRGB value. Escape cancels."
    );
    s.input(TestInput::Key(ENTER, false, 5));
    assert_eq!(s.poll_pick(), Poll::Pending);
    // The client repaints after the preview. Enter must not authorize a
    // second sample or promote the previous key press to confirmation.
    let mut replacement = tempfile::tempfile().unwrap();
    replacement
        .write_all(&[12, 36, 211, 255].repeat(64 * 64))
        .unwrap();
    f.client
        .attach_buffer(&f.queue.handle(), &f.surface, &replacement);
    f.dispatch();
    let s = &mut f.session;
    s.present_workspaces().unwrap();
    press(s, ENTER);
    let result = |rgb| Poll::Ready(Some(Picked::Color { target, rgb }));
    assert_eq!(s.poll_pick(), result([73; 3]));
    assert_eq!(s.poll_pick(), Poll::Ready(None));
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_keyboard(), focus);
    confirm_color(s);
    assert_eq!(s.poll_pick(), result([211, 36, 12]));
}

#[test]
fn a_transient_private_id_after_enter_revokes_only_the_confirmed_color() {
    let mut f = place_with_private_app("Vault");
    let s = &mut f.session;
    s.input(TestInput::Motion(240., 120., 1));
    let target = s.state.workspace_target_at((240., 120.).into()).unwrap();
    let focus = s.workspace_keyboard();
    confirm_color(s);

    // Both changes reach the compositor in one flush before the caller polls.
    let right = f.client.toplevel.as_ref().unwrap();
    right.set_app_id("Vault".into());
    right.set_app_id("Right".into());
    f.dispatch();
    let s = &mut f.session;
    assert_eq!(s.poll_pick(), Poll::Ready(None));
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_keyboard(), focus);

    confirm_color(s);
    assert_eq!(
        s.poll_pick(),
        Poll::Ready(Some(Picked::Color {
            target,
            rgb: [185; 3],
        }))
    );
}

#[test]
fn a_confirmed_color_survives_an_unrelated_tile_becoming_private() {
    let mut f = place_with_private_app("Vault");
    let s = &mut f.session;
    let target = s.state.workspace_target_at((80., 120.).into()).unwrap();
    let focus = s.workspace_keyboard();
    confirm_color(s);

    let right = f.client.toplevel.as_ref().unwrap();
    right.set_app_id("Vault".into());
    f.dispatch();
    let s = &mut f.session;
    assert_eq!(
        s.poll_pick(),
        Poll::Ready(Some(Picked::Color {
            target,
            rgb: [73; 3],
        }))
    );
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_keyboard(), focus);
}

#[test]
fn an_abandoned_sample_cannot_consume_the_next_capture() {
    for after_preview in [false, true] {
        let mut f = place();
        let s = &mut f.session;
        assert!(s.begin_color_pick());
        s.present_workspaces().unwrap();
        click(s);
        if after_preview {
            present_sample(s);
            s.present_workspaces().unwrap();
            press(s, ENTER);
            // Even one physical pixel in the same window changes the selection.
            s.input(TestInput::Motion(81., 120., 4));
        } else {
            s.state.paint_cast();
            s.present_workspaces().unwrap();
            // The client disappeared between the flip and readback.
            s.cancel_pick();
        }
        assert_eq!(s.poll_pick(), Poll::Ready(None));
        present_sample(s);
        shortcut(s, Action::ScreenshotOutput);
        s.state.paint_cast();
        s.present_workspaces().unwrap();
        s.state.paint_cast();
        let (receipt, shot) = s.take_screenshot().unwrap();
        assert_eq!((shot.width, shot.height), (320, 240));
        assert!(s.finish_screenshot(receipt));
    }
}

#[test]
fn a_private_target_or_stale_pixel_never_opens_color_review() {
    let mut f = place_with_private_app("Left");
    let s = &mut f.session;
    assert!(s.begin_color_pick());
    s.present_workspaces().unwrap();
    click(s);
    present_sample(s);
    s.present_workspaces().unwrap();
    press(s, ENTER);
    assert_eq!(s.poll_pick(), Poll::Pending);
    s.input(TestInput::Motion(240., 120., 4));
    s.present_workspaces().unwrap();
    s.input(TestInput::Motion(241., 120., 5));
    click(s);
    present_sample(s);
    s.present_workspaces().unwrap();
    press(s, ENTER);
    assert_eq!(s.poll_pick(), Poll::Pending);
    click(s);
    s.state.paint_cast();
    s.present_workspaces().unwrap();
    assert!(s.request_lock());
    s.state.paint_cast();
    assert_eq!(s.poll_pick(), Poll::Ready(None));
    assert!(s.take_screenshot().is_none());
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
    assert_eq!(s.poll_pick(), Poll::Pending);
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
    assert_eq!(s.poll_pick(), Poll::Pending);
    press(s, ENTER);
    assert_eq!(s.poll_pick(), Poll::Ready(Some(Picked::Window(target))));
    assert_eq!(s.poll_pick(), Poll::Ready(None));
    assert!(!s.begin_window_pick(), "old prompt is still displayed");
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_keyboard(), focus);
    assert!(s.take_screenshot().is_none());
}

#[test]
fn private_window_and_out_and_back_drag_never_arm_a_selection() {
    let mut f = place_with_private_app("Left");
    let s = &mut f.session;
    consent(s);
    press(s, ENTER);
    assert_eq!(s.poll_pick(), Poll::Pending);
    s.input(TestInput::Motion(240., 120., 4));
    s.present_workspaces().unwrap();
    s.input(TestInput::Button(LEFT, true, 5));
    s.input(TestInput::Motion(220., 120., 6));
    s.input(TestInput::Motion(240., 120., 7));
    s.input(TestInput::Button(LEFT, false, 8));
    s.present_workspaces().unwrap();
    press(s, ENTER);
    assert_eq!(s.poll_pick(), Poll::Pending);
    click(s);
    s.present_workspaces().unwrap();
    press(s, ENTER);
    let target = s.state.focused_target().unwrap();
    assert_eq!(s.poll_pick(), Poll::Ready(Some(Picked::Window(target))));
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
            _ => s.cancel_pick(),
        }
        assert_eq!(s.poll_pick(), Poll::Ready(None), "boundary {boundary}");
        assert!(s.take_screenshot().is_none());
    }
}

#[test]
fn a_small_head_or_busy_seat_never_swaps_in_an_invisible_prompt() {
    let mut tiny = two_tiles();
    tiny.session.input(TestInput::Motion(24., 40., 1));
    assert!(!tiny.session.begin_window_pick());
    assert!(!tiny.session.begin_color_pick());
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
    s.cancel_pick();
    s.present_workspaces().unwrap();
    let Feedback::Say(notice) = s.feedback() else {
        panic!("dismissed screenshot");
    };
    assert!(notice.to_string().starts_with("Screenshot picker."));
    press(s, 1);
    assert!(s.take_screenshot().is_none());
}
