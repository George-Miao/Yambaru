use std::io::{ErrorKind, Write};

use smithay::output::{Mode, Output};
use smithay::reexports::pixman::{FormatCode, Image};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1;
use yambaru_core::geometry::{Point, Rect, Scale, Size};

use super::{Fixture, HEAD, Session, TestInput, desktop};
use crate::keyboard::Profile;
use crate::session::render::VirtualOutput;
use crate::{GraphicsConfig, OutputConfig, OutputRotation};

fn policy(units: u32) -> GraphicsConfig {
    let mut config = GraphicsConfig::default();
    config.outputs.insert(
        "Panel".into(),
        OutputConfig {
            scale: Scale::new(units).unwrap(),
            ..Default::default()
        },
    );
    config
}

// Exercise the production Smithay map and workspace connection. Only the
// physical slot and its presentation clock come from the software fixture.
fn connect(session: &mut Session, id: usize, name: &str, size: (i32, i32)) -> Output {
    let state = &mut session.state;
    let mode = Mode {
        size: size.into(),
        refresh: 60_000,
    };
    let config = state
        .graphics
        .outputs
        .get(name)
        .cloned()
        .unwrap_or_default();
    let head = state
        .map_scanout(id, "software", name, mode, &config)
        .unwrap();
    let pixels = crate::session::render::upright_mode(&head).unwrap().size;
    let image = Image::new(
        FormatCode::X8R8G8B8,
        pixels.w as usize,
        pixels.h as usize,
        true,
    )
    .unwrap();
    session.outputs.push(VirtualOutput {
        id,
        head: head.clone(),
        image,
    });
    head
}

fn scaled() -> Fixture {
    panel(0)
}

pub(super) fn panel(rotation: u16) -> Fixture {
    panel_with_size(rotation, (95, 63))
}

fn panel_with_size(rotation: u16, size: (i32, i32)) -> Fixture {
    Fixture::with_session(|listener| {
        let mut session = Session::create(listener, "seat0", || {}).unwrap();
        session.state.enable_desktop().unwrap();
        session.state.pointer_inside = false;
        session.state.keyboard_active = false;
        let mut config = policy(180);
        config.outputs.get_mut("Panel").unwrap().rotation = OutputRotation::new(rotation).unwrap();
        for (name, units) in [("Wide", 150), ("Dense", 240)] {
            config.outputs.insert(
                name.into(),
                OutputConfig {
                    scale: OutputConfig::scale_120(units).unwrap(),
                    ..Default::default()
                },
            );
        }
        session.configure_graphics(config).unwrap();
        connect(&mut session, HEAD, "Panel", size);
        session
    })
}

#[test]
fn desktop_scale_validation_is_atomic_and_does_not_enable_legacy_scaling() {
    let mut ordinary = Fixture::new();
    let err = ordinary
        .session
        .configure_graphics(policy(180))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported);

    let mut f = scaled();
    for units in [119, 361] {
        let err = f.session.configure_graphics(policy(units)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }
    let dense = connect(&mut f.session, 1, "Dense", (128, 84));
    assert_eq!(
        f.session
            .state
            .space
            .output_geometry(&dense)
            .unwrap()
            .size
            .w,
        64
    );
}

