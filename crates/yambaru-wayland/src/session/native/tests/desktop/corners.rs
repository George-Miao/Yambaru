use std::time::Instant;

use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

use super::{Action, Event, Fixture, HEAD, Session, TestInput, desktop, press, shortcut};
use crate::{OverviewCorners, WorkspaceMode};

fn enter(session: &mut Session) -> Instant {
    session.input(TestInput::Motion(40., 20., 1));
    session.input(TestInput::Motion(1., 1., 2));
    session.state.corner_deadline().unwrap()
}

fn armed() -> (Fixture, Instant) {
    let mut f = desktop();
    let mut corners = OverviewCorners::default();
    corners
        .try_insert("Virtual-1".into(), &["top-left".into()])
        .unwrap();
    f.session.install_overview_corners(corners);
    let deadline = enter(&mut f.session);
    (f, deadline)
}

#[test]
fn a_transient_interruption_cannot_reopen_the_overview_on_a_stale_wake() {
    let (mut f, mut deadline) = armed();
    let s = &mut f.session;
    let focus = s.state.focused_target().unwrap();
    let interruptions: [fn(&mut Session); 4] = [
        |s| press(s, 30),
        |s| {
            s.state.native_event(Event::Axis {
                device: 1,
                frame: AxisFrame::new(3)
                    .source(AxisSource::Wheel)
                    .value(Axis::Vertical, 15.),
            })
        },
        |s| s.state.native_event(Event::DeviceLost { device: 1 }),
        |s| {
            s.state.set_presenting(true);
            s.state.set_presenting(false);
        },
    ];
    for interrupt in interruptions {
        interrupt(s);
        s.input(TestInput::Motion(2., 0., 4));
        s.state.tick_corner(deadline);
        s.present_workspaces().unwrap();
        assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Idle);
        assert_eq!(s.state.focused_target(), Some(focus));
        deadline = enter(s);
    }
    s.state.tick_corner(deadline);
    s.present_workspaces().unwrap();
    assert_eq!(
        s.workspace_status(HEAD).unwrap().mode,
        WorkspaceMode::Overview
    );
}

#[test]
fn a_pending_picker_and_lock_keep_the_seat_even_at_the_old_deadline() {
    let (mut f, deadline) = armed();
    let s = &mut f.session;
    shortcut(s, Action::Screenshot);
    s.state.tick_corner(deadline);
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Idle);
    s.input(TestInput::Motion(40., 20., 1));
    s.input(TestInput::Motion(1., 1., 2));
    assert!(s.state.corner_deadline().is_none());
    press(s, 1);
    s.present_workspaces().unwrap();
    let deadline = enter(s);
    assert!(s.state.request_lock());
    s.state.tick_corner(deadline);
    assert!(s.state.corner_deadline().is_none());
    assert!(s.state.locked());
    assert!(s.state.workspace_target_at((1., 1.).into()).is_none());
}

#[test]
fn unplug_removes_the_trigger_with_its_output() {
    let (mut f, deadline) = armed();
    f.session.input(TestInput::RemoveOutput(HEAD));
    assert!(f.session.state.corner_deadline().is_none());
    f.session.state.tick_corner(deadline);
    assert!(f.session.workspace_status(HEAD).is_none());
}
