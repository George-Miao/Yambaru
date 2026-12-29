use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Motion};
use yambaru_core::Subscription;
use yambaru_core::control::Transfer;
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;

use super::common::{BTN_LEFT, Client, isolated};
use super::{Server, head, no_buttons, server, target};

const BTN_RIGHT: u32 = 0x111;

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn withdrawal_during_press() {
    isolated(
        "capture::withdrawal_during_press",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| withdraw(runtime, server)),
    );
}

fn withdraw(runtime: &Path, server: &Server) {
    let ((panel, home), (dock, other)) = server.call(|s| {
        s.workspace_open_on(0).unwrap();
        (head(s, 0), head(s, 1))
    });
    let mut origin = Client::configured(runtime, "Origin", 320, 480);
    origin.present(320, 480);
    let window = server.call(|s| {
        s.workspace_open_on(0).unwrap();
        s.workspace_scene()
            .unwrap()
            .desktop()
            .windows()
            .next()
            .unwrap()
    });
    let mut neighbor = Client::configured(runtime, "Neighbor", 320, 480);
    neighbor.present(320, 480);
    let a = target(window, panel, home);
    let b = target(window, dock, other);
    server.refresh(move |s| {
        s.workspace_layout(other, Mode::Master).unwrap();
        s.workspace_subscribe(other, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(window, "docs").unwrap();
    });

    // The transfer button stays consumed even if its new owner disappears
    // and the hardware repeats the down over another client's window.
    server.input(Motion(960., 240., 1));
    server.input(Button(BTN_LEFT, true, 2));
    origin.expect(Event::PreferredScale(180));
    server.refresh(move |s| s.workspace_unshare(window, "docs").unwrap());
    server.input(Motion(480., 200., 3));
    neighbor.expect(Event::PointerEnter { x: 160., y: 200. });
    server.input(Button(BTN_LEFT, true, 4));
    server.input(Button(BTN_LEFT, false, 5));
    no_buttons(&mut origin);
    no_buttons(&mut neighbor);

    // This time the origin really receives the press. Losing its placement
    // must cancel the deferred transfer and drain releases before re-entry.
    server.refresh(move |s| s.workspace_share(window, "docs").unwrap());
    server.refresh(move |s| assert_eq!(s.workspace_focus(b).unwrap(), Transfer::Applied));
    server.input(Motion(960., 240., 6));
    server.input(Button(BTN_LEFT, true, 7));
    origin.left_button(true, 7);
    server.call(move |s| assert_eq!(s.workspace_focus(a).unwrap(), Transfer::Deferred));
    server.input(Button(BTN_RIGHT, true, 8));
    origin.take("second press", |event| {
        matches!(
            event,
            Event::Button {
                button: BTN_RIGHT,
                pressed: true,
                time: 8,
                ..
            }
        )
    });
    server.refresh(move |s| s.workspace_unshare(window, "docs").unwrap());
    server.call(|s| assert_eq!(s.workspace_scene().unwrap().control().pending(), None));
    server.input(Motion(480., 200., 9));
    server.input(Button(BTN_LEFT, false, 10));
    server.input(Button(BTN_RIGHT, false, 11));
    neighbor.expect(Event::PointerEnter { x: 160., y: 200. });
    no_buttons(&mut origin);
    no_buttons(&mut neighbor);
    server.input(Button(BTN_LEFT, true, 12));
    server.input(Button(BTN_LEFT, false, 13));
    neighbor.left_button(true, 12);
    neighbor.left_button(false, 13);
    no_buttons(&mut origin);
}
