use std::os::fd::AsFd;

use wayland_client::protocol::wl_shm;

use super::capture::region;
use super::{Fixture, GraphicsConfig, Point, Rect, SceneProfile, Size, add_tile, desktop};
use crate::session::projected::tests::bind_viewporter;

fn rejected_float() -> Fixture {
    let mut f = desktop();
    f.session
        .configure_scene(
            GraphicsConfig {
                private_apps: vec!["Left".into()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let placement = f.session.state.focused_target().unwrap().placement;
    // The original surface stays in f.surface; the new toplevel is the tile.
    let mut f = add_tile(f);
    let (viewport, shm, qh) = bind_viewporter(&mut f.session, &f.conn, &f.surface);
    // The crop imports normally, but Pixman cannot paint a texture this wide.
    let width = i32::from(i16::MAX);
    let stride = width * 4;
    let file = tempfile::tempfile().unwrap();
    file.set_len(stride as u64).unwrap();
    let pool = shm.create_pool(file.as_fd(), stride, &qh, ());
    let buffer = pool.create_buffer(0, width, 1, stride, wl_shm::Format::Xrgb8888, &qh, ());
    viewport.set_source(0., 0., 2., 1.);
    viewport.set_destination(64, 64);
    f.surface.attach(Some(&buffer), 0, 0);
    f.surface.damage(0, 0, 64, 64);
    f.surface.commit();
    f.dispatch();

    f.session
        .workspace_float(
            placement,
            Some(Rect {
                origin: Point { x: 24, y: 8 },
                size: Size::new(40, 40).unwrap(),
            }),
        )
        .unwrap();
    f.session
        .set_workspace_scene(SceneProfile {
            timing: crate::Timing::REDUCED,
            style: crate::Style {
                ring: 0,
                shadow: 0,
                inactive_dim: 0,
                ..Default::default()
            },
        })
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    f
}

#[test]
fn a_rejected_private_float_still_masks_the_tile_for_screenshot_publication() {
    for last in [63, 64] {
        let mut f = rejected_float();
        let (receipt, image) = region(&mut f, [32, 35], [last, 40], false);

        // The display shows the tile even where the capture painted a mask.
        assert_eq!(f.slot.0[38 * 400 + 40 * 4..][..3], [185; 3]);
        assert_eq!((image.width, image.height), ((last - 31) as u32, 6));
        for (i, &pixel) in image.bgra.as_chunks::<4>().0.iter().enumerate() {
            let x = 32 + i % image.width as usize;
            let expected = if x < 64 {
                [23, 18, 13, 255]
            } else {
                [185, 185, 185, 255]
            };
            assert_eq!(pixel, expected, "at column {x}");
        }

        let tile = f.client.toplevel.as_ref().unwrap();
        tile.set_app_id("Left".into());
        tile.set_app_id("Right".into());
        f.dispatch();
        assert_eq!(f.session.finish_screenshot(receipt), last == 63);
    }
}
