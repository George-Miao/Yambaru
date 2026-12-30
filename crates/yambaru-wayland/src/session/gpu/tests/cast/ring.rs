use super::permission::{region, solid};
use super::{Point, Rect, Size, TestInput, attach, workspace};
use crate::keyboard::Profile;
use crate::{GraphicsConfig, SceneProfile, Style, Timing, WindowConfig};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn an_opaque_float_ring_excludes_the_tile_beneath_it_from_screenshot_permissions() {
    for left in [128, 127] {
        workspace::render_desktop(async |session| {
            session.install_keyboard(Profile::desktop().prepare().unwrap());
            session
                .configure_scene(
                    GraphicsConfig {
                        private_apps: vec!["Vault".into()],
                        ..Default::default()
                    },
                    Some(WindowConfig {
                        profile: SceneProfile {
                            timing: Timing::REDUCED,
                            style: Style {
                                radius: 0,
                                ring: 4,
                                shadow: 0,
                                inactive_dim: 0,
                                ..Default::default()
                            },
                        },
                        ..Default::default()
                    }),
                )
                .unwrap();
            session.input(TestInput::Motion(540., 410., 1));
            let (conn, _queue, tile, surface) = attach(session, &solid(173));
            let role = tile.toplevel.as_ref().unwrap();
            role.set_app_id("Public".into());
            surface.commit();
            conn.flush().unwrap();

            workspace::settle(session).await;
            let _float = attach(session, &solid(255));
            workspace::settle(session).await;
            let placement = session.state.focused_target().unwrap().placement;
            session
                .workspace_float(
                    placement,
                    Some(Rect {
                        origin: Point { x: 128, y: 208 },
                        size: Size::new(64, 64).unwrap(),
                    }),
                )
                .unwrap();
            workspace::settle(session).await;
            // The left ring covers x=128..132. Only x=127 exposes the tile.
            let (receipt, image) =
                region(session, (f64::from(left), 240.), (131., 240.), false).await;
            assert_eq!((image.width, image.height), (132 - left, 1));
            let (tile, ring) = image
                .bgra
                .as_chunks::<4>()
                .0
                .split_at((128 - left) as usize);
            if left == 127 {
                assert!(tile[0][..3].iter().all(|v| (165..=166).contains(v)));
            }
            for &[b, g, r, a] in ring {
                assert!(b > g && g > r && r > 80 && a == 255, "{b} {g} {r} {a}");
            }

            role.set_app_id("Vault".into());
            role.set_app_id("Public".into());
            conn.flush().unwrap();
            session.dispatch().unwrap();
            assert_eq!(session.finish_screenshot(receipt), left == 128);
        });
    }
}
