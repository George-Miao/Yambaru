use wayland_client::protocol::wl_keyboard::KeyState;

use super::{
    Action, Client, Fixture, GraphicsConfig, HEAD, TestInput, add_right, ms, press,
    render_screenshot, shortcut, two_tiles,
};

fn show(f: &mut Fixture, frame: u64) {
    f.submit(1, frame);
    assert!(f.session.state.flipped(1, frame, ms(frame as u32 * 10)));
}

fn pick() -> Fixture {
    let mut f = two_tiles();
    f.session.input(TestInput::Motion(24., 40., 1));
    shortcut(&mut f.session, Action::Screenshot);
    f
}

#[test]
fn click_selects_the_outlined_window_not_keyboard_focus() {
    let mut f = pick();
    let focus = f.session.state.focused_target().unwrap();
    f.submit(1, 1);
    // The two-tone outline is inside the fitted body, not the tile.
    let pixel = |x: usize| &f.slot.0[40 * 400 + x * 4..][..3];
    assert_eq!(pixel(0), [44, 30, 18]);
    assert_eq!(pixel(1), [255; 3]);
    assert_eq!(pixel(2), [73; 3]);
    assert_eq!(pixel(46), [255; 3]);
    assert_eq!(pixel(48), [185; 3]);
    // A queued prompt is not permission for an invisible Enter or click.
    press(&mut f.session, 28);
    f.session.input(TestInput::Button(0x110, true, 2));
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.input(TestInput::Button(0x110, false, 3));
    f.session.input(TestInput::Button(0x110, true, 4));
    f.session.input(TestInput::Button(0x110, false, 5));
    let (receipt, image) = render_screenshot(&mut f, 2);
    assert_eq!((image.width, image.height), (48, 48));
    assert!(
        image
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [73, 73, 73, 255])
    );
    assert_eq!(f.session.state.focused_target(), Some(focus));
    assert!(f.session.finish_screenshot(receipt));
}

#[test]
fn reverse_drag_crops_both_tiles_and_clips_the_frozen_cursor() {
    let mut f = two_tiles();
    f.session.input(TestInput::Motion(71., 49., 1));
    shortcut(&mut f.session, Action::Screenshot);
    show(&mut f, 1);
    press(&mut f.session, 46);
    // A toggle must itself be visible before it authorizes saving a cursor.
    press(&mut f.session, 28);
    show(&mut f, 2);
    f.session.input(TestInput::Button(0x110, true, 4));
    f.session.input(TestInput::Motion(36., 32., 5));
    show(&mut f, 3);
    assert_eq!(&f.slot.0[40 * 400 + 37 * 4..][..3], [255; 3]);
    f.session.input(TestInput::Button(0x110, false, 6));
    f.session.input(TestInput::Motion(55., 40., 7));
    let (receipt, image) = render_screenshot(&mut f, 4);
    assert_eq!((image.width, image.height), (36, 18));
    for (index, &pixel) in image.bgra.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 36, index / 36);
        let value = if (x <= 6 && y <= 1) || (x <= 1 && y <= 6) {
            255
        } else if x < 12 {
            73
        } else {
            185
        };
        assert_eq!(pixel, [value, value, value, 255], "at {x},{y}");
    }
    assert!(f.session.finish_screenshot(receipt));
}

#[test]
fn enter_uses_the_display_under_the_pointer_only_after_its_own_flip() {
    let mut f = two_tiles();
    add_right(&mut f.session);
    f.session.input(TestInput::Motion(24., 40., 1));
    shortcut(&mut f.session, Action::Screenshot);
    f.session.present_workspaces().unwrap();
    f.session.input(TestInput::Motion(120., 40., 2));
    press(&mut f.session, 28);
    f.session.present_workspaces().unwrap();
    press(&mut f.session, 28);
    f.session.state.paint_cast();
    f.session.present_workspaces().unwrap();
    f.session.state.paint_cast();
    let (receipt, image) = f.session.take_screenshot().unwrap();
    assert_eq!((image.width, image.height), (96, 64));
    assert!(
        image
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [23, 18, 13, 255])
    );
    assert!(f.session.finish_screenshot(receipt));
}

