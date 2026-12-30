//! Synthetic XDG content on two virtual heads. Observe the displayed image
//! separately from bytes delivered to a real, privately admitted Wayland peer.

use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use buffer::NOTICE;
use client::{FailureReason, Options, Portal, Wire};
use common::{BTN_LEFT, Client, DISPLAY, isolated};
use server::{Server, attach, head, pixel};
use wayland_client::protocol::wl_shm::Format::{Argb8888, Xrgb8888};
use yambaru::TestInput::{Button, Motion, RemoveOutput};
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::{
    GraphicsConfig, InitialPlacement, OutputConfig, PlacementEffect, PlacementOutput,
    PlacementRules, PlacementWorkspace, Session,
};

mod buffer;
mod client;
#[path = "../support/common.rs"]
mod common;
mod events;
#[path = "../support/server.rs"]
mod server;

const BLUE: [u8; 3] = [0, 0, 255];
const CYAN: [u8; 3] = [0, 255, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const YELLOW: [u8; 3] = [255, 255, 0];
const MASK: [u8; 3] = [13, 18, 23];
const LEFT_NAME: &str = "Yambaru-0";
const RIGHT_NAME: &str = "Yambaru-1";
const LEFT: [i32; 2] = [640, 480];
const RIGHT: [i32; 2] = [960, 720];

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run(runtime, |server| test(runtime, server));
        },
    );
}

fn window(
    runtime: &Path,
    server: &Server,
    head: usize,
    app_id: &'static str,
    color: [u8; 3],
) -> (Client, u32) {
    server.call(move |s| s.workspace_open_on(head).unwrap());
    let mut app = Client::configured(runtime, app_id, 320, 480);
    app.client.set_app_id(app_id);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, color);
    let global = app.output();
    (app, global)
}

fn red([r, g, b]: [u8; 3]) -> bool {
    r >= 180 && g < 100 && b < 100
}

fn indicated(s: &Session, selected: Option<usize>) {
    for (id, width, height) in [(0, 640, 480), (1, 960, 720)] {
        for (x, y) in [
            (1, height / 2),
            (width - 1, height / 2),
            (width / 4, 0),
            (width / 4, height - 1),
        ] {
            assert_eq!(
                red(pixel(s, id, x, y)),
                selected == Some(id),
                "indicator on head {id} at {x},{y}"
            );
        }
    }
}