#[test]
fn rotated_scanout_preserves_pointer_targets_screenshot_orientation_and_lock_coverage() {
    for angle in [90, 180, 270] {
        let mut f = panel(angle);
        let (w, h) = if angle == 180 { (95, 63) } else { (63, 95) };
        let head = f.session.outputs[0].head.clone();
        let bounds = f.session.state.space.output_geometry(&head).unwrap();
        assert_eq!(
            (bounds.size.w, bounds.size.h),
            if angle == 180 { (64, 42) } else { (42, 64) }
        );
        let right = connect(&mut f.session, 1, "Other", (80, 60));
        assert_eq!(right.current_location().x, bounds.size.w);
        f.session.input(TestInput::RemoveOutput(1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[12, 36, 211, 255].repeat(64 * 64)).unwrap();
        f.client.attach_buffer(&f.queue.handle(), &f.surface, &file);
        f.dispatch();
        let output = f.session.workspace_output(HEAD).unwrap();
        let target = f
            .session
            .workspace_scene()
            .unwrap()
            .views(output)
            .next()
            .unwrap()
            .target;
        let top = if angle == 180 { 14 } else { 36 };
        f.session
            .workspace_float(
                target.placement,
                Some(Rect {
                    origin: Point { x: 6, y: top },
                    size: Size::new(18, 20).unwrap(),
                }),
            )
            .unwrap();
        f.session.state.update_workspaces().unwrap();
        f.session.present_workspaces().unwrap();
        f.session.state.enter_scanout();
        f.session
            .install_keyboard(Profile::desktop().prepare().unwrap());
        f.draw();
        let y = top + 14;
        assert_eq!(
            f.session.state.workspace_target_at((12., y as f64).into()),
            Some(target)
        );
        assert_eq!(
            f.session.state.workspace_target_at((34., y as f64).into()),
            None
        );

        for (index, code) in [125, 42, 25, 25, 42, 125].into_iter().enumerate() {
            f.session
                .input(TestInput::Key(code, index < 3, index as u32 + 1));
        }
        let (receipt, image) = desktop::render_screenshot(&mut f, 1);
        assert_eq!((image.width, image.height), (w, h));
        let sy = (y * 3 / 2) as usize;
        let upright = (sy * w as usize + 18) * 4;
        assert_eq!(image.bgra[upright..upright + 3], [12, 36, 211]);
        let (x, y) = match angle {
            90 => (sy, 62 - 18),
            180 => (94 - 18, 62 - sy),
            270 => (94 - sy, 18),
            _ => unreachable!(),
        };
        let byte = y * 400 + x * 4;
        assert_eq!(f.slot.0[byte..byte + 3], [12, 36, 211]);
        assert!(f.session.finish_screenshot(receipt));

        assert!(f.session.request_lock());
        f.submit(1, 3);
        let (scanout, spare) = f.slot.0.split_at(63 * 400);
        for row in scanout.as_chunks::<400>().0 {
            assert!(
                row[..95 * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| px[..3] == [0; 3])
            );
            assert_eq!(row[95 * 4..], [0x5a; 20]);
        }
        assert_eq!(spare, [0x5a; 400]);
        assert!(!f.session.lock_covered());
        assert!(f.session.state.flipped(1, 3, super::ms(40)));
        assert!(f.session.lock_covered());
    }
}

#[test]
fn mixed_outputs_tile_at_ceil_edges_and_reuse_only_complete_gaps() {
    let mut f = scaled();
    let session = &mut f.session;
    let flat = connect(session, 1, "External", (80, 60));
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    session.state.enter_scanout();
    // 95 / 1.5 = 63 1/3. The fractional column still belongs to the panel.
    let panel = &session.outputs[0].head;
    assert_eq!(
        session.state.space.output_under((63.9, 12.)).next(),
        Some(panel)
    );
    assert_eq!(
        session.state.space.output_under((64., 12.)).next(),
        Some(&flat)
    );
    session.input(TestInput::Motion(20., 12., 1));
    session.input(TestInput::RemoveOutput(HEAD));
    assert_eq!(session.state.pointer.current_location().x, 64.);
    // A rounded-down width would overlap the surviving head by one column.
    let wide = connect(session, 2, "Wide", (81, 50));
    assert_eq!(wide.current_location().x, 144);
    let dense = connect(session, 3, "Dense", (128, 84));
    assert_eq!(dense.current_location().x, 0);
    assert_eq!(
        session.state.space.output_under((63.9, 12.)).next(),
        Some(&dense)
    );
    session.input(TestInput::RemoveOutput(3));
    let replug = connect(session, 4, "Panel", (95, 63));
    assert_eq!(replug.current_location().x, 0);
    assert_eq!(flat.current_location().x, 64);
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    session.input(TestInput::Motion(300., 20., 2));
    assert_eq!(
        session.state.pointer.current_location().x,
        209_f64.next_down()
    );
}

#[derive(Default)]
struct Client {
    manager: Option<WpFractionalScaleManagerV1>,
    preferred: Option<u32>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        client: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "wp_fractional_scale_manager_v1"
        {
            client.manager = Some(registry.bind(name, 1, qh, ()));
        }
    }
}

delegate_noop!(Client: ignore WpFractionalScaleManagerV1);

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            client.preferred = Some(scale);
        }
    }
}

