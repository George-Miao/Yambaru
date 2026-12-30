use std::io::Write;

use super::permission::region;
use super::{BLACK, TestInput, attach, position, workspace};
use crate::keyboard::Profile;
use crate::{GraphicsConfig, SceneProfile, Style, Timing, WindowConfig};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_rounded_crop_revokes_only_for_client_coverage_not_the_ring() {
    // At 1x the circle is centered on (48, 48). The nearest sample in the
    // 8x8 crop is 24.5 * sqrt(2) away. In the 13x7 crop only the last sample
    // reaches the antialias band: hypot(19.5, 25.5) is between 32 and 32.5.
    for (width, height, ring) in [(8, 8, 0), (13, 7, 0), (13, 7, 1)] {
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
                                radius: 32,
                                ring,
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
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[255; 16384]).unwrap();
            let (conn, _queue, client, surface) = attach(session, &file);
            let role = client.toplevel.as_ref().unwrap();
            role.set_app_id("Public".into());
            surface.commit();
            conn.flush().unwrap();
            position(session).await;

            let end = (15. + f64::from(width), 15. + f64::from(height));
            let (receipt, image) = region(session, (16., 16.), end, false).await;
            assert_eq!((image.width, image.height), (width, height));
            let (last, rest) = image.bgra.as_chunks::<4>().0.split_last().unwrap();
            assert!(rest.iter().all(|p| *p == BLACK));
            let [b, g, r, a] = *last;
            assert_eq!(a, 255);
            if width == 8 {
                assert_eq!(*last, BLACK);
            } else if ring == 0 {
                assert!(
                    [b, g, r].iter().all(|v| (120..=205).contains(v)),
                    "{last:?}"
                );
            } else {
                assert!(b > g && g > r && r > 30 && b < 205, "{last:?}");
            }

            role.set_app_id("Vault".into());
            role.set_app_id("Public".into());
            conn.flush().unwrap();
            session.dispatch().unwrap();
            assert_eq!(session.finish_screenshot(receipt), width == 8 || ring != 0);
        });
    }
}
