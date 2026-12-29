//! Two independent Wayland connections on the opt-in headless session. The
//! server thread owns policy and rendering; clients observe the wire, not
//! fabricated protocol callbacks.

use std::path::Path;
use std::process::Command;

use common::{BTN_LEFT, Client, isolated};
use server::{Server, attach, head, pixel};
use yambaru::TestInput::{Button, Motion, RemoveOutput};
use yambaru_core::control::{Role, Target, Transfer};
use yambaru_core::layout::Mode;
use yambaru_core::{OutputId, Placement, Subscription, WindowId, WorkspaceId};
use yambaru_harness::{ClientEvent as Event, Surface};
use yambaru_wayland::Session;

mod capture;
#[path = "../support/common.rs"]
mod common;
mod expansion;
#[path = "../support/server.rs"]
mod server;
mod status;
mod transform;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn mixed_scale_transfers() {
    isolated(
        "mixed_scale_transfers",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| exercise(runtime, server)),
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn pan_without_reconfigure() {
    isolated(
        "pan_without_reconfigure",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| pan(runtime, server)),
    );
}

fn pan(runtime: &Path, server: &Server) {
    let (output, workspace) = server.call(|s| head(s, 0));
    let blue = [0, 0, 255];
    let mut clients = [("First", RED), ("Middle", GREEN), ("Last", blue)].map(|(name, rgb)| {
        server.call(|s| s.workspace_open_on(0).unwrap());
        let mut client = Client::configured(runtime, name, 320, 480);
        assert!(client.client.ack_configure());
        attach(&mut client, 320, rgb);
        client
    });

    // The newest column is centered at x=320 on overflow. Reveal its two
    // neighbors (origins -240, 80, 400), then move all three without a resize.
    server.refresh(move |s| s.workspace_pan(workspace, -240).unwrap());
    for client in &mut clients {
        client.sync();
        client.pending.clear();
    }
    server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        assert_eq!(scene.views(output).count(), 3);
        assert_eq!(pixel(s, 0, 128, 200), GREEN);
        assert_eq!(pixel(s, 0, 440, 200), blue);
    });
    server.input(Motion(300., 200., 1));
    server.input(Motion(302., 200., 2));
    clients[1].expect(Event::Motion { x: 222., y: 200. });

    server.refresh(move |s| s.workspace_pan(workspace, -80).unwrap());
    server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        assert_eq!(scene.views(output).count(), 3);
        for view in scene.views(output) {
            assert_eq!(scene.control().role(view.target), Some(Role::Owner));
        }
        assert_eq!(pixel(s, 0, 128, 200), RED);
        assert_eq!(pixel(s, 0, 440, 200), GREEN);
        assert_eq!(pixel(s, 0, 620, 200), blue);
    });
    server.input(Motion(304., 200., 3));
    clients[1].expect(Event::Motion { x: 144., y: 200. });
    for client in &mut clients {
        client.sync();
        assert!(
            !client.pending.iter().any(|event| matches!(
                event,
                Event::PreferredScale(_)
                    | Event::Configure { .. }
                    | Event::EnteredOutput(_)
                    | Event::LeftOutput(_)
            )),
            "transform-only pan changed client state: {:?}",
            client.pending
        );
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn expired_layout_wait_cannot_move_to_another_head() {
    isolated(
        "expired_layout_wait_cannot_move_to_another_head",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run(runtime, |server| {
                let ((_, a), (_, b)) = server.call(|s| (head(s, 0), head(s, 1)));
                let mut left = Client::configured(runtime, "Left", 320, 480);
                assert!(left.client.ack_configure());
                attach(&mut left, 320, RED);
                server.call(|s| s.workspace_open_on(1).unwrap());
                let mut right = Client::configured(runtime, "Right", 320, 480);
                assert!(right.client.ack_configure());
                attach(&mut right, 320, GREEN);
                // Leave both clients' new configures unanswered. B starts its
                // resize on the first due turn, before A can publish
                // separately.
                let bar = server.call(|s| {
                    assert_eq!(pixel(s, 0, 96, 200), RED);
                    assert_eq!(pixel(s, 1, 144, 300), GREEN);
                    pixel(s, 0, 420, 200)
                });
                assert_ne!(bar, RED);
                let (early, fitted) = server.at_deadline(
                    move |s| s.workspace_layout(a, Mode::Master).unwrap(),
                    move |s| {
                        let early = pixel(s, 0, 96, 200);
                        s.workspace_layout(b, Mode::Master).unwrap();
                        assert!(s.dispatch().unwrap());
                        (early, (pixel(s, 0, 96, 200), pixel(s, 0, 420, 200)))
                    },
                );
                left.configure(640, 480);
                right.configure(640, 480);
                assert_eq!(early, RED, "left presented before its layout deadline");
                assert_eq!(
                    fitted,
                    (bar, RED),
                    "right resize deferred an already due frame"
                );
            })
        },
    );
}