#[test]
fn color_uses_the_upright_rounded_hotspot_not_the_scanout_address() {
    use std::task::Poll;

    use crate::Picked;

    let mut f = panel_with_size(90, (640, 480));
    let mut file = tempfile::tempfile().unwrap();
    let mut gradient = [0; 16384];
    for (n, pixel) in gradient.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *pixel = [3 * (n % 64) as u8, 3 * (n / 64) as u8, 220, 255];
    }
    file.write_all(&gradient).unwrap();
    f.client.attach_buffer(&f.queue.handle(), &f.surface, &file);
    f.dispatch();
    let s = &mut f.session;
    s.state.update_workspaces().unwrap();
    s.present_workspaces().unwrap();
    s.state.enter_scanout();
    s.install_keyboard(Profile::desktop().prepare().unwrap());
    s.input(TestInput::Motion(155., 209., 1));
    for (i, code) in [125, 42, 25, 25, 42, 125].into_iter().enumerate() {
        s.input(TestInput::Key(code, i < 3, i as u32 + 2));
    }
    s.state.paint_cast();
    s.present_workspaces().unwrap();
    s.state.paint_cast();
    let (receipt, shot) = s.take_screenshot().unwrap();
    assert!(s.finish_screenshot(receipt));
    assert_eq!((shot.width, shot.height), (480, 640));
    // A scaled SHM texel can cover a run of physical pixels. Aim half a
    // pixel before a real color change on both axes, so truncation cannot
    // accidentally agree with rounding on this particular layout.
    let pixels = shot.bgra.as_chunks::<4>().0;
    let index = (481..pixels.len())
        .find(|&i| {
            pixels[i][2] == 220
                && pixels[i - 1][2] == 220
                && pixels[i - 480][2] == 220
                && pixels[i][0] != pixels[i - 1][0]
                && pixels[i][1] != pixels[i - 480][1]
        })
        .expect("gradient has interior edges in both directions");
    let [b, g, r, _] = pixels[index];
    let x = ((index % 480) as f64 - 0.5) / 1.5;
    let y = ((index / 480) as f64 - 0.5) / 1.5;
    s.input(TestInput::Motion(x, y, 8));
    let target = s.state.workspace_target_at((x, y).into()).unwrap();
    assert!(s.begin_color_pick());
    s.present_workspaces().unwrap();
    s.input(TestInput::Button(0x110, true, 8));
    s.input(TestInput::Button(0x110, false, 9));
    s.state.paint_cast();
    s.present_workspaces().unwrap();
    s.state.paint_cast();
    s.present_workspaces().unwrap();
    s.input(TestInput::Key(28, true, 10));
    s.input(TestInput::Key(28, false, 11));
    assert_eq!(
        s.poll_pick(),
        Poll::Ready(Some(Picked::Color {
            target,
            rgb: [r, g, b]
        }))
    );
}

#[test]
fn picker_snaps_both_endpoints_and_clamps_at_the_last_physical_pixel() {
    let mut f = scaled();
    f.session.present_workspaces().unwrap();
    f.session.state.enter_scanout();
    f.session
        .install_keyboard(Profile::desktop().prepare().unwrap());
    f.session.input(TestInput::Motion(39., 31., 1));
    for (index, code) in [125, 25, 25, 125].into_iter().enumerate() {
        f.session
            .input(TestInput::Key(code, index < 2, 2 + index as u32));
    }
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, super::ms(10)));
    f.session.input(TestInput::Button(0x110, true, 6));
    f.session.input(TestInput::Motion(150., 150., 7));
    f.session.input(TestInput::Button(0x110, false, 8));
    // 95 x 63 physical, from (58.5,46.5) rounded to (59,47) through (94,62).
    let (receipt, image) = desktop::render_screenshot(&mut f, 2);
    assert_eq!((image.width, image.height), (36, 16));
    assert_eq!(image.bgra.len(), 36 * 16 * 4);
    assert!(f.session.finish_screenshot(receipt));
}

#[test]
fn xdg_feedback_input_and_scanout_share_one_fractional_projection() {
    let mut f = scaled();
    let mut queue = f.conn.new_event_queue();
    let mut client = Client::default();
    f.conn.display().get_registry(&queue.handle(), ());
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    client
        .manager
        .as_ref()
        .unwrap()
        .get_fractional_scale(&f.surface, &queue.handle(), ());
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    assert_eq!(client.preferred, Some(180));

    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[0x00, 0x00, 0xff, 0xff].repeat(64 * 64))
        .unwrap();
    f.client.attach_buffer(&f.queue.handle(), &f.surface, &file);
    f.dispatch();
    let output = f.session.workspace_output(HEAD).unwrap();
    let target = f
        .session
        .workspace_scene()
        .unwrap()
        .views(output)
        .next()
        .unwrap()
        .target;
    f.session
        .workspace_float(
            target.placement,
            Some(Rect {
                origin: Point { x: 8, y: 8 },
                size: Size::new(24, 24).unwrap(),
            }),
        )
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    f.draw();
    // The 8..32 logical window covers physical columns 12..48.
    // Physical x=39 is inside the red buffer; logical x=39 is outside.
    let state = &f.session.state;
    for y in [20, 28] {
        let offset = y * 3 / 2 * 400 + 39 * 4;
        assert_eq!(f.slot.0[offset..offset + 3], [0, 0, 255]);
        assert_eq!(
            state.workspace_target_at((26., y as f64).into()),
            Some(target)
        );
        assert_eq!(state.workspace_target_at((39., y as f64).into()), None);
    }

    f.session.state.enter_scanout();
    f.session
        .install_keyboard(Profile::desktop().prepare().unwrap());
    for (index, code) in [125, 29, 25, 25, 29, 125].into_iter().enumerate() {
        f.session
            .input(TestInput::Key(code, index < 3, index as u32 + 1));
    }
    let (receipt, image) = desktop::render_screenshot(&mut f, 1);
    assert_eq!((image.width, image.height), (36, 36));
    assert!(
        image
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 255, 255])
    );
    assert!(f.session.finish_screenshot(receipt));
}