#[test]
fn cancellation_drains_pointer_and_key_pairs_through_prompt_removal() {
    let mut f = pick();
    let mut queue = f.conn.new_event_queue();
    f.conn.display().get_registry(&queue.handle(), ());
    let mut client = Client::default();
    for _ in 0..2 {
        assert_eq!(f.done(), []);
        queue.dispatch_pending(&mut client).unwrap();
    }
    show(&mut f, 1);
    let edge = 40 * 400 + 46 * 4;
    assert_eq!(f.slot.0[edge..edge + 3], [255; 3]);
    f.session.input(TestInput::Button(0x110, true, 3));
    f.session.input(TestInput::Motion(52., 33., 4));
    press(&mut f.session, 1);
    f.session.input(TestInput::Button(0x110, false, 5));
    f.session.input(TestInput::Key(30, true, 6));
    f.session.input(TestInput::Button(0x110, true, 7));
    assert!(f.session.state.grab_owner().is_none());
    f.session.state.paint_cast();
    show(&mut f, 2);
    // The reused slot must show the client again, not a retained outline.
    assert_eq!(f.slot.0[edge..edge + 3], [73; 3]);
    assert_eq!(&f.slot.0[20 * 400 + 24 * 4..][..3], [73; 3]);
    f.session.input(TestInput::Key(30, false, 8));
    f.session.input(TestInput::Button(0x110, false, 9));
    f.session.state.paint_cast();
    assert!(f.session.take_screenshot().is_none());
    press(&mut f.session, 30);
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    assert_eq!(
        client.keys,
        [(30, KeyState::Pressed), (30, KeyState::Released)]
    );
    f.session.input(TestInput::Button(0x110, true, 10));
    assert_eq!(
        f.session.state.grab_owner(),
        Some(crate::GrabOwner::Implicit)
    );
    f.session.input(TestInput::Button(0x110, false, 11));
}

#[test]
fn private_click_cancelled_drag_and_return_to_origin_never_expand_to_a_capture() {
    for case in 0..4 {
        let mut f = two_tiles();
        if case == 0 {
            f.session
                .configure_scene(
                    GraphicsConfig {
                        private_apps: vec!["Left".into()],
                        ..Default::default()
                    },
                    None,
                )
                .unwrap();
        }
        f.session.input(TestInput::Motion(24., 40., 1));
        shortcut(&mut f.session, Action::Screenshot);
        show(&mut f, 1);
        f.session.input(TestInput::Button(0x110, true, 2));
        if case != 0 {
            f.session.input(TestInput::Motion(48., 32., 3));
        }
        match case {
            1 => f.session.input(TestInput::CancelButton(0x110, 4)),
            2 => f.session.input(TestInput::Motion(24., 40., 4)),
            3 => {
                f.session.input(TestInput::Button(0x111, true, 4));
                f.session.input(TestInput::Button(0x111, false, 5));
            }
            _ => {}
        }
        if case != 1 {
            f.session.input(TestInput::Button(0x110, false, 6));
        }
        f.session.state.paint_cast();
        show(&mut f, 2);
        f.session.state.paint_cast();
        assert!(f.session.take_screenshot().is_none());
        f.session.input(TestInput::Button(0x110, true, 7));
        assert_eq!(
            f.session.state.grab_owner(),
            Some(crate::GrabOwner::Implicit)
        );
        f.session.input(TestInput::Button(0x110, false, 8));
    }
}

#[test]
fn lock_and_output_loss_revoke_a_drag_before_release() {
    for lock in [false, true] {
        let mut f = pick();
        show(&mut f, 1);
        f.session.input(TestInput::Button(0x110, true, 2));
        f.session.input(TestInput::Motion(45., 32., 3));
        show(&mut f, 2);
        assert!(f.session.state.cast_deadline().is_some());
        if lock {
            assert!(f.session.request_lock());
        } else {
            f.session.input(TestInput::RemoveOutput(HEAD));
        }
        f.session.input(TestInput::Button(0x110, false, 4));
        assert!(f.session.state.cast_deadline().is_none());
        assert!(f.session.take_screenshot().is_none());
    }
}
