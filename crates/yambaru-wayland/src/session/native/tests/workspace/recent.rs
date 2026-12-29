//! A receipt from one output cannot stand in for the other one.

use super::super::{Event, Fixture, HEAD, Session, Target, attach};
use crate::keyboard::Profile;

mod park;

fn key(session: &mut Session, code: u32, down: bool) {
    session.state.native_event(Event::Key {
        device: 1,
        code,
        down,
        time: session.state.time(),
        cancelled: false,
    });
}

fn queue(session: &mut Session, head: usize) {
    let output = &mut session.outputs[head];
    session
        .state
        .draw_head(head, &mut session.renderer, &output.head, &mut output.image)
        .unwrap();
    session.state.submit_workspace(head);
}

#[test]
fn recent_switch_needs_a_clean_origin_and_presented_target_in_either_order() {
    let (mut f, _right, first, second) = park::two_heads();
    let session = &mut f.session;
    for (source, destination, expected) in [(0, 1, second), (1, 0, first)] {
        let old = session.state.focus_id().unwrap();
        key(session, 56, true);
        key(session, 15, true);
        key(session, 15, false);
        session.state.update_workspaces().unwrap();
        queue(session, source);
        assert!(session.state.confirm_scene(source, None));
        let (x, y) = if source == 0 { (90, 265) } else { (135, 398) };
        let accent = [0x80, 0xb5, 0xff];
        assert_eq!(session.workspace_pixel(source, x, y), Some(accent));
        assert_eq!(session.state.focus_id(), Some(old));
        key(session, 56, false);
        session.state.update_workspaces().unwrap();
        queue(session, source);
        queue(session, destination);
        assert_eq!(session.state.focus_id(), Some(old));
        // Head 1 flips first both times: destination, then origin.
        assert!(session.state.confirm_scene(1, None));
        assert_eq!(session.state.focus_id(), Some(old));
        assert!(session.state.confirm_scene(0, None));
        assert_ne!(session.workspace_pixel(source, x, y), Some(accent));
        if session.state.dirty {
            session.state.update_workspaces().unwrap();
            session.present_workspaces().unwrap();
        }
        assert_eq!(
            session.state.focused_target().unwrap().placement.window,
            expected
        );
        assert_ne!(session.state.focus_id(), Some(old));
    }
}