fn no_buttons(client: &mut Client) {
    client.sync();
    assert!(
        !client
            .pending
            .iter()
            .any(|e| matches!(e, Event::Button { .. })),
        "unexpected button edge: {:?}",
        client.pending
    );
}

fn last_configure(client: &mut Client, width: i32) -> u32 {
    client.configure(width, 480);
    client.sync();
    // The latest serial is the one this client can acknowledge. Activation
    // and size configures can be batched in either dispatch.
    client.client.pending_configure().unwrap()
}

fn target(window: WindowId, output: OutputId, workspace: WorkspaceId) -> Target {
    Target {
        placement: Placement { window, workspace },
        output,
    }
}

fn assert_pair(session: &Session, a: Target, b: Target, editor: WindowId, owner: Target) {
    let scene = session.workspace_scene().unwrap();
    let desktop = scene.desktop();
    let browser = a.placement.window;
    assert_eq!(desktop.home(browser), Some(a.placement.workspace));
    assert_eq!(desktop.home(editor), Some(a.placement.workspace));
    assert!(desktop.members(a.placement.workspace).eq([browser, editor]));
    assert!(desktop.members(b.placement.workspace).eq([browser]));
    assert_eq!(desktop.visible().count(), 3);
    let control = scene.control();
    assert_eq!(control.owner(browser), Some(owner));
    let feedback = control.feedback(browser).unwrap();
    assert_eq!(feedback.target, owner);
    for (view, x, width, scale) in [(a, 0, 320, 120), (b, 640, 640, 180)] {
        let slot = control.view(view).unwrap().slot;
        assert_eq!((slot.origin.x, slot.origin.y), (x, 0));
        assert_eq!((slot.size.width(), slot.size.height()), (width, 480));
        if view == owner {
            assert_eq!(control.role(view), Some(Role::Owner));
            assert_eq!(feedback.size, slot.size);
            assert_eq!(feedback.scale.units(), scale);
        } else {
            assert_eq!(control.role(view), Some(Role::Preview));
        }
    }
    let local = target(editor, a.output, a.placement.workspace);
    let slot = control.view(local).unwrap().slot;
    assert_eq!((slot.origin.x, slot.size.width()), (320, 320));
    assert!(control.outputs(editor).eq([a.output]));
}

