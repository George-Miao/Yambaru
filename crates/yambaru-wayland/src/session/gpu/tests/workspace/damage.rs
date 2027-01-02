use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::protocol::wl_output::Transform;
use wayland_client::protocol::wl_shm;
use yambaru_color::Kind;

use super::{Client, Session, TestInput, Tile, plain_tiles, render_desktop, sync, wait};
use crate::session::projected::tests::bind_viewporter;

struct Canvas {
    tile: Tile,
    pixels: [[u8; 4]; 64 * 64],
}

impl Canvas {
    async fn new(session: &mut Session) -> Self {
        plain_tiles(session);
        session.input(TestInput::Motion(540., 410., 1));
        Self {
            tile: Tile::map(session, 32).await,
            pixels: [[32; 4]; 64 * 64],
        }
    }

    fn update(&mut self, x: usize, gray: u8) {
        for row in &mut self.pixels.as_chunks_mut::<64>().0[17..21] {
            row[x..x + 3].fill([gray; 4]);
        }
    }

    fn commit(&self) {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(self.pixels.as_flattened()).unwrap();
        let buffer = self.tile.app.buffer(&self.tile.queue.handle(), &file);
        self.tile.root.attach(Some(&buffer), 0, 0);
        self.tile.root.commit();
        self.tile.conn.flush().unwrap();
    }

    async fn show(&self, session: &mut Session) -> ([i32; 4], Vec<u8>) {
        self.commit();
        let target = wait(session, 0).await;
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.to_vec();
        let area = session.gpu_frame(0).unwrap().repaint();
        assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        (area, pixels)
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_static_child_does_not_force_a_repaint_or_swallow_its_parents_callbacks() {
    render_desktop(async |session| {
        let mut canvas = Canvas::new(session).await;
        let (_, bare) = canvas.show(session).await;
        let mut client = Client::default();
        let mut queue = canvas.tile.conn.new_event_queue();
        let qh = queue.handle();
        let conn = &canvas.tile.conn;
        let root = &canvas.tile.root;
        conn.display().get_registry(&qh, ());
        sync(session, conn, &mut queue, &mut client);
        let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let _role = client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, root, &qh, ());
        let viewport = client
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&child, &qh, ());
        viewport.set_destination(32, 32);
        let show = async |session: &mut Session, pixels: &[[u8; 4]; 64 * 64]| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(pixels.as_flattened()).unwrap();
            let buffer = canvas.tile.app.buffer(&canvas.tile.queue.handle(), &file);
            child.attach(Some(&buffer), 0, 0);
            child.commit();
            root.commit();
            conn.flush().unwrap();
            let target = wait(session, 0).await;
            let area = session.gpu_frame(0).unwrap().repaint();
            let pixels = session.resolved(0, Kind::Sdr).unwrap().1.to_vec();
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
            (area, pixels)
        };
        canvas.pixels.fill([85; 4]);
        child.damage_buffer(0, 0, 64, 64);
        let (_, mapped) = show(session, &canvas.pixels).await;
        assert!(mapped != bare);

        // Terminals can request another callback without attaching content.
        root.frame(&qh, 7);
        client.presentation.as_ref().unwrap().feedback(root, &qh, 4);
        root.commit();
        conn.flush().unwrap();
        let target = wait(session, 0).await;
        assert_eq!(session.gpu_frame(0).unwrap().repaint(), [0; 4]);
        assert!(session.resolved(0, Kind::Sdr).unwrap().1 == mapped);
        assert!(sync(session, conn, &mut queue, &mut client).is_empty());
        assert!(client.feedback.is_empty());
        let at = session.state.started.elapsed();
        assert!(session.flip(target, at, target.frame));
        assert_eq!(
            sync(session, conn, &mut queue, &mut client),
            [(7, at.as_millis() as u32)]
        );
        assert_eq!(client.feedback, [(4, Some(target.frame as u32))]);

        for row in &mut canvas.pixels.as_chunks_mut::<64>().0[17..21] {
            row[11..14].fill([214; 4]);
        }
        child.damage_buffer(11, 17, 3, 4);
        let ([x, y, r, b], partial) = show(session, &canvas.pixels).await;
        assert!(partial != mapped && (r - x) * (b - y) < 64 * 64);
        child.damage_buffer(0, 0, 64, 64);
        let (_, reference) = show(session, &canvas.pixels).await;
        assert!(partial == reference);

        child.attach(None, 0, 0);
        child.commit();
        root.commit();
        conn.flush().unwrap();
        let target = wait(session, 0).await;
        assert!(session.resolved(0, Kind::Sdr).unwrap().1 == bare);
        assert!(session.flip(target, session.state.started.elapsed(), target.frame));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn destroying_a_child_refits_the_root_without_committing_its_app_id_or_configure() {
    use super::super::cast::capture;
    use super::{gray, settle};
    use crate::GraphicsConfig;

    render_desktop(async |session| {
        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec!["Vault".into()],
                ..Default::default()
            })
            .unwrap();
        plain_tiles(session);
        session.input(TestInput::Motion(540., 410., 1));
        let mut tile = Tile::map(session, 173).await;
        let shown = |session: &Session| {
            session
                .workspace_surface(tile.owner.placement.window)
                .unwrap()
                .displayed(tile.owner.output)
                .unwrap()
                .commit()
        };
        let bare = shown(session);
        let mut client = Client::default();
        let mut queue = tile.conn.new_event_queue();
        let qh = queue.handle();
        tile.conn.display().get_registry(&qh, ());
        sync(session, &tile.conn, &mut queue, &mut client);
        let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let role = client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &tile.root, &qh, ());
        role.set_position(64, 0);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[85; 16384]).unwrap();
        tile.app.attach_buffer(&tile.queue.handle(), &child, &file);
        tile.app
            .toplevel
            .as_ref()
            .unwrap()
            .set_app_id("Vault".into());
        tile.root.commit();
        // Request a fresh configure without changing the tile's layout.
        tile.app.toplevel.as_ref().unwrap().unset_fullscreen();
        tile.conn.flush().unwrap();
        let wide = wait(session, 0).await;
        gray(session, 240, 240, 85);
        assert!(session.flip(wide, session.state.started.elapsed(), wide.frame));
        let tree = shown(session);
        assert_eq!(tree.geometry.size.width(), 128);

