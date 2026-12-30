use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::protocol::wl_shm;
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;

use super::{
    Action, Fixture, GraphicsConfig, HEAD, Point, Portal, Rect, SceneProfile, Size, TestInput,
    add_tile, attach, desktop, left_tile, ms, press, render_screenshot, screenshot, shortcut,
};
use crate::session::projected::tests::bind_viewporter;

fn protected_desktop() -> Fixture {
    let mut f = desktop();
    f.session
        .configure_scene(
            GraphicsConfig {
                private_apps: vec!["Vault".into()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    f
}

// Keep both mapped roles on one connection so the client can assign a parent.
fn tiles() -> (Fixture, XdgToplevel) {
    let f = protected_desktop();
    let left = f.client.toplevel.clone().unwrap();
    (add_tile(f), left)
}

fn protect_briefly(f: &mut Fixture, left: &XdgToplevel) {
    left.set_app_id("Vault".into());
    left.set_app_id("Left".into());
    f.dispatch();
}

fn transient_briefly(f: &mut Fixture, left: &XdgToplevel) {
    let right = f.client.toplevel.as_ref().unwrap();
    right.set_parent(Some(left));
    right.set_parent(None);
    f.dispatch();
}

#[test]
fn restoring_a_public_id_in_one_flush_cannot_redeem_an_encoded_screenshot() {
    let (mut f, left) = tiles();
    let (receipt, image) = screenshot(&mut f, 1);
    assert_eq!(
        image.bgra.as_chunks::<4>().0[40 * 96 + 24],
        [73, 73, 73, 255]
    );
    protect_briefly(&mut f, &left);
    assert!(!f.session.finish_screenshot(receipt));
}

#[test]
fn a_brief_parent_assignment_revokes_only_the_outstanding_screenshot() {
    let (mut f, left) = tiles();
    let (old, first) = screenshot(&mut f, 1);
    assert_eq!(
        first.bgra.as_chunks::<4>().0[40 * 96 + 72],
        [185, 185, 185, 255]
    );
    transient_briefly(&mut f, &left);
    f.session.dispatch_cast().unwrap();

    let (new, replacement) = screenshot(&mut f, 2);
    assert_eq!(replacement.bgra, first.bgra);
    assert!(!f.session.finish_screenshot(old));
    assert!(f.session.finish_screenshot(new));
}

#[test]
fn a_window_screenshot_survives_when_another_client_becomes_private() {
    let mut f = protected_desktop();
    left_tile(&mut f);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[185; 16384]).unwrap();
    let _other = attach(&mut f.session, &file);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();

    shortcut(&mut f.session, Action::ScreenshotWindow);
    let (receipt, image) = render_screenshot(&mut f, 1);
    assert_eq!((image.width, image.height), (48, 48));
    assert_eq!(image.bgra.len(), 48 * 48 * 4);
    assert!(
        image
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [185, 185, 185, 255])
    );
    assert_eq!(f.slot.0[40 * 400 + 24 * 4..][..3], [73; 3]);
    f.client
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("Vault".into());
    f.dispatch();
    assert!(f.session.finish_screenshot(receipt));
}

#[test]
fn a_masked_tile_becoming_briefly_eligible_cannot_invalidate_a_held_file() {
    let (mut f, _) = tiles();
    let right = f.client.toplevel.clone().unwrap();
    right.set_app_id("Vault".into());
    f.dispatch();
    let (receipt, image) = screenshot(&mut f, 1);
    let pixels = image.bgra.as_chunks::<4>().0;
    assert_eq!(pixels[40 * 96 + 24], [73, 73, 73, 255]);
    assert_eq!(pixels[40 * 96 + 72], [23, 18, 13, 255]);
    right.set_app_id("Right".into());
    right.set_app_id("Vault".into());
    f.dispatch();
    assert!(f.session.finish_screenshot(receipt));
}

pub(super) fn region(
    f: &mut Fixture,
    [left, top]: [i32; 2],
    [x, y]: [i32; 2],
    cursor: bool,
) -> (crate::Screenshot, crate::Export) {
    f.session
        .input(TestInput::Motion(f64::from(left), f64::from(top), 1));
    shortcut(&mut f.session, Action::Screenshot);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    if cursor {
        press(&mut f.session, 46);
        f.submit(1, 2);
        assert!(f.session.state.flipped(1, 2, ms(20)));
    }
    f.session.input(TestInput::Button(0x110, true, 3));
    f.session
        .input(TestInput::Motion(f64::from(x), f64::from(y), 4));
    f.submit(1, 3);
    assert!(f.session.state.flipped(1, 3, ms(30)));
    f.session.input(TestInput::Button(0x110, false, 5));
    render_screenshot(f, 4)
}

#[test]
fn rounded_clipping_excludes_empty_corners_but_not_the_antialias_band() {
    for (w, h) in [(8, 8), (13, 7)] {
        let mut f = protected_desktop();
        left_tile(&mut f);
        f.session
            .set_workspace_scene(SceneProfile {
                timing: crate::Timing::REDUCED,
                style: crate::Style {
                    radius: 32,
                    ring: 0,
                    shadow: 0,
                    ..Default::default()
                },
            })
            .unwrap();
        f.session.state.update_workspaces().unwrap();
        f.session.present_workspaces().unwrap();
        // The fitted 64px circle is centered at (48,32). Only the 13x7
        // crop reaches its antialias fringe, at the last pixel.
        let (receipt, image) = region(&mut f, [16, 0], [15 + w, h - 1], false);
        let (last, rest) = image.bgra.as_chunks::<4>().0.split_last().unwrap();
        assert!(rest.iter().all(|p| *p == [23, 18, 13, 255]));
        if w == 8 {
            assert_eq!(*last, [23, 18, 13, 255]);
        } else {
            assert!((24..73).contains(&last[0]), "{last:?}");
        }
        let left = f.client.toplevel.clone().unwrap();
        protect_briefly(&mut f, &left);
        assert_eq!(f.session.finish_screenshot(receipt), w == 8);
    }
}

#[test]
fn only_pixels_outside_the_frozen_crosshair_can_revoke_a_file() {
    for last in [35, 39] {
        let (mut f, left) = tiles();
        let (receipt, image) = region(&mut f, [32, 35], [last, 35], true);
        assert_eq!((image.width, image.height), ((last - 31) as u32, 1));
        let pixels = image.bgra.as_chunks::<4>().0;
        let covered = last == 35;
        assert_eq!(
            pixels[0],
            if covered { [255; 4] } else { [73, 73, 73, 255] }
        );
        assert!(pixels[1..].iter().all(|p| *p == [255; 4]));
        protect_briefly(&mut f, &left);
        assert_eq!(f.session.finish_screenshot(receipt), covered);
    }
}

#[test]
fn a_solid_float_and_its_ring_hide_the_tile_but_a_translucent_float_does_not() {
    for (style, ring) in [
        (None, false),
        (Some(255), false),
        (Some(255), true),
        (Some(128), true),
        (Some(128), false),
    ] {
        let (mut f, left) = tiles();
        let placement = f.session.state.focused_target().unwrap().placement;
        f.session
            .workspace_float(
                placement,
                Some(Rect {
                    origin: Point { x: 24, y: 8 },
                    size: Size::new(40, 40).unwrap(),
                }),
            )
            .unwrap();
        if let Some(opacity) = style {
            f.session
                .set_workspace_scene(SceneProfile {
                    timing: crate::Timing::REDUCED,
                    style: crate::Style {
                        radius: 0,
                        ring: 4,
                        shadow: 0,
                        opacity,
                        inactive_dim: 0,
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        f.session.state.update_workspaces().unwrap();
        f.session.present_workspaces().unwrap();
        let x = if ring { 24 } else { 32 };
        let (receipt, image) = region(&mut f, [x, 30], [x + 3, 36], false);
        let opaque = style != Some(128);
        for &[b, g, r, a] in image.bgra.as_chunks::<4>().0 {
            assert_eq!(a, 255);
            if ring {
                assert!(b > g && g > r, "{b} {g} {r}");
            } else {
                assert_eq!([b, g, r] == [185; 3], opaque);
            }
        }
        protect_briefly(&mut f, &left);
        assert_eq!(f.session.finish_screenshot(receipt), opaque);
    }
}

#[test]
fn a_private_float_excludes_the_underlying_tile_only_inside_its_mask() {
    for styled in [false, true] {
        for last in [63, 64] {
            let (mut f, left) = tiles();
            let placement = f.session.state.focused_target().unwrap().placement;
            f.session
                .workspace_float(
                    placement,
                    Some(Rect {
                        origin: Point { x: 24, y: 8 },
                        size: Size::new(40, 40).unwrap(),
                    }),
                )
                .unwrap();
            if styled {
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
            }
            f.client
                .toplevel
                .as_ref()
                .unwrap()
                .set_app_id("Vault".into());
            f.dispatch();
            f.session.state.update_workspaces().unwrap();
            f.session.present_workspaces().unwrap();
            let (receipt, image) = region(&mut f, [32, 35], [last, 40], false);
            let pixels = image.bgra.as_chunks::<4>().0;
            assert_eq!(pixels[0], [23, 18, 13, 255]);
            let covered = last == 63;
            assert_eq!(
                pixels.last(),
                Some(if covered {
                    &[23, 18, 13, 255]
                } else {
                    &[73, 73, 73, 255]
                })
            );
            protect_briefly(&mut f, &left);
            assert_eq!(f.session.finish_screenshot(receipt), covered);
        }
    }
}

#[test]
fn the_last_included_column_decides_whether_to_revoke_a_region() {
    for last in [47, 48] {
        let (mut f, _) = tiles();
        let (receipt, image) = region(&mut f, [32, 35], [last, 40], false);
        let pixels = image.bgra.as_chunks::<4>().0;
        assert_eq!(pixels[0], [73, 73, 73, 255]);
        let includes_right = last == 48;
        let gray = if includes_right { 185 } else { 73 };
        assert_eq!(pixels.last(), Some(&[gray, gray, gray, 255]));
        let right = f.client.toplevel.as_ref().unwrap();
        right.set_app_id("Vault".into());
        right.set_app_id("Right".into());
        f.dispatch();
        assert_eq!(f.session.finish_screenshot(receipt), !includes_right);
    }
}

fn monitor(f: &mut Fixture) -> Portal {
    let mut portal = Portal::new(&mut f.session);
    portal.start(&mut f.session, HEAD, false);
    portal.capture(&mut f.session);
    // The first flip presents the indicator. Only the next draw has a copy.
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.dispatch_cast().unwrap();
    portal
}

fn expect_ready(f: &mut Fixture, mut portal: Portal, frame: u32, right: [u8; 4]) {
    let stamp = ms(frame * 10);
    assert!(f.session.state.flipped(1, frame.into(), stamp));
    f.session.dispatch_cast().unwrap();
    assert!(portal.read(&mut f.session));
    assert!(!portal.failed());
    assert_eq!(portal.presented(), Some(stamp));
    assert_eq!(portal.pixel(24, 40), [73, 73, 73, 255]);
    assert_eq!(portal.pixel(72, 40), right);
}

fn expect_stopped(f: &mut Fixture, mut portal: Portal) {
    f.session.dispatch_cast().unwrap();
    assert!(!portal.read(&mut f.session));
    assert!(portal.failed());
    assert_eq!(portal.presented(), None);
    for (x, y) in [(0, 0), (24, 40), (72, 40), (95, 63)] {
        assert_eq!(portal.pixel(x, y), [0, 0, 0, 255]);
    }
    // A failed frame must release the stream's exclusive grant as well.
    portal.start(&mut f.session, HEAD, false);
}

#[test]
fn a_damage_free_buffer_swap_cannot_mix_cached_pixels_with_new_opacity() {
    for opaque in [true, false] {
        let f = protected_desktop();
        let placement = f.session.state.focused_target().unwrap().placement;
        let mut f = add_tile(f);
        f.session
            .workspace_float(
                placement,
                Some(Rect {
                    origin: Point { x: 16, y: 0 },
                    size: Size::new(64, 64).unwrap(),
                }),
            )
            .unwrap();
        f.session
            .set_workspace_scene(SceneProfile {
                timing: crate::Timing::REDUCED,
                style: crate::Style {
                    radius: 0,
                    ring: 0,
                    shadow: 0,
                    inactive_dim: 0,
                    ..Default::default()
                },
            })
            .unwrap();
        let (_viewport, shm, qh) = bind_viewporter(&mut f.session, &f.conn, &f.surface);
        let black = tempfile::tempfile().unwrap();
        black.set_len(16384).unwrap();
        let pool = shm.create_pool(black.as_fd(), 16384, &qh, ());
        let buffer = |solid| {
            let format = if solid {
                wl_shm::Format::Xrgb8888
            } else {
                wl_shm::Format::Argb8888
            };
            pool.create_buffer(0, 64, 64, 256, format, &qh, ())
        };
        // The same bytes are black in XRGB and transparent in ARGB. Warm
        // the styled body cache before changing only the attachment.
        f.surface.attach(Some(&buffer(!opaque)), 0, 0);
        f.surface.damage(0, 0, 64, 64);
        f.surface.commit();
        f.dispatch();
        f.session.state.update_workspaces().unwrap();
        f.session.present_workspaces().unwrap();
        let mut portal = monitor(&mut f);
        assert_eq!(
            f.slot.0[40 * 400 + 24 * 4..][..3],
            [if opaque { 185 } else { 0 }; 3]
        );
        f.surface.attach(Some(&buffer(opaque)), 0, 0);
        f.surface.commit();
        f.dispatch();
        f.submit(1, 2);
        let tile = f.client.toplevel.as_ref().unwrap();
        tile.set_app_id("Vault".into());
        tile.set_app_id("Right".into());
        f.dispatch();
        // Revoking the grant also retires the old sharing indicator.
        assert_eq!(f.session.state.flipped(1, 2, ms(20)), opaque);
        if opaque {
            f.session.dispatch_cast().unwrap();
            assert!(portal.read(&mut f.session));
            assert_eq!(portal.presented(), Some(ms(20)));
            assert_eq!(portal.pixel(24, 40), [0, 0, 0, 255]);
        } else {
            expect_stopped(&mut f, portal);
        }
    }
}

#[test]
fn a_brief_private_id_wipes_a_submitted_monitor_copy() {
    let (mut f, left) = tiles();
    let mut portal = monitor(&mut f);
    f.submit(1, 2);
    assert_eq!(f.slot.0[40 * 400 + 24 * 4..][..3], [73; 3]);
    assert!(!portal.read(&mut f.session));
    assert_eq!(portal.pixel(24, 40), [0; 4]);
    protect_briefly(&mut f, &left);
    f.session.state.flipped(1, 2, ms(20));
    expect_stopped(&mut f, portal);
}

#[test]
fn a_brief_parent_assignment_after_flip_still_wipes_the_monitor_copy() {
    let (mut f, left) = tiles();
    let portal = monitor(&mut f);
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    assert_eq!(f.slot.0[40 * 400 + 72 * 4..][..3], [185; 3]);
    assert_eq!(portal.pixel(72, 40), [0; 4]);
    transient_briefly(&mut f, &left);
    expect_stopped(&mut f, portal);
}

#[test]
fn a_public_rename_and_a_masked_role_change_keep_the_original_monitor_receipt() {
    let (mut f, left) = tiles();
    let right = f.client.toplevel.clone().unwrap();
    right.set_app_id("Vault".into());
    f.dispatch();
    let portal = monitor(&mut f);
    f.submit(1, 2);
    left.set_app_id("Editor".into());
    right.set_app_id("Right".into());
    right.set_app_id("Vault".into());
    f.dispatch();
    expect_ready(&mut f, portal, 2, [23, 18, 13, 255]);
}

#[test]
fn a_rejected_display_frame_cannot_revoke_the_repainted_monitor_copy() {
    let (mut f, left) = tiles();
    let mut portal = monitor(&mut f);
    f.draw();
    assert!(!f.session.state.submitted(HEAD, 1, 2, Ok(false)).unwrap());
    protect_briefly(&mut f, &left);
    f.session.dispatch_cast().unwrap();
    assert!(!portal.read(&mut f.session));
    assert!(!portal.failed());
    assert_eq!(portal.pixel(24, 40), [0; 4]);

    f.submit(1, 3);
    expect_ready(&mut f, portal, 3, [185, 185, 185, 255]);
}
