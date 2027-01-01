use std::fs::File;
use std::future::poll_fn;
use std::io::Write;
use std::time::Instant;

use compio::time::timeout_at;
use wayland_client::{Connection, EventQueue};
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;

use super::{Portal, STAMP, Session, TestInput, assert_wiped, attach, position, wait, workspace};
use crate::GraphicsConfig;
use crate::session::gpu::export::pixels;
use crate::session::gpu::feed::Feed;
use crate::session::tests::{Client, attach_window, configure_window, receive};

pub(super) fn solid(gray: u8) -> File {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[gray; 16384]).unwrap();
    file
}

async fn public_float(session: &mut Session) -> (Connection, EventQueue<Client>, Client) {
    session
        .configure_graphics(GraphicsConfig {
            private_apps: vec!["Vault".into()],
            ..Default::default()
        })
        .unwrap();
    workspace::unshaded(session);
    session.input(TestInput::Motion(540., 410., 1));
    let (conn, queue, client, surface) = attach(session, &solid(173));
    client
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("Public".into());
    surface.commit();
    conn.flush().unwrap();
    position(session).await;
    (conn, queue, client)
}

// Stop after the real resolve fence, before the feed can publish even on a
// renderer that finishes synchronously. Probe the center of the public float.
async fn resolved(session: &mut Session, cursor: bool) -> (Portal, [u8; 4]) {
    let mut portal = Portal::new(session);
    portal.start(session, 0, cursor);
    resolve(session, portal).await
}

async fn resolve(session: &mut Session, mut portal: Portal) -> (Portal, [u8; 4]) {
    portal.capture(session);
    let indicator = wait(session, 0).await;
    assert!(session.flip(indicator, STAMP, indicator.frame));

    let ticket = session.state.next_cast().unwrap();
    let gpu = session.gpu.as_mut().unwrap();
    let mut job = gpu.job(ticket.head(), None).unwrap();
    let (target, deadline) = job.queue.due(Instant::now()).unwrap();
    let (frame, evidence) = gpu.heads[0]
        .capture_cast(&mut session.state, target, deadline, &gpu.cursor, &ticket)
        .unwrap();
    job.queue.submit(frame, Vec::new()).unwrap();
    while job
        .queue
        .dispatch(Instant::now(), |_| Ok(true))
        .unwrap()
        .is_none()
    {
        let ready = poll_fn(|cx| job.queue.poll_ready(cx));
        if let Some(at) = job.queue.deadline() {
            if let Ok(result) = timeout_at(at, ready).await {
                result.unwrap();
            }
        } else {
            ready.await.unwrap();
        }
    }
    let bgra = pixels(job.queue.submitted_frame().unwrap()).unwrap();
    let sample = bgra.as_chunks::<4>().0[48 * 640 + 48];
    gpu.feed = Some(Box::new(Feed::submitted(job, ticket, evidence)));
    assert!(!portal.read(session));
    assert!(!portal.failed());
    assert_eq!(portal.presented(), None);
    assert_eq!(portal.pixel(48, 48), [0; 4]);
    (portal, sample)
}

fn deliver(session: &mut Session, portal: &mut Portal, conn: &Connection) -> bool {
    // Dispatch the entire client flush without advancing the GPU feed.
    conn.flush().unwrap();
    assert!(!portal.read(session));
    session.dispatch_cast().unwrap();
    portal.read(session)
}

fn rejected(session: &mut Session, portal: &mut Portal, conn: &Connection) {
    assert!(!deliver(session, portal, conn));
    assert!(portal.failed());
    assert_eq!(portal.presented(), None);
    assert_wiped(portal, &mut vec![0; 640 * 480 * 4]);

    // The stream itself stopped, not just the frame that lost permission.
    portal.capture(session);
    assert!(portal.failed());
    assert!(!portal.read(session));
    assert_eq!(portal.presented(), None);
}