fn exercise(runtime: &Path, server: &Server) {
    let ((panel, home), (dock, other)) = server.call(|s| {
        s.workspace_open_on(0).unwrap();
        (head(s, 0), head(s, 1))
    });
    let mut browser = Client::configured(runtime, "Browser", 320, 480);
    assert!(browser.client.ack_configure());
    attach(&mut browser, 320, RED);
    let left = browser.output();
    browser.expect(Event::OutputScale(left, 1));
    browser.expect(Event::PreferredScale(120));
    let window = server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        let window = scene.desktop().windows().next().unwrap();
        assert_eq!(scene.desktop().home(window), Some(home));
        s.workspace_open_on(0).unwrap();
        window
    });
    let a = target(window, panel, home);
    let b = target(window, dock, other);
    let mut editor = Client::configured(runtime, "Editor", 320, 480);
    editor.present(320, 480);
    let editor_output = editor.output();
    editor.expect(Event::OutputScale(editor_output, 1));
    editor.expect(Event::PreferredScale(120));
    let local = server.call(move |s| {
        let desktop = s.workspace_scene().unwrap().desktop();
        let local = desktop.members(home).find(|&id| id != window).unwrap();
        s.workspace_layout(other, Mode::Master).unwrap();
        s.workspace_subscribe(other, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(window, "docs").unwrap();
        local
    });
    let right = browser.output();
    assert_ne!(right, left);
    browser.expect(Event::OutputScale(right, 2));
    assert_eq!(browser.client.outputs()[&right].mode, Some((960, 720)));
    browser.sync();
    assert!(!browser.pending.iter().any(|event| matches!(
        event,
        Event::PreferredScale(180) | Event::Configure { width: 640, .. }
    )));
    let bar = server.call(move |s| {
        assert_pair(s, a, b, local, a);
        assert_eq!(pixel(s, 0, 128, 120), RED);
        assert_eq!(pixel(s, 0, 480, 120), [0; 3]);
        // Physical x = 240..720 on the 150% head is the 320-wide preview.
        let bar = pixel(s, 1, 128, 300);
        assert_ne!(bar, RED);
        assert_eq!(pixel(s, 1, 230, 300), bar);
        assert_eq!(pixel(s, 1, 250, 300), RED);
        assert_eq!(pixel(s, 1, 710, 300), RED);
        assert_eq!(pixel(s, 1, 730, 300), bar);
        bar
    });

    // A gutter is not a preview. A down there must not capture the pointer
    // or expose the next duplicate down and unmatched release to a client.
    server.input(Motion(700., 240., 0));
    server.input(Button(BTN_LEFT, true, 0));
    server.input(Motion(116., 218., 0));
    browser.sync();
    assert!(
        browser
            .pending
            .contains(&Event::PointerEnter { x: 116., y: 218. }),
        "gutter press captured pointer: {:?}",
        browser.pending
    );
    server.input(Button(BTN_LEFT, true, 0));
    server.input(Button(BTN_LEFT, false, 0));
    no_buttons(&mut browser);
    no_buttons(&mut editor);
    server.call(move |s| assert_pair(s, a, b, local, a));

    // Transfer to B, but release over the unrelated editor on A. Neither
    // endpoint may receive either edge, including one queued behind configure.
    server.input(Motion(960., 240., 1));
    server.input(Button(BTN_LEFT, true, 2));
    server.input(Motion(500., 180., 3));
    server.input(Button(BTN_LEFT, false, 4));
    browser.expect(Event::PreferredScale(180));
    let wide = last_configure(&mut browser, 640);
    no_buttons(&mut editor);
    no_buttons(&mut browser);
    server.call(move |s| assert_pair(s, a, b, local, b));

    // Transfer back without dispatching the client's A configure. Both B's
    // ACK and its buffer are deliberately late, with A now in control.
    server.input(Motion(140., 200., 5));
    server.input(Button(BTN_LEFT, true, 6));
    server.input(Button(BTN_LEFT, false, 7));
    server.call(move |s| assert_pair(s, a, b, local, a));
    assert!(browser.client.ack_configure());
    browser.expect(Event::PreferredScale(120));
    let narrow = last_configure(&mut browser, 320);
    assert_ne!(wide, narrow);
    no_buttons(&mut browser);
    no_buttons(&mut editor);
    server.input(Motion(150., 200., 8));
    browser.expect(Event::Motion { x: 150., y: 200. });
    server.input(Button(BTN_LEFT, true, 9));
    let press = browser.left_button(true, 9);
    attach(&mut browser, 640, GREEN);
    server.call(move |s| {
        assert_pair(s, a, b, local, a);
        let surface = s.workspace_surface(window).unwrap();
        assert_eq!(surface.committed().unwrap().serial, wide);
        assert_eq!(surface.requested().unwrap().feedback.target, a);
        // The 640x480 buffer now fits A at half scale with 120px bars.
        assert_eq!(pixel(s, 0, 100, 112), bar);
        assert_eq!(pixel(s, 0, 100, 128), GREEN);
        assert_eq!(pixel(s, 0, 100, 352), GREEN);
        assert_eq!(pixel(s, 0, 100, 368), bar);
        assert_eq!(pixel(s, 1, 880, 540), GREEN);
    });
    server.input(Motion(156., 190., 10));
    browser.expect(Event::Motion { x: 312., y: 140. });
    assert!(browser.client.ack_configure());
    attach(&mut browser, 320, RED);
    server.call(move |s| {
        let surface = s.workspace_surface(window).unwrap();
        assert_eq!(surface.committed().unwrap().serial, narrow);
        assert_eq!(pixel(s, 0, 100, 80), RED);
        assert_eq!(s.workspace_focus(b).unwrap(), Transfer::Deferred);
        assert_pair(s, a, b, local, a);
    });
    server.input(Button(BTN_LEFT, false, 11));
    let release = browser.left_button(false, 11);
    assert!(release.wrapping_sub(press) < 1 << 31 && release != press);
    browser.expect(Event::PreferredScale(180));
    browser.configure(640, 480);
    server.call(move |s| assert_pair(s, a, b, local, b));
    popup(server, &mut browser, a, b, local);

    server.call(move |s| s.workspace_unshare(window, "docs").unwrap());
    browser.expect(Event::LeftOutput(right));
    server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        assert!(scene.desktop().members(other).next().is_none());
        assert!(scene.desktop().members(home).eq([window, local]));
        assert_eq!(scene.control().owner(window), Some(a));
        assert_eq!(scene.control().view(a).unwrap().slot.size.width(), 320);
        assert!(scene.control().view(b).is_none());
        assert_eq!(pixel(s, 1, 480, 320), bar);
        s.workspace_share(window, "docs").unwrap();
    });
    browser.expect(Event::EnteredOutput(right));
    server.refresh(move |s| {
        assert_pair(s, a, b, local, a);
        assert_eq!(s.workspace_focus(b).unwrap(), Transfer::Applied);
    });
    browser.expect(Event::PreferredScale(180));
    browser.configure(640, 480);
    for client in [&mut browser, &mut editor] {
        no_buttons(client);
        client
            .pending
            .retain(|e| !matches!(e, Event::PointerFocus(_)));
    }
    server.input(Motion(960., 240., 17));
    browser.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    // Losing the pointed-at head must retarget before any new motion. A
    // subsequent pair at the clamped position belongs to the editor alone.
    server.input(RemoveOutput(1));
    browser.expect(Event::PointerFocus(None));
    editor.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    server.input(Button(BTN_LEFT, true, 18));
    let press = editor.left_button(true, 18);
    server.input(Button(BTN_LEFT, false, 19));
    let release = editor.left_button(false, 19);
    assert!(release.wrapping_sub(press) < 1 << 31 && release != press);
    no_buttons(&mut browser);
    no_buttons(&mut editor);
    browser.expect(Event::LeftOutput(right));
    browser.expect(Event::GlobalRemoved(right));
    browser.expect(Event::PreferredScale(120));
    browser.configure(320, 480);
    let replacement = server.call(move |s| {
        let scene = s.workspace_scene().unwrap();
        assert_eq!(scene.control().owner(window), Some(a));
        assert_eq!(scene.desktop().home(window), Some(home));
        assert_eq!(scene.desktop().output(other), Some(panel));
        let output = s.workspace_replug(1).unwrap();
        assert_ne!(output, dock);
        output
    });
    let returned = browser.output();
    assert_ne!(returned, right);
    browser.expect(Event::OutputScale(returned, 2));
    server.call(move |s| {
        assert_eq!(head(s, 1), (replacement, other));
        assert_pair(s, a, target(window, replacement, other), local, a);
    });
    no_buttons(&mut browser);
    no_buttons(&mut editor);
    assert!(!editor.pending.iter().any(|event| matches!(
        event,
        Event::PreferredScale(180) | Event::EnteredOutput(_) | Event::LeftOutput(_)
    )));
    browser.client.close().unwrap();
    editor.client.close().unwrap();
}

