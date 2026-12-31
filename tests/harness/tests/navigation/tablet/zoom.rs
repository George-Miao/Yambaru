use super::{
    Event, GREEN, Key, Motion, RED, RemoveOutput, T, TabletTarget, Tip, barrel, button, cancelled,
    down, enter, fixed, frame, motion, pen, pixel, quiet, report, window,
};
use crate::keyboard::actions::desktop;
use crate::keyboard::{ZOOM_IN, magnify, secondary_pair, zoom_bindings};

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn rotated_display_maps_expire_on_unplug() {
    desktop(
        "tablet::zoom::rotated_display_maps_expire_on_unplug",
        |runtime, server| {
            let mut primary = window(runtime, server, 0, "Primary", RED);
            let [mut left, mut right] = secondary_pair(runtime, server, [RED, GREEN]);
            right.expect(Event::KeyboardFocus(true));
            server.call(|s| {
                s.workspace_rotate_180(1);
                s.input(Motion(1040., 120., 1));
            });
            magnify(server, 2);
            let draw = |target, phase, time, point| {
                report(server, 7, Some(target), pen(phase, time, point, 1.));
            };
            // Raw (540, 270) rotates to (420, 450), now on the green
            // side. Pan (600, 180) gives source (510, 315) before 150%.
            let point = (0.5625, 0.375);
            server.call(|s| {
                assert_eq!(pixel(s, 1, 359, 450), RED);
                assert_eq!(pixel(s, 1, 360, 450), GREEN);
                assert_eq!(pixel(s, 1, 420, 450), GREEN);
            });
            draw(TabletTarget::ActiveOutput, Tip::In, 4, point);
            enter(&frame(&mut right, 4), 20., 210., 65535);
            draw(TabletTarget::ActiveOutput, Tip::Out, 5, point);
            assert_eq!(frame(&mut right, 5), [T::Out]);
            draw(fixed(1), Tip::In, 6, point);
            enter(&frame(&mut right, 6), 20., 210., 65535);
            draw(fixed(1), Tip::Down, 7, point);
            down(&mut right, 7);
            server.refresh(|s| s.input(RemoveOutput(1)));
            cancelled(&mut right);
            draw(fixed(1), Tip::Up, 8, point);
            draw(fixed(1), Tip::Out, 9, point);
            draw(fixed(1), Tip::In, 10, (0.25, 0.5));
            draw(fixed(1), Tip::Out, 11, (0.25, 0.5));
            for app in [&mut primary, &mut left, &mut right] {
                quiet(app);
            }

            // A replacement connector starts upright. Park the mouse on
            // the other head, then bring the same zoom level back to it.
            server.refresh(|s| s.input(Motion(240., 120., 12)));
            server.refresh(|s| {
                s.workspace_replug(1).unwrap();
            });
            server.call(|s| {
                assert_eq!(pixel(s, 1, 479, 450), RED);
                assert_eq!(pixel(s, 1, 480, 450), GREEN);
            });
            draw(fixed(1), Tip::In, 13, point);
            enter(&frame(&mut right, 13), 40., 180., 65535);
            server.refresh(|s| s.input(Motion(880., 120., 14)));
            server.call(|s| {
                assert_eq!(pixel(s, 1, 599, 270), RED);
                assert_eq!(pixel(s, 1, 600, 270), GREEN);
            });
            // The stationary pen is re-hit on the newly presented picture.
            assert_eq!(frame(&mut right, 13), [T::Out]);
            enter(&frame(&mut left, 13), 300., 150., 65535);
            draw(fixed(1), Tip::Out, 15, point);
            assert_eq!(frame(&mut left, 15), [T::Out]);
            quiet(&mut primary);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn held_pen_tracks_the_picture_without_switching_surfaces() {
    desktop(
        "tablet::zoom::held_pen_tracks_the_picture_without_switching_surfaces",
        |runtime, server| {
            let [mut left, mut right] = secondary_pair(runtime, server, [RED, GREEN]);
            right.expect(Event::KeyboardFocus(true));
            server.input(Motion(800., 120., 1));
            let draw = |phase, time, wheel| {
                let mut sample = pen(phase, time, (450. / 640., 0.25), 1.);
                sample.wheel = wheel;
                report(server, 7, Some(fixed(1)), sample);
            };
            draw(Tip::In, 2, Some((0., 0)));
            enter(&frame(&mut right, 2), 130., 120., 65535);
            draw(Tip::Down, 3, None);
            down(&mut right, 3);
            draw(barrel(true), 4, Some((15., 1)));
            let pressed = frame(&mut right, 4);
            assert!(pressed.contains(&T::Wheel {
                degrees: 15.,
                clicks: 1
            }));
            assert!(
                pressed
                    .iter()
                    .any(|e| matches!(e, T::Button { down: true, .. }))
            );

            // Zoom around x=160. The stationary pen now points at x=305
            // on the left, but the stroke still belongs to the right.
            zoom_bindings(server);
            server.frames(
                |s| s.input(Key(ZOOM_IN, true, 5)),
                |s| {
                    // First frame, not a correction after pen motion is
                    // delivered. Panel x=450 at 1.5x stays at pixel 675.
                    assert_eq!(pixel(s, 1, 675, 180), [255; 3]);
                    assert_eq!(pixel(s, 1, 650, 180), RED);
                    true
                },
            );
            server.input(Key(ZOOM_IN, false, 6));
            assert_eq!(
                frame(&mut right, 4),
                [T::Motion { x: -15., y: 120. }, T::Pressure(65535)]
            );
            quiet(&mut left);
            draw(Tip::Up, 7, None);
            assert!(frame(&mut right, 7).contains(&T::Up));

            // Only the barrel is held. Pan back over the original client.
            server.refresh(|s| s.input(Motion(1040., 120., 8)));
            assert_eq!(
                frame(&mut right, 7),
                [T::Motion { x: 105., y: 120. }, T::Pressure(65535)]
            );
            draw(barrel(false), 9, None);
            button(&mut right, 9, false);
            draw(Tip::Out, 10, None);
            assert_eq!(frame(&mut right, 10), [T::Out]);
            quiet(&mut left);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn focused_tablet_fits_only_the_visible_letterbox() {
    desktop(
        "tablet::zoom::focused_tablet_fits_only_the_visible_letterbox",
        |runtime, server| {
            let [mut peer, mut app] = secondary_pair(runtime, server, [GREEN, RED]);
            let id = app.client.commit_acked(64, 32, RED).unwrap();
            app.expect(Event::Frame(id));
            app.expect(Event::KeyboardFocus(true));
            server.call(|s| {
                s.workspace_rotate_180(1);
                s.input(Motion(1040., 80., 1));
            });
            magnify(server, 2);
            // The camera sees [200,520) x [40,280) logically. The 64x32
            // buffer fills [320,640) x [160,320), so just its top-left
            // 40x24 is visible. The blank area above it is not a target.
            server.call(|s| {
                assert_eq!(pixel(s, 1, 359, 450), GREEN);
                assert_ne!(pixel(s, 1, 360, 359), RED);
                assert_eq!(pixel(s, 1, 360, 360), RED);
                assert_eq!(pixel(s, 1, 959, 719), RED);
            });
            let draw = |phase, time| {
                report(
                    server,
                    7,
                    Some(TabletTarget::FocusedWindow),
                    pen(phase, time, (0.125, 0.25), 1.),
                );
            };
            draw(Tip::In, 4);
            enter(&frame(&mut app, 4), 35., 18., 65535);
            // Move the crop to [240,560) x [200,440). The visible client
            // rectangle is now [0,48) x [8,32), not a rescaled full slot.
            server.refresh(|s| s.input(Motion(1120., 400., 5)));
            server.call(|s| {
                assert_eq!(pixel(s, 1, 240, 359), RED);
                assert_ne!(pixel(s, 1, 240, 360), RED);
            });
            motion(&frame(&mut app, 4), 42., 26., 65535);
            draw(Tip::Down, 6);
            down(&mut app, 6);
            // At the left edge the crop ends exactly where the focused
            // window begins. Restoring the view must not restart the stroke.
            server.refresh(|s| s.input(Motion(640., 400., 7)));
            cancelled(&mut app);
            server.refresh(|s| s.input(Motion(1120., 400., 8)));
            draw(Tip::Up, 9);
            draw(Tip::Out, 10);
            quiet(&mut app);
            draw(Tip::In, 11);
            enter(&frame(&mut app, 11), 42., 26., 65535);
            draw(Tip::Out, 12);
            assert_eq!(frame(&mut app, 12), [T::Out]);
            quiet(&mut peer);
        },
    );
}
