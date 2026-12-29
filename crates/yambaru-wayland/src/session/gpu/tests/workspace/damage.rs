use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::protocol::wl_output::Transform;
use wayland_client::protocol::wl_shm;
use yambaru_color::Kind;

use super::{Session, TestInput, Tile, plain_tiles, render_desktop, wait};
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
