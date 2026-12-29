use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Key, Motion, RemoveOutput};
use yambaru_core::Subscription;
use yambaru_core::control::{Role, Transfer};
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;

use super::common::{Client, isolated};
use super::{RED, Server, attach, head, pixel, server, target};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn confirmed_desktop() {
    isolated(
        "status::confirmed_desktop",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| exercise(runtime, server)),
    );
}

fn exercise(runtime: &Path, server: &Server) {
    let ((panel, home), (dock, other)) = server.call(|s| (head(s, 0), head(s, 1)));
    let mut app = Client::configured(runtime, "Shared", 320, 480);
    let a = server.call(move |s| {
        let desktop = s.workspace_scene().unwrap().desktop();
        let a = target(desktop.members(home).next().unwrap(), panel, home);
        assert_eq!(s.displayed_role(a), None, "provisional configure");
        a
    });
    let window = a.placement.window;
    let b = target(window, dock, other);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, RED);
    app.expect(Event::KeyboardFocus(true));
    let left = app.output();
    server.refresh(move |s| {
        assert_eq!(s.workspace_keyboard(), Some((panel, Some(a))));
        s.workspace_layout(other, Mode::Master).unwrap();
        s.workspace_subscribe(other, "shared", Subscription::Saved)
            .unwrap();
        s.workspace_share(window, "shared").unwrap();
        assert_eq!(
            s.displayed_workspace(dock),
            Some((other, Mode::Scroll, false))
        );
        assert_eq!(s.displayed_role(b), None);
    });
    let right = app.output();
    assert_ne!(left, right);
    server.refresh(move |s| {
        assert_eq!(pixel(s, 1, 480, 360), RED);
        assert_eq!(
            s.displayed_workspace(dock),
            Some((other, Mode::Master, false))
        );
        assert_eq!(s.displayed_role(a), Some(Role::Owner));
        assert_eq!(s.displayed_role(b), Some(Role::Preview));
        assert_eq!(s.workspace_focus(b).unwrap(), Transfer::Applied);
        // The new owner is still pictured as a preview. The previous
        // controller must not be advertised on either head in this interval.
        assert_eq!(s.displayed_role(a), Some(Role::Preview));
        assert_eq!(s.displayed_role(b), Some(Role::Preview));
        assert_eq!(s.workspace_keyboard().and_then(|(_, focus)| focus), None);
    });
    app.expect(Event::PreferredScale(180));
    server.refresh(move |s| {
        assert_eq!(s.workspace_keyboard(), Some((dock, Some(b))));
        s.workspace_hide(b.placement).unwrap();
        assert_eq!(s.displayed_role(b), Some(Role::Preview));
    });
    app.expect(Event::LeftOutput(right));
    server.refresh(move |s| {
        assert_eq!(s.displayed_role(b), None);
        assert_ne!(pixel(s, 1, 480, 360), RED);
        assert_eq!(s.displayed_role(a), Some(Role::Owner));
        s.workspace_unhide(b.placement).unwrap();
    });
    app.expect(Event::EnteredOutput(right));
    server.refresh(move |s| {
        assert_eq!(s.displayed_role(b), Some(Role::Preview));
        s.workspace_unshare(window, "shared").unwrap();
        s.workspace_share(window, "shared").unwrap();
        assert_eq!(s.displayed_role(b), None, "new join reused retired pixels");
    });

    server.refresh(move |s| {
        s.input(Motion(120., 120., 1));
        s.input(Key(125, true, 2));
        s.input(Key(24, true, 3));
        s.input(Key(24, false, 4));
        s.input(Key(125, false, 5));
        assert_eq!(
            s.displayed_workspace(panel),
            Some((home, Mode::Scroll, false))
        );
    });
    server.refresh(move |s| {
        assert_eq!(
            s.displayed_workspace(panel),
            Some((home, Mode::Scroll, true))
        );
        assert_eq!(s.displayed_role(a), None);
        assert_eq!(s.workspace_keyboard(), Some((panel, None)));
        s.input(Key(1, true, 6));
        s.input(Key(1, false, 7));
    });
    server.refresh(move |s| {
        let desktop = s.workspace_scene().unwrap().desktop();
        let tail = *desktop.list(panel).unwrap().last().unwrap();
        s.workspace_activate(tail).unwrap();
        assert_eq!(
            s.displayed_workspace(panel),
            Some((home, Mode::Scroll, false))
        );
    });
    app.expect(Event::LeftOutput(left));
    server.call(move |s| {
        let (_, tail) = head(s, 0);
        assert_ne!(tail, home);
        assert_eq!(
            s.displayed_workspace(panel),
            Some((tail, Mode::Scroll, false))
        );
        assert_eq!(s.displayed_role(a), None);
        assert_eq!(s.displayed_role(b), Some(Role::Owner));
        s.input(RemoveOutput(0));
        s.input(RemoveOutput(1));
        assert_eq!(s.displayed_workspace(panel), None);
        assert_eq!(s.displayed_workspace(dock), None);
        assert_eq!(s.displayed_role(b), None);
        assert_eq!(s.workspace_keyboard(), None);
    });
    app.expect(Event::LeftOutput(right));
    let replacement = server.call(move |s| {
        let output = s.workspace_replug(1).unwrap();
        assert_ne!(output, dock);
        assert_eq!(s.displayed_workspace(output), None);
        assert_eq!(s.workspace_keyboard(), None);
        output
    });
    app.output();
    let current = target(window, replacement, other);
    server.call(move |s| {
        assert_eq!(s.displayed_role(b), None);
        assert_eq!(s.displayed_role(current), Some(Role::Owner));
    });
    app.client.close().unwrap();
    server.call(move |s| {
        assert_eq!(s.displayed_role(current), None);
        assert_eq!(s.workspace_keyboard().and_then(|(_, focus)| focus), None);
    });
}
