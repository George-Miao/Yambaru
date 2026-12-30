use std::io::Write;

use yambaru_core::geometry::{Point, Rect, Size};

use super::{TestInput, assert_green, attach, green_window, ready, sample, workspace};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn workspace_export_revokes_only_for_pixels_exposed_beyond_a_private_mask() {
    stacked(false);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn full_backdrop_dim_occludes_even_under_a_transparent_client() {
    stacked(true);
}

fn stacked(dim: bool) {
    workspace::render_desktop(async |session| {
        let green = green_window(session);
        workspace::unshaded(session);
        session.input(TestInput::Motion(540., 410., 1));
        let (rear, _queue, public, root) = attach(session, &green);
        let lower = public.toplevel.as_ref().unwrap();
        lower.set_app_id("Public".into());
        root.commit();
        rear.flush().unwrap();
        workspace::settle(session).await;
        let back = session.state.focused_target().unwrap().placement;
        session
            .workspace_float(
                back,
                Some(Rect {
                    origin: Point { x: 160, y: 176 },
                    size: Size::new(128, 128).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;

        let mut red = tempfile::tempfile().unwrap();
        red.write_all(&[0, 0, 255, 255].repeat(64 * 64)).unwrap();
        let (front, _events, private, surface) = attach(session, &red);
        if dim {
            use std::os::fd::AsFd;

            use wayland_client::protocol::wl_shm;

            use super::super::{Client, sync};

            let mut globals = Client::default();
            let mut events = front.new_event_queue();
            let qh = events.handle();
            front.display().get_registry(&qh, ());
            sync(session, &front, &mut events, &mut globals);
            let clear = tempfile::tempfile().unwrap();
            clear.set_len(16384).unwrap();
            let pool = globals
                .shm
                .unwrap()
                .create_pool(clear.as_fd(), 16384, &qh, ());
            let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
            surface.attach(Some(&buffer), 0, 0);
            surface.damage(0, 0, 64, 64);
        } else {
            private
                .toplevel
                .as_ref()
                .unwrap()
                .set_app_id("Vault".into());
        }
        surface.commit();
        front.flush().unwrap();
        workspace::settle(session).await;
        let upper = session.state.focused_target().unwrap().placement;
        assert_ne!(upper, back);

        // Leave a 64px margin around the rear float. Then either expose its
        // left half, or let its green show through transparent upper pixels.
        for (x, covered) in [(96, true), (if dim { 96 } else { 224 }, false)] {
            if dim {
                session
                    .set_workspace_scene(crate::SceneProfile {
                        timing: crate::Timing::REDUCED,
                        style: crate::Style {
                            backdrop_dim: if covered { 255 } else { 32 },
                            inactive_dim: 0,
                            ..Default::default()
                        },
                    })
                    .unwrap();
            }
            session
                .workspace_float(
                    upper,
                    Some(Rect {
                        origin: Point { x, y: 112 },
                        size: Size::new(256, 256).unwrap(),
                    }),
                )
                .unwrap();
            workspace::settle(session).await;
            let permit = session.fixture_export(0).unwrap();
            ready(session).await;
            let image = session.take_export().unwrap().unwrap();
            if covered || !dim {
                assert_eq!(sample(&image, 256, 240), [0, 0, 0, 255]);
            }
            let left = sample(&image, 192, 240);
            if covered {
                assert_eq!(left, [0, 0, 0, 255]);
            } else {
                assert_green(left);
            }
            assert!(permit.current(session));
            lower.set_app_id("Vault".into());
            rear.flush().unwrap();
            session.dispatch().unwrap();
            assert_eq!(permit.current(session), covered, "mask starts at {x}");

            if covered {
                lower.set_app_id("Public".into());
                root.commit();
                rear.flush().unwrap();
                workspace::settle(session).await;
            }
        }
    });
}