fn refused(server: &Server, reason: ErrorKind) {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let error = server.call(move |s| s.admit_portal(socket)).unwrap_err();
    assert_eq!(error.kind(), reason);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn only_the_dedicated_peer_can_bind_or_start_a_stream() {
    run(
        "only_the_dedicated_peer_can_bind_or_start_a_stream",
        |runtime, server| {
            let (mut app, left) = window(runtime, server, 0, "xdg-desktop-portal-wlr", BLUE);
            let mut observer = Wire::observer(app.client.connection().clone());
            let mut shell = Wire::notification(server, left);
            let named = UnixStream::connect(runtime.join(DISPLAY)).unwrap();
            let error = server.call(move |s| s.admit_portal(named)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            let mut portal = Portal::new(server);
            portal.check_roles(&observer);
            refused(server, ErrorKind::AlreadyExists);
            portal.check_denied(runtime, server);
            observer.discover_outputs();
            shell.sync();

            let (_dock, right) = window(runtime, server, 1, "Other", GREEN);
            assert_eq!(observer.output_global(LEFT_NAME), left);
            assert_eq!(observer.output_global(RIGHT_NAME), right);
            let first = portal.source(LEFT_NAME);
            let session = portal.grant(&first, LEFT, Options::empty());
            let other = portal.source(RIGHT_NAME);
            portal.denied(&other);
            let frame = portal.copy(&session, LEFT);
            assert_eq!(frame.pixel(140, 240), BLUE);
            server.call(|s| indicated(s, Some(0)));
            session.destroy();
            portal.denied(&first);
            first.destroy();
            other.destroy();
            let fresh = portal.source(RIGHT_NAME);
            let session = portal.grant(&fresh, RIGHT, Options::empty());
            fresh.destroy();
            assert_eq!(portal.copy(&session, RIGHT).pixel(180, 360), GREEN);
            server.call(|s| indicated(s, Some(1)));
            observer.sync();
            shell.sync();
            app.present(320, 480);
            assert_eq!(portal.copy(&session, RIGHT).pixel(180, 360), GREEN);
        },
    );
}

fn private() -> GraphicsConfig {
    GraphicsConfig {
        private_apps: vec!["Private".into()],
        ..GraphicsConfig::default()
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn a_window_grant_masks_its_neighbor_and_ends_with_its_root() {
    run(
        "a_window_grant_masks_its_neighbor_and_ends_with_its_root",
        |runtime, server| {
            server.call(|s| s.configure_graphics(private()).unwrap());
            let (_hidden, _) = window(runtime, server, 0, "Private", CYAN);
            let (mut editor, _) = window(runtime, server, 1, "Personal notes", BLUE);
            let mut portal = Portal::new(server);
            portal.watch_windows();
            let selected = portal.only_window().handle.clone();

            // A newly focused public root must be a separate choice, not
            // part of the selected image or a fallback for that choice.
            let (mut neighbor, _) = window(runtime, server, 1, "Other", GREEN);
            let [first, second] = portal.windows() else {
                panic!("expected both public roots");
            };
            assert_eq!(first.handle, selected);
            assert_ne!(first.identifier, second.identifier);
            assert_ne!(first.title, second.title);
            let other = second.handle.clone();
            server.refresh(|s| s.input(Motion(800., 240., 1)));

            let source = portal.window_source(&selected);
            portal.denied_with(&source, Options::PaintCursors);
            let competing = portal.window_source(&other);
            let monitor = portal.source(RIGHT_NAME);
            let grant = portal.grant(&source, RIGHT, Options::empty());
            portal.denied(&competing);
            let image = portal.copy(&grant, RIGHT);
            server.call(|s| {
                indicated(s, Some(1));
                assert_eq!(pixel(s, 1, 240, 360), [255; 3]);
                assert_eq!(pixel(s, 1, 720, 360), GREEN);
            });
            assert_eq!(image.pixel(240, 360), BLUE);
            assert_eq!(image.pixel(720, 360), MASK);
            attach(&mut neighbor, 320, CYAN);
            image.same_as(&portal.copy(&grant, RIGHT));

            // The grant consumed the whole selection revision, including
            // competing image sources created before the grant.
            grant.destroy();
            portal.denied(&source);
            portal.denied(&competing);
            portal.denied(&monitor);
            let fresh = portal.window_source(&selected);
            let grant = portal.grant(&fresh, RIGHT, Options::empty());
            fresh.destroy();
            attach(&mut editor, 320, YELLOW);
            let updated = portal.copy(&grant, RIGHT);
            assert_eq!(updated.pixel(240, 360), YELLOW);
            assert_eq!(updated.pixel(720, 360), MASK);

            editor.client.set_app_id("Private");
            editor.sync();
            attach(&mut neighbor, 320, GREEN);
            portal.retired(server, &grant, RIGHT);
            server.call(|s| {
                indicated(s, None);
                assert_eq!(pixel(s, 1, 720, 360), GREEN);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn only_permitted_pixels_reach_the_scaled_stream() {
    run(
        "only_permitted_pixels_reach_the_scaled_stream",
        |runtime, server| {
            let (_left, _) = window(runtime, server, 0, "Other", GREEN);
            let (_public, right) = window(runtime, server, 1, "Public", BLUE);
            let public = server.call(|s| {
                let (_, workspace) = head(s, 1);
                s.workspace_scene()
                    .unwrap()
                    .desktop()
                    .members(workspace)
                    .next()
                    .unwrap()
            });
            let (mut hidden, _) = window(runtime, server, 1, "Private", BLUE);
            // The private root straddles the public column's right edge. Merely
            // dropping the private draws would expose blue at physical x=390.
            server.refresh(move |s| {
                let (output, _) = head(s, 1);
                let placement = s
                    .workspace_scene()
                    .unwrap()
                    .views(output)
                    .find(|view| view.target.placement.window != public)
                    .unwrap()
                    .target
                    .placement;
                s.workspace_float(
                    placement,
                    Some(Rect {
                        origin: Point { x: 200, y: 0 },
                        size: Size::new(320, 480).unwrap(),
                    }),
                )
                .unwrap();
            });
            let dialog = hidden
                .client
                .show_dialog(None, false, (160, 120), YELLOW)
                .unwrap();
            hidden.expect(Event::Frame(dialog));
            let _notification = Wire::notification(server, right);
            server.refresh(|s| s.input(Motion(800., 240., 1)));

            // Without a private-app rule both roots are visible, but even
            // an allowed parent's transient gets an opaque mask.
            let mut portal = Portal::new(server);
            let source = portal.source(RIGHT_NAME);
            let session = portal.grant(&source, RIGHT, Options::empty());
            let visible = portal.copy(&session, RIGHT);
            assert_eq!(visible.pixel(240, 360), BLUE);
            assert_eq!(visible.pixel(390, 180), BLUE);
            assert_eq!(visible.pixel(680, 180), BLUE);
            assert_eq!(visible.pixel(540, 360), MASK);
            server.call(|s| {
                indicated(s, Some(1));
                assert_eq!(pixel(s, 1, 540, 360), YELLOW);
                assert!(red(pixel(s, 1, 0, 0)), "notification covered the indicator");
                assert_eq!(pixel(s, 1, 70, 70), NOTICE);
                assert_eq!(pixel(s, 1, 240, 360), [255; 3]);
            });
            for (x, y) in [(1, 360), (70, 70)] {
                assert_eq!(
                    visible.pixel(x, y),
                    BLUE,
                    "compositor or shell pixels in SHM"
                );
            }

            // A rejected graphics transaction must not partially install the
            // rule. Nor should reapplying an equivalent policy revoke this
            // peer.
            server.call(|s| {
                let mut invalid = private();
                invalid.outputs.insert(
                    "Yambaru-1".into(),
                    OutputConfig {
                        scale: OutputConfig::scale_120(180).unwrap(),
                        ..OutputConfig::default()
                    },
                );
                s.configure_graphics(invalid).unwrap_err();
                assert!(s.portal_attached());
            });
            let unchanged = portal.copy(&session, RIGHT);
            assert_eq!(unchanged.pixel(540, 360), MASK);
            assert_eq!(unchanged.pixel(390, 180), BLUE);
            assert_eq!(unchanged.pixel(680, 180), BLUE);
            server.refresh(|s| s.configure_graphics(private()).unwrap());
            portal.disconnected();
            server.call(|s| indicated(s, None));

            let mut portal = Portal::new(server);
            let source = portal.source(RIGHT_NAME);
            let session = portal.grant(&source, RIGHT, Options::PaintCursors);
            let before = portal.copy(&session, RIGHT);
            assert_eq!(before.pixel(240, 360), [255; 3]);
            assert_eq!(before.pixel(170, 360), BLUE);
            assert_eq!(before.pixel(70, 70), BLUE);
            assert_eq!(before.pixel(390, 180), MASK);
            assert_eq!(before.pixel(680, 180), MASK);
            assert_eq!(before.pixel(540, 360), MASK);
            server.call(|s| s.configure_graphics(private()).unwrap());
            hidden.client.unmap_dialog(dialog).unwrap();
            attach(&mut hidden, 320, GREEN);
            let new = hidden
                .client
                .show_dialog(None, false, (160, 120), [255, 0, 255])
                .unwrap();
            hidden.expect(Event::Frame(new));
            server.call(|s| {
                indicated(s, Some(1));
                assert_eq!(pixel(s, 1, 390, 180), GREEN);
                assert_eq!(pixel(s, 1, 680, 180), GREEN);
                assert_eq!(pixel(s, 1, 540, 360), [255, 0, 255]);
            });
            before.same_as(&portal.copy(&session, RIGHT));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn bad_buffers_fail_locally_and_pending_close_wipes_only_the_target() {
    run(
        "bad_buffers_fail_locally_and_pending_close_wipes_only_the_target",
        |runtime, server| {
            let (_app, _) = window(runtime, server, 0, "Document", BLUE);
            let mut portal = Portal::new(server);
            let source = portal.source(LEFT_NAME);
            let session = portal.grant(&source, LEFT, Options::empty());
            for (size, padding, format, stale) in [
                ([639, 480], 0, Xrgb8888, false),
                (LEFT, 1, Xrgb8888, false),
                (LEFT, 0, Argb8888, false),
                (LEFT, 0, Xrgb8888, true),
            ] {
                let mut buffer = portal.buffer(size, padding, format);
                let frame = portal.frame(&session, LEFT);
                frame.attach_buffer(&buffer.proxy);
                if stale {
                    buffer.proxy.destroy();
                }
                frame.damage_buffer(0, 0, size[0], size[1]);
                frame.capture();
                portal.finish(frame, Err(FailureReason::BufferConstraints));
                buffer.unchanged();
                if !stale {
                    buffer.proxy.destroy();
                }
            }
            assert_eq!(portal.copy(&session, LEFT).pixel(150, 200), BLUE);
            let mut replaced = portal.buffer(LEFT, 0, Xrgb8888);
            let target = portal.buffer(LEFT, 12, Xrgb8888);
            let frame = portal.frame(&session, LEFT);
            frame.attach_buffer(&replaced.proxy);
            frame.attach_buffer(&target.proxy);
            frame.damage_buffer(0, 0, 640, 480);
            frame.capture();
            session.destroy();
            portal.finish(frame, Err(FailureReason::Stopped));
            replaced.unchanged();
            target.read().black();
            let fresh = portal.source(LEFT_NAME);
            let session = portal.grant(&fresh, LEFT, Options::empty());
            portal.invalid_damage(&session);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn lock_before_first_indicator_wipes_the_pending_frame() {
    run(
        "lock_before_first_indicator_wipes_the_pending_frame",
        |runtime, server| {
            let (mut app, _) = window(runtime, server, 0, "Resizing", BLUE);
            let mut portal = Portal::new(server);
            let source = portal.source(LEFT_NAME);
            let mut buffer = portal.buffer(LEFT, 12, Xrgb8888);
            portal.wire.sync();
            // Pipeline a known-size request. Flush it in the same server turn
            // that opens a real, unanswered 320 -> 640 configure barrier.
            let session = portal.request(&source, Options::empty());
            let frame = portal.frame(&session, LEFT);
            frame.attach_buffer(&buffer.proxy);
            frame.damage_buffer(0, 0, 640, 480);
            frame.capture();
            let connection = portal.wire.connection.clone();
            let buffer = server.at_deadline(
                move |s| {
                    s.workspace_layout(head(s, 0).1, Mode::Master).unwrap();
                    connection.flush().unwrap();
                },
                move |s| {
                    // One complete protocol dispatch, but the delayed
                    // presentation has not happened yet. Even partial writes
                    // would be disclosure.
                    indicated(s, None);
                    buffer.unchanged();
                    assert!(s.request_lock());
                    assert!(!s.portal_attached());
                    buffer
                },
            );
            portal.disconnected();
            buffer.read().black();
            refused(server, ErrorKind::PermissionDenied);
            app.configure(640, 480);
            assert!(app.client.ack_configure());
            let id = app.client.commit_acked(640, 480, GREEN).unwrap();
            Wire::unlock(server);
            app.expect(Event::Frame(id));
            server.call(|s| indicated(s, None));
            let mut fresh = Portal::new(server);
            let source = fresh.source(LEFT_NAME);
            let session = fresh.grant(&source, LEFT, Options::empty());
            assert_eq!(fresh.copy(&session, LEFT).pixel(160, 240), GREEN);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn lock_revokes_a_live_grant_even_under_a_popup_grab() {
    run(
        "lock_revokes_a_live_grant_even_under_a_popup_grab",
        |runtime, server| {
            server.call(|s| s.configure_graphics(private()).unwrap());
            let (mut app, _) = window(runtime, server, 0, "Private", GREEN);
            let mut portal = Portal::new(server);
            let source = portal.source(LEFT_NAME);
            let session = portal.grant(&source, LEFT, Options::empty());
            assert_eq!(portal.copy(&session, LEFT).pixel(140, 240), MASK);
            server.input(Motion(110., 80., 1));
            server.input(Button(BTN_LEFT, true, 2));
            let serial = app.left_button(true, 2);
            let (_, _, popup) = app.client.show_grabbed_children(serial).unwrap();
            app.expect(Event::Frame(popup));
            server.input(Button(BTN_LEFT, false, 3));
            app.left_button(false, 3);
            attach(&mut app, 320, GREEN);
            let masked = portal.copy(&session, LEFT);
            for (x, y) in [(20, 20), (20, 40), (70, 75), (140, 240)] {
                assert_eq!(masked.pixel(x, y), MASK);
            }
            server.call(|s| {
                assert_eq!(pixel(s, 0, 20, 20), [0; 3]);
                assert_eq!(pixel(s, 0, 20, 40), [0; 3]);
                assert_eq!(pixel(s, 0, 70, 75), [0; 3]);
                assert_eq!(pixel(s, 0, 140, 240), GREEN);
            });
            server.refresh(|s| assert!(s.request_lock()));
            portal.disconnected();
            refused(server, ErrorKind::PermissionDenied);
            server.call(|s| {
                indicated(s, None);
                assert_eq!(pixel(s, 0, 140, 240), [0; 3]);
                assert_eq!(pixel(s, 0, 70, 75), [0; 3]);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn unplug_and_peer_loss_need_a_new_grant() {
    run(
        "unplug_and_peer_loss_need_a_new_grant",
        |runtime, server| {
            let (mut app, right) = window(runtime, server, 1, "Dock", BLUE);
            let mut portal = Portal::new(server);
            let source = portal.source(RIGHT_NAME);
            let session = portal.grant(&source, RIGHT, Options::empty());
            assert_eq!(portal.copy(&session, RIGHT).pixel(120, 360), BLUE);
            server.refresh(|s| s.input(RemoveOutput(1)));
            portal.disconnected();
            app.expect(Event::GlobalRemoved(right));
            // A replacement admitted on the surviving output can have an open
            // chooser but no stream. Replug invalidates this peer as well.
            let choosing = Portal::new(server);
            server.refresh(|s| {
                s.workspace_replug(1).unwrap();
            });
            choosing.disconnected();
            app.sync();
            app.sync();
            let (&next, _) = app
                .client
                .outputs()
                .iter()
                .find(|(_, info)| info.mode == Some((960, 720)))
                .unwrap();
            assert_ne!(next, right);
            attach(&mut app, 320, GREEN);
            server.call(|s| indicated(s, None));

            let mut fresh = Portal::new(server);
            let source = fresh.source(RIGHT_NAME);
            let session = fresh.grant(&source, RIGHT, Options::empty());
            assert_eq!(fresh.copy(&session, RIGHT).pixel(120, 360), GREEN);
            // Close the socket without sending any protocol destructors.
            server.refresh(move |_| drop(fresh));
            server.call(|s| {
                assert!(!s.portal_attached());
                indicated(s, None);
            });
            let mut retained = Portal::new(server);
            let source = retained.source(RIGHT_NAME);
            let session = retained.grant(&source, RIGHT, Options::empty());
            assert_eq!(retained.copy(&session, RIGHT).pixel(120, 360), GREEN);
            // A retained endpoint does not preserve a reaped child's authority.
            server.refresh(Session::portal_exited);
            retained.disconnected();
            server.call(|s| indicated(s, None));
        },
    );
}

fn desktop(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                test(runtime, server);
            });
        },
    );
}

fn mapped(runtime: &Path, id: &str, color: [u8; 3]) -> Client {
    // Identical titles must not make the case-distinct control private.
    let mut app = Client::configured(runtime, "Private", 320, 480);
    app.client.set_app_id(id);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, color);
    app.expect(Event::KeyboardFocus(true));
    app
}

fn reject(s: &mut Session, mut config: GraphicsConfig) {
    let epoch = s.portal_epoch();
    config.outputs.insert(
        LEFT_NAME.into(),
        OutputConfig {
            white_nits: 0,
            ..OutputConfig::default()
        },
    );
    assert_eq!(
        s.configure_graphics(config).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert!(s.portal_attached());
    assert_eq!(s.portal_epoch(), epoch);
}

fn approve(server: &Server) -> (Portal, client::Capture) {
    let mut portal = Portal::new(server);
    server.call(|s| indicated(s, None));
    let source = portal.source(LEFT_NAME);
    let session = portal.grant(&source, LEFT, Options::empty());
    source.destroy();
    (portal, session)
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn desktop_privacy_rechecks_existing_pixels_and_the_focused_receipt() {
    desktop(
        "desktop_privacy_rechecks_existing_pixels_and_the_focused_receipt",
        |runtime, server| {
            let mut rules = PlacementRules::default();
            rules
                .try_insert(
                    "Private".into(),
                    InitialPlacement {
                        output: Some(LEFT_NAME.into()),
                        ..InitialPlacement::default()
                    },
                )
                .unwrap();
            server.call(move |s| s.install_placement_rules(rules));
            let mut control = mapped(runtime, "private", GREEN);
            let mut editor = mapped(runtime, "Private", BLUE);
            control.expect(Event::KeyboardFocus(false));
            let receipt = PlacementEffect {
                output: PlacementOutput::Matched,
                workspace: PlacementWorkspace::Current,
                floating: false,
            };
            let owner = server.call(move |s| {
                assert_eq!(s.focused_initial_placement(), Some(receipt));
                s.initial_placement_owner().unwrap().0
            });

            let (mut portal, grant) = approve(server);
            let first = portal.copy(&grant, LEFT);
            assert_eq!(first.pixel(100, 220), GREEN);
            assert_eq!(first.pixel(450, 220), BLUE);
            server.call(move |s| {
                indicated(s, Some(0));
                reject(s, private());
                assert_eq!(s.focused_initial_placement(), Some(receipt));
            });

            // A rejected change must still let this grant see new commits.
            attach(&mut editor, 320, YELLOW);
            let mut delivered = portal.buffer(LEFT, 12, Xrgb8888);
            let frame = portal.frame(&grant, LEFT);
            frame.attach_buffer(&delivered.proxy);
            frame.damage_buffer(0, 0, 640, 480);
            frame.capture();
            portal.finish(frame, Ok(()));
            assert_eq!(delivered.inspect().pixel(450, 220), YELLOW);
            server.refresh(|s| {
                let mut config = private();
                config.private_apps.push("Other".into());
                s.configure_graphics(config).unwrap();
                // The old indicator is still on screen. Revocation and
                // receipt redaction must already be in force.
                indicated(s, Some(0));
                assert!(!s.portal_attached());
                assert_eq!(s.focused_initial_placement(), None);
                assert_eq!(s.initial_placement_owner(), None);
            });
            portal.disconnected();
            assert_eq!(delivered.read().pixel(450, 220), YELLOW);

            // No new app commit: a fresh grant must use the new permission
            // scene, not the image previously delivered to that same head.
            let (mut portal, grant) = approve(server);
            let masked = portal.copy(&grant, LEFT);
            assert_eq!(masked.pixel(100, 220), GREEN);
            assert_eq!(masked.pixel(450, 220), MASK);
            server.call(move |s| {
                indicated(s, Some(0));
                assert_eq!(pixel(s, 0, 450, 220), YELLOW);
                assert_eq!(s.workspace_keyboard().unwrap().1, Some(owner));
                let epoch = s.portal_epoch();
                s.configure_graphics(GraphicsConfig {
                    private_apps: vec!["Other".into(), "Private".into(), "Other".into()],
                    ..GraphicsConfig::default()
                })
                .unwrap();
                assert_eq!(s.portal_epoch(), epoch);
                reject(s, GraphicsConfig::default());
                assert_eq!(s.focused_initial_placement(), None);
            });
            // This color has never appeared in any delivered frame.
            attach(&mut editor, 320, CYAN);
            masked.same_as(&portal.copy(&grant, LEFT));
            server.refresh(move |s| {
                indicated(s, Some(0));
                assert_eq!(pixel(s, 0, 450, 220), CYAN);
                assert_eq!(s.workspace_keyboard().unwrap().1, Some(owner));
                assert_eq!(s.initial_placement_owner(), None);
                s.configure_graphics(GraphicsConfig::default()).unwrap();
                assert!(!s.portal_attached());
            });
            portal.disconnected();

            let (mut portal, grant) = approve(server);
            let visible = portal.copy(&grant, LEFT);
            assert_eq!(visible.pixel(100, 220), GREEN);
            assert_eq!(visible.pixel(450, 220), CYAN);
            server.call(move |s| {
                indicated(s, Some(0));
                assert_eq!(s.initial_placement_owner().unwrap().0, owner);
                assert_eq!(s.focused_initial_placement(), Some(receipt));
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn desktop_privacy_requires_a_public_commit_to_unmask_a_window() {
    desktop(
        "desktop_privacy_requires_a_public_commit_to_unmask_a_window",
        |runtime, server| {
            server.call(|s| s.configure_graphics(private()).unwrap());
            let mut control = mapped(runtime, "private", GREEN);
            let mut editor = mapped(runtime, "Private", BLUE);
            let (mut portal, grant) = approve(server);
            let mut check = |left, right| {
                let image = portal.copy(&grant, LEFT);
                assert_eq!(image.pixel(100, 220), left);
                assert_eq!(image.pixel(450, 220), right);
                server.call(|s| assert_eq!(pixel(s, 0, 450, 220), BLUE));
            };
            check(GREEN, MASK);

            // Only the control commits. Its new color proves the stream
            // sampled a fresh presentation after the editor's ID changed.
            editor.client.set_app_id("Public");
            editor.sync();
            attach(&mut control, 320, YELLOW);
            check(YELLOW, MASK);

            // A public commit may paint exactly the same pixels.
            attach(&mut editor, 320, BLUE);
            check(YELLOW, BLUE);

            editor.client.set_app_id("Private");
            editor.sync();
            check(YELLOW, MASK);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_retired_handle_and_its_unspent_source_cannot_capture_a_relisted_window() {
    desktop(
        "a_retired_handle_and_its_unspent_source_cannot_capture_a_relisted_window",
        |runtime, server| {
            server.call(|s| s.configure_graphics(private()).unwrap());
            let mut hidden = mapped(runtime, "Private", GREEN);
            let mut portal = Portal::new(server);
            portal.watch_windows();
            assert!(portal.windows().is_empty());
            let mut app = mapped(runtime, "Public", BLUE);
            let before = portal.only_window().clone();
            let unspent = portal.window_source(&before.handle);
            portal.wire.sync();

            app.client.set_app_id("Private");
            app.sync();
            attach(&mut hidden, 320, CYAN);
            assert!(portal.windows().is_empty());
            app.client.set_app_id("Public");
            app.sync();
            attach(&mut hidden, 320, GREEN);
            assert!(portal.windows().is_empty());

            attach(&mut app, 320, YELLOW);
            let after = portal.only_window();
            assert_eq!(before.title, after.title);
            assert_ne!(before.identifier, after.identifier);
            assert_ne!(before.handle, after.handle);
            let handle = after.handle.clone();
            portal.denied(&unspent);
            let stale = portal.window_source(&before.handle);
            portal.denied(&stale);
            let fresh = portal.window_source(&handle);
            let grant = portal.grant(&fresh, LEFT, Options::empty());
            let image = portal.copy(&grant, LEFT);
            assert_eq!(image.pixel(100, 220), MASK);
            assert_eq!(image.pixel(450, 220), YELLOW);
        },
    );
}

fn revoke_pending(
    server: &Server,
    app: &mut Client,
    mut portal: Portal,
    source: client::Source,
) -> buffer::Buffer {
    let mut buffer = portal.buffer(LEFT, 12, Xrgb8888);
    portal.wire.sync();
    let grant = portal.request(&source, Options::empty());
    let frame = portal.frame(&grant, LEFT);
    frame.attach_buffer(&buffer.proxy);
    frame.damage_buffer(0, 0, 640, 480);
    frame.capture();
    let connection = portal.wire.connection.clone();
    let buffer = server.at_deadline(
        move |s| {
            // Hold the first indicator behind a real unanswered
            // configure while dispatching the frame request.
            s.workspace_layout(head(s, 0).1, Mode::Master).unwrap();
            connection.flush().unwrap();
        },
        move |s| {
            indicated(s, None);
            reject(s, private());
            buffer.unchanged();
            s.configure_graphics(private()).unwrap();
            assert!(!s.portal_attached());
            buffer.inspect().black();
            buffer
        },
    );
    portal.disconnected();
    app.configure(640, 480);
    assert!(app.client.ack_configure());
    attach(app, 640, YELLOW);
    server.call(|s| {
        indicated(s, None);
        assert_eq!(pixel(s, 0, 140, 240), YELLOW);
    });
    buffer
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn protecting_a_selected_window_wipes_its_unconfirmed_frame() {
    desktop(
        "protecting_a_selected_window_wipes_its_unconfirmed_frame",
        |runtime, server| {
            let mut app = mapped(runtime, "Private", BLUE);
            let mut portal = Portal::new(server);
            portal.watch_windows();
            let selected = portal.only_window().handle.clone();
            let source = portal.window_source(&selected);
            revoke_pending(server, &mut app, portal, source)
                .read()
                .black();
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn desktop_privacy_revokes_an_unconfirmed_frame_and_idle_peer() {
    desktop(
        "desktop_privacy_revokes_an_unconfirmed_frame_and_idle_peer",
        |runtime, server| {
            let mut app = mapped(runtime, "Private", BLUE);
            let portal = Portal::new(server);
            let source = portal.source(LEFT_NAME);
            let buffer = revoke_pending(server, &mut app, portal, source);

            // Even without a stream, an unanswered chooser cannot survive
            // a temporary policy change that is reversed before dispatch.
            let mut idle = Portal::new(server);
            let _selection = idle.source(LEFT_NAME);
            idle.wire.sync();
            server.call(|s| {
                let epoch = s.portal_epoch();
                s.configure_graphics(GraphicsConfig::default()).unwrap();
                assert!(!s.portal_attached());
                assert_ne!(s.portal_epoch(), epoch);
                s.configure_graphics(private()).unwrap();
                assert!(!s.portal_attached());
            });
            idle.disconnected();

            let (mut fresh, grant) = approve(server);
            assert_eq!(fresh.copy(&grant, LEFT).pixel(140, 240), MASK);
            server.call(|s| indicated(s, Some(0)));
            buffer.read().black();
        },
    );
}