fn restrict_float(change: impl FnOnce(&XdgToplevel, &XdgToplevel)) {
    workspace::render_desktop(async |session| {
        let (conn, mut queue, mut client) = public_float(session).await;
        let float = client.toplevel.take().unwrap();
        let _tile = attach_window(session, &solid(0), &conn, &mut queue, &mut client);
        workspace::settle(session).await;
        let (mut portal, sample) = resolved(session, false).await;
        assert!(sample[..3].iter().all(|v| (165..=166).contains(v)));
        change(&float, client.toplevel.as_ref().unwrap());
        rejected(session, &mut portal, &conn);
    });
}

fn only_window(session: &Session) -> yambaru_core::WindowId {
    let head = session.workspace_output(0).unwrap();
    session
        .workspace_scene()
        .unwrap()
        .views(head)
        .next()
        .unwrap()
        .target
        .placement
        .window
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_window_stream_survives_when_only_its_subsurface_is_visible() {
    workspace::render_desktop(async |session| {
        workspace::unshaded(session);
        let (conn, queue, app, root) = attach(session, &solid(173));
        position(session).await;
        let id = only_window(session);
        let mut portal = Portal::new(session);
        portal.start_window(session, id);

        // The same mapped root now presents only its synchronized child.
        app.crop_tree(&queue.handle(), &root, &solid(211), 192);
        conn.flush().unwrap();
        session.dispatch().unwrap();
        workspace::settle(session).await;
        portal.capture(session);
        super::receive(session, &mut portal).await;
        let sample = portal.pixel(48, 48);
        assert!(sample[..3].iter().all(|v| (198..=206).contains(v)));

        // A gap between the two buffers does not count as visible content.
        app.xdg.as_ref().unwrap().set_window_geometry(96, 0, 64, 64);
        root.commit();
        conn.flush().unwrap();
        session.dispatch().unwrap();
        workspace::settle(session).await;
        portal.capture(session);
        assert!(portal.failed());
        assert_eq!(portal.presented(), None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_window_stream_masks_the_public_tile_and_follows_only_its_own_permission() {
    for revoke_selected in [false, true] {
        workspace::render_desktop(async |session| {
            let (conn, _queue, float) = public_float(session).await;
            let id = only_window(session);
            let (other, _queue2, tile, _root) = attach(session, &solid(211));
            workspace::settle(session).await;
            let mut portal = Portal::new(session);
            portal.start_window(session, id);
            let (mut portal, sample) = resolve(session, portal).await;
            assert!(sample[..3].iter().all(|v| (165..=166).contains(v)));
            let client = if revoke_selected { &float } else { &tile };
            let role = client.toplevel.as_ref().unwrap();
            role.set_app_id("Vault".into());
            role.set_app_id("Public".into());
            if revoke_selected {
                rejected(session, &mut portal, &conn);
            } else {
                assert!(deliver(session, &mut portal, &other));
                assert_eq!(portal.pixel(48, 48), sample);
                assert_eq!(portal.pixel(175, 246), super::BLACK);
            }
        });
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_briefly_private_app_id_revokes_a_resolved_monitor_frame() {
    restrict_float(|float, _| {
        float.set_app_id("Vault".into());
        float.set_app_id("Public".into());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_brief_parent_assignment_revokes_a_resolved_monitor_frame() {
    restrict_float(|float, tile| {
        float.set_parent(Some(tile));
        float.set_parent(None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_private_sibling_revokes_only_monitor_frames_with_the_client_cursor() {
    for cursor in [false, true] {
        workspace::render_desktop(async |session| {
            let _under = public_float(session).await;
            let (conn, mut queue, mut client, tile) = attach(session, &solid(0));
            let owner = client.toplevel.take().unwrap();
            owner.set_app_id("Public".into());
            tile.commit();
            // This role never supplies any window pixels of its own.
            let _sibling = configure_window(session, &conn, &mut queue, &mut client);
            let qh = queue.handle();
            let pointer = client.seat.as_ref().unwrap().get_pointer(&qh, ());
            conn.flush().unwrap();
            workspace::settle(session).await;
            session.input(TestInput::Motion(160., 240., 2));
            conn.display().sync(&qh, ());
            conn.flush().unwrap();
            session.dispatch().unwrap();
            receive(&mut queue, &mut client);

            // Keep pointer focus on the black tile but place its white cursor
            // at (16, 16), over the other client's gray float.
            let image = client.compositor.as_ref().unwrap().create_surface(&qh, ());
            pointer.set_cursor(client.pointer_enter.unwrap(), Some(&image), 144, 224);
            client.attach_buffer(&qh, &image, &solid(255));
            conn.flush().unwrap();
            workspace::settle(session).await;
            let (mut portal, sample) = resolved(session, cursor).await;
            let sibling = client.toplevel.as_ref().unwrap();
            owner.set_app_id("Reader".into());
            sibling.set_app_id("Vault".into());
            sibling.set_app_id("Public".into());
            if cursor {
                assert!(sample[..3].iter().all(|&v| v > 235));
                rejected(session, &mut portal, &conn);
            } else {
                assert!(sample[..3].iter().all(|v| (165..=166).contains(v)));
                assert!(deliver(session, &mut portal, &conn));
                assert!(!portal.failed());
                assert_eq!(portal.presented(), Some(STAMP));
                assert_eq!(portal.pixel(48, 48), sample);
            }
        });
    }
}

pub(super) async fn region(
    session: &mut Session,
    start: (f64, f64),
    end: (f64, f64),
    cursor: bool,
) -> (crate::Screenshot, crate::Export) {
    session.input(TestInput::Motion(start.0, start.1, 2));
    workspace::settle(session).await;
    for (i, key) in [125, 25, 25, 125].into_iter().enumerate() {
        session.input(TestInput::Key(key, i < 2, 3 + i as u32));
    }
    let prompt = wait(session, 0).await;
    assert!(session.flip(prompt, STAMP, prompt.frame));
    if cursor {
        for down in [true, false] {
            session.input(TestInput::Key(46, down, 7));
        }
        let shown = wait(session, 0).await;
        assert!(session.flip(shown, STAMP, shown.frame));
    }
    session.input(TestInput::Button(0x110, true, 8));
    session.input(TestInput::Motion(end.0, end.1, 9));
    let selected = wait(session, 0).await;
    assert!(session.flip(selected, STAMP, selected.frame));
    session.input(TestInput::Button(0x110, false, 10));
    super::receive_shot(session).await
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn the_frozen_picker_crosshair_excludes_only_pixels_it_overwrites() {
    for last in [163, 167] {
        workspace::render_desktop(async |session| {
            session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
            let _outside = public_float(session).await;
            let (conn, _queue, tile, _root) = attach(session, &solid(211));
            let (receipt, image) =
                region(session, (160., 240.), (f64::from(last), 240.), true).await;
            assert_eq!((image.width, image.height), ((last - 159) as u32, 1));
            let pixels = image.bgra.as_chunks::<4>().0;
            let covered = last == 163;
            assert_eq!(pixels[0] == [255; 4], covered);
            assert!(pixels[1..].iter().all(|p| *p == [255; 4]));
            let role = tile.toplevel.as_ref().unwrap();
            role.set_app_id("Vault".into());
            role.set_app_id("Public".into());
            conn.flush().unwrap();
            session.dispatch().unwrap();
            assert_eq!(session.finish_screenshot(receipt), covered);
        });
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_cropped_file_observes_only_windows_inside_the_selected_pixels() {
    for in_crop in [false, true] {
        workspace::render_desktop(async |session| {
            session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
            let (conn, _queue, float) = public_float(session).await;
            let (other, _queue2, tile, _root) = attach(session, &solid(211));
            let (receipt, image) = region(session, (160., 240.), (191., 255.), false).await;
            assert_eq!((image.width, image.height), (32, 16));
            assert!(
                image
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| (198..=206).contains(&p[0]) && p[3] == 255)
            );
            let (owner, client) = if in_crop {
                (&other, &tile)
            } else {
                (&conn, &float)
            };
            let role = client.toplevel.as_ref().unwrap();
            role.set_app_id("Vault".into());
            role.set_app_id("Public".into());
            owner.flush().unwrap();
            session.dispatch().unwrap();
            assert_eq!(session.finish_screenshot(receipt), !in_crop);
        });
    }
}