fn popup(server: &Server, browser: &mut Client, a: Target, b: Target, editor: WindowId) {
    // The narrow parent still occupies B's middle 320 logical pixels. Use a
    // real press serial, not a synthetic grab, before the popup's first commit.
    server.input(Motion(960., 240., 12));
    server.input(Button(BTN_LEFT, true, 13));
    let serial = browser.left_button(true, 13);
    let (first, second, popup) = browser.client.show_grabbed_children(serial).unwrap();
    browser.expect(Event::PopupConfigured {
        x: 65,
        y: 69,
        width: 32,
        height: 24,
    });
    browser.expect(Event::Frame(popup));
    server.input(Button(BTN_LEFT, false, 14));
    browser.left_button(false, 14);
    attach(browser, 320, RED);
    browser.expect(Event::Frame(first));
    browser.expect(Event::Frame(second));
    server.call(move |s| {
        // Child and popup are black. Probe their centers and the gap on the
        // 1.5x head: x = (160 + local_x) * 1.5, y = local_y * 1.5.
        assert_eq!(pixel(s, 1, 270, 30), [0; 3]);
        assert_eq!(pixel(s, 1, 330, 90), RED);
        assert_eq!(pixel(s, 1, 362, 122), [0; 3]);
        assert_eq!(pixel(s, 0, 81, 81), RED, "modal popup leaked to preview");
        assert_eq!(s.workspace_focus(a).unwrap(), Transfer::Deferred);
        assert_pair(s, a, b, editor, b);
    });
    server.input(Motion(881., 81., 15));
    browser.expect(Event::PointerFocus(Some(Surface::Popup)));
    browser.expect(Event::PointerEnter { x: 16., y: 12. });
    browser.sync();
    let before = browser.pending.len();
    browser.client.dismiss_popup().unwrap();
    browser.sync();
    let dismissal = &browser.pending[before..];
    assert!(
        !dismissal.iter().any(|e| matches!(e, Event::Motion { .. })),
        "motion delivered to a dismissed popup: {dismissal:?}"
    );
    browser.expect(Event::PreferredScale(120));
    browser.configure(320, 480);
    server.call(move |s| assert_pair(s, a, b, editor, a));
    server.input(Motion(25., 25., 16));
    browser.expect(Event::PointerFocus(Some(Surface::ChildA)));
}