        // Dispatch the configure and send its ack, but no root commit.
        sync(session, &tile.conn, &mut queue, &mut client);
        tile.queue.dispatch_pending(&mut tile.app).unwrap();
        tile.app
            .toplevel
            .as_ref()
            .unwrap()
            .set_app_id("Public".into());
        role.destroy();
        tile.conn.flush().unwrap();
        let narrow = wait(session, 0).await;
        // Removing the child's draw alone would leave the right half empty.
        gray(session, 240, 240, 173);
        assert_eq!(shown(session), tree);
        assert!(session.flip(narrow, session.state.started.elapsed(), narrow.frame));
        let root = shown(session);
        assert_eq!(root.geometry, bare.geometry);
        assert_eq!((root.id, root.serial), (tree.id, tree.serial));
        let sample = 240 * 640 + 240;
        let masked = capture(session).await;
        assert_eq!(masked.as_chunks::<4>().0[sample], [0, 0, 0, 255]);

        tile.root.commit();
        tile.conn.flush().unwrap();
        settle(session).await;
        assert_ne!(shown(session).serial, tree.serial);
        assert!(capture(session).await[sample * 4] > 150);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_clipped_parent_can_move_a_child_without_moving_either_pixel_edge() {
    use wayland_client::Proxy;
    use wayland_server::Resource;

    render_desktop(async |session| {
        let canvas = Canvas::new(session).await;
        let mut client = Client::default();
        let mut queue = canvas.tile.conn.new_event_queue();
        let qh = queue.handle();
        let conn = &canvas.tile.conn;
        let root = &canvas.tile.root;
        conn.display().get_registry(&qh, ());
        sync(session, conn, &mut queue, &mut client);
        let compositor = client.compositor.unwrap();
        let sub = client.sub.unwrap();
        let view = client.viewporter.unwrap();
        let main = view.get_viewport(root, &qh, ());
        main.set_destination(4096, 4096);
        let parent = compositor.create_surface(&qh, ());
        let child = compositor.create_surface(&qh, ());
        let owner = sub.get_subsurface(&parent, root, &qh, ());
        let front = sub.get_subsurface(&child, &parent, &qh, ());
        let tiny = view.get_viewport(&parent, &qh, ());
        tiny.set_destination(1, 1);
        front.set_position(128, 128);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[212; 16384]).unwrap();
        for surface in [&child, &parent] {
            canvas
                .tile
                .app
                .attach_buffer(&canvas.tile.queue.handle(), surface, &file);
        }
        root.commit();
        conn.flush().unwrap();
        let target = wait(session, 0).await;
        assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        let point = session
            .state
            .layers
            .iter()
            .find(|l| l.surface.id().protocol_id() == child.id().protocol_id())
            .unwrap()
            .global((16., 16.).into());
        let local = |session: &Session| {
            let layer = session.state.layer_at(point).unwrap();
            assert_eq!(layer.surface.id().protocol_id(), child.id().protocol_id());
            layer.local(point).x
        };
        let old = local(session);
        // The intermediate parent covers no pixels. Only its commit serial
        // changes; the visible leaf moves by less than a tenth of a pixel.
        owner.set_desync();
        front.set_position(129, 128);
        parent.commit();
        conn.flush().unwrap();
        let current = wait(session, 0).await;
        assert_eq!(session.gpu_frame(0).unwrap().repaint(), [0; 4]);
        assert_eq!(local(session), old);
        assert!(session.flip(current, session.state.started.elapsed(), current.frame));
        assert!((local(session) - (old - 1.)).abs() < 1e-6);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn patches_match_a_full_repaint_in_surface_and_buffer_coordinates() {
    render_desktop(async |session| {
        let mut client = Canvas::new(session).await;
        for (i, transform) in [
            Transform::Normal,
            Transform::_90,
            Transform::_180,
            Transform::_270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ]
        .into_iter()
        .enumerate()
        {
            let surface = &client.tile.root;
            surface.set_buffer_transform(transform);
            surface.damage(0, 0, 64, 64);
            let (full, before) = client.show(session).await;
            client.update(11, 64 + 20 * i as u8);
            if i == 0 {
                client.tile.root.damage(11, 17, 3, 4);
            } else {
                client.tile.root.damage_buffer(11, 17, 3, 4);
            }
            let ([x, y, r, b], partial) = client.show(session).await;
            assert!(partial != before, "missing change for {transform:?}");
            assert!(
                (r - x) * (b - y) < (full[2] - full[0]) * (full[3] - full[1]) / 4,
                "unbounded patch for {transform:?}: {:?}",
                [x, y, r, b]
            );
            client.tile.root.damage(0, 0, 64, 64);
            let (_, reference) = client.show(session).await;
            assert!(partial == reference, "stale pixels for {transform:?}");
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn separate_frame_requests_keep_the_next_buffer_damage_local() {
    render_desktop(async |session| {
        let mut canvas = Canvas::new(session).await;
        let (full, before) = canvas.show(session).await;
        let mut client = Client::default();
        let mut queue = canvas.tile.conn.new_event_queue();
        for id in [7, 8] {
            canvas.tile.root.frame(&queue.handle(), id);
            canvas.tile.root.commit();
        }
        canvas.update(11, 195);
        canvas.tile.root.damage_buffer(11, 17, 3, 4);
        let ([x, y, r, b], partial) = canvas.show(session).await;
        assert!(partial != before);
        assert!((r - x) * (b - y) < (full[2] - full[0]) * (full[3] - full[1]) / 4);
        let done = sync(session, &canvas.tile.conn, &mut queue, &mut client);
        assert!(matches!(done.as_slice(), [(7, a), (8, b)] if a == b));

        canvas.tile.root.damage_buffer(0, 0, 64, 64);
        let (_, reference) = canvas.show(session).await;
        assert!(partial == reference);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unshown_transforms_cannot_rebase_surface_damage() {
    render_desktop(async |session| {
        let mut canvas = Canvas::new(session).await;
        for attached in [false, true] {
            canvas.pixels.fill([32; 4]);
            canvas.update(11, 170);
            canvas.tile.root.damage(0, 0, 64, 64);
            canvas.show(session).await;
            let root = &canvas.tile.root;
            root.set_buffer_transform(Transform::_180);
            if attached {
                // The changed rectangle is in the rotated surface's space.
                canvas.update(11, 239);
                canvas.tile.root.damage(50, 43, 3, 4);
                canvas.commit();
                canvas.tile.root.set_buffer_transform(Transform::Normal);
                canvas.tile.root.commit();
                canvas.tile.conn.flush().unwrap();
            } else {
                // Rotate the storage to match the intervening view. Relative
                // to that view only the fresh patch is different.
                root.commit();
                root.set_buffer_transform(Transform::Normal);
                canvas.pixels.reverse();
                canvas.update(5, 203);
                canvas.tile.root.damage(5, 17, 3, 4);
                canvas.commit();
            }
            let target = wait(session, 0).await;
            let repaired = session.resolved(0, Kind::Sdr).unwrap().1.to_vec();
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
            canvas.tile.root.damage(0, 0, 64, 64);
            let (_, reference) = canvas.show(session).await;
            assert!(repaired == reference, "attached before reset: {attached}");
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_failed_upload_cannot_relabel_the_last_good_pixels() {
    render_desktop(async |session| {
        let mut canvas = Canvas::new(session).await;
        let (_, original) = canvas.show(session).await;
        canvas.update(5, 240);
        let root = &canvas.tile.root;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(canvas.pixels.as_flattened()).unwrap();
        let buffer = canvas.tile.app.buffer(&canvas.tile.queue.handle(), &file);
        root.attach(Some(&buffer), 0, 0);
        root.damage_buffer(5, 17, 3, 4);
        root.commit();
        // Drop the protocol object before the guarded read faults, so this
        // client can keep using the surface after the rejected upload.
        buffer.destroy();
        file.set_len(0).unwrap();
        canvas.tile.conn.flush().unwrap();
        session.dispatch().unwrap();

        let mut queue = canvas.tile.conn.new_event_queue::<Client>();
        root.frame(&queue.handle(), 7);
        root.commit();
        canvas.tile.conn.flush().unwrap();
        let retained = wait(session, 0).await;
        assert!(session.resolved(0, Kind::Sdr).unwrap().1 == original);
        assert!(session.flip(retained, session.state.started.elapsed(), retained.frame));
        let done = sync(
            session,
            &canvas.tile.conn,
            &mut queue,
            &mut Client::default(),
        );
        assert!(matches!(done.as_slice(), [(7, _)]));

        root.commit();
        canvas.update(51, 128);
        canvas.tile.root.damage_buffer(51, 17, 3, 4);
        let (_, repaired) = canvas.show(session).await;
        canvas.tile.root.damage_buffer(0, 0, 64, 64);
        let (_, reference) = canvas.show(session).await;
        assert!(repaired == reference);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_patch_must_be_repaired_even_if_the_next_commit_damages_elsewhere() {
    render_desktop(async |session| {
        let mut client = Canvas::new(session).await;
        client.update(5, 240);
        client.tile.root.damage_buffer(5, 17, 3, 4);
        client.commit();
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        client.update(51, 128);
        client.tile.root.damage_buffer(51, 17, 3, 4);
        let (_, repaired) = client.show(session).await;
        client.tile.root.damage_buffer(0, 0, 64, 64);
        let (_, reference) = client.show(session).await;
        assert!(
            repaired == reference,
            "a discarded frame was used as history"
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn subtexel_source_expands_rounding_error_with_the_viewport() {
    render_desktop(async |session| {
        let client = Canvas::new(session).await;
        let surface = &client.tile.root;
        let (viewport, shm, qh) = bind_viewporter(session, &client.tile.conn, surface);
        // At this magnification adjacent f32 texel coordinates are several
        // screen pixels apart near the step between texels 3071 and 3072.
        viewport.set_source(3072. - 1. / 256., 0., 2. / 256., 1.);
        viewport.set_destination(512, 64);
        let show = async |session: &mut Session, light: u8| {
            let mut file = tempfile::tempfile().unwrap();
            let mut row = [[32; 4]; 4096];
            row[3072] = [light; 4];
            file.write_all(row.as_flattened()).unwrap();
            let pool = shm.create_pool(file.as_fd(), 16384, &qh, ());
            let buffer = pool.create_buffer(0, 4096, 1, 16384, wl_shm::Format::Xrgb8888, &qh, ());
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            client.tile.conn.flush().unwrap();
            let target = wait(session, 0).await;
            let pixels = session.resolved(0, Kind::Sdr).unwrap().1.to_vec();
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
            pixels
        };
        surface.damage(0, 0, 512, 64);
        let before = show(session, 32).await;
        surface.damage_buffer(3072, 0, 1, 1);
        let patch = show(session, 219).await;
        surface.damage(0, 0, 512, 64);
        let reference = show(session, 219).await;
        assert!(before != reference, "the changed texel must be visible");
        assert!(
            patch == reference,
            "stale pixels at the fractional crop boundary"
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_refresh_transition_can_flip_without_redrawing_an_idle_workspace() {
    render_desktop(async |session| {
        let canvas = Canvas::new(session).await;
        let (_, shown) = canvas.show(session).await;
        for _ in 0..2 {
            session
                .gpu
                .as_mut()
                .unwrap()
                .request_scanout(&mut session.state, 0);
            let target = wait(session, 0).await;
            assert_eq!(session.gpu_frame(0).unwrap().repaint(), [0; 4]);
            assert!(session.resolved(0, Kind::Sdr).unwrap().1 == shown);
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        }
    });
}
