use std::io::Write;
use std::time::Instant;

use smithay::utils::Rectangle;
use wayland_client::protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_server::ListeningSocket;
use yambaru_core::control::{ColorKey, Content, Control, Target, View};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::presented::{Fit, Hit, Translation};
use yambaru_core::{Desktop, Placement, SavedOutput, Subscription};

use super::{Bounds, Location, Projection, draw};
use crate::session::tests::attach;
use crate::session::{Session, Target as Host};

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(w, h).unwrap(),
    }
}

pub(in crate::session) fn pair() -> (Control, Projection, Target) {
    let mut desktop = Desktop::new(3);
    let a = desktop.connect(SavedOutput::new("a", None)).unwrap();
    let b = desktop.connect(SavedOutput::new("b", None)).unwrap();
    let workspace = desktop.active(b).unwrap();
    let window = desktop.open(workspace).unwrap();
    desktop.share(window, "projected").unwrap();
    let other = desktop.active(a).unwrap();
    desktop
        .subscribe(other, "projected", Subscription::Saved)
        .unwrap();
    let view = View {
        target: Target {
            placement: Placement { window, workspace },
            output: b,
        },
        content: Content::Mapped,
        tab: None,
        slot: rect(635, 3, 72, 84),
        clip: rect(640, 3, 63, 84),
        scale: Scale::new(180).unwrap(),
        color: ColorKey(1),
    };
    let preview = View {
        target: Target {
            placement: Placement {
                window,
                workspace: other,
            },
            output: a,
        },
        slot: rect(0, 0, 320, 480),
        clip: rect(0, 0, 320, 480),
        scale: Scale::new(120).unwrap(),
        ..view
    };
    let mut control = Control::default();
    control.reconcile(&desktop, [view, preview]);
    let projection = Projection {
        fit: Fit::new(rect(8, 4, 48, 40), view.slot, view.clip).unwrap(),
        target: view.target,
        page: None,
        style: None,
        popup: false,
    };
    (control, projection, preview.target)
}

#[test]
fn delayed_tree_uses_presented_fit_but_current_ownership() {
    let (mut control, p, preview) = pair();
    let root = Bounds::from_size((64, 64).into());
    let child = Bounds::new((12, 11).into(), (5, 4).into());
    let location = (642.5, 27.).into();
    assert_eq!(
        p.hit(root, location, &control),
        Some(Hit::Owner { x: 13., y: 12. })
    );
    assert_eq!(
        p.hit(child, location, &control),
        Some(Hit::Owner { x: 1., y: 1. })
    );
    assert_eq!(p.hit(child, (648.5, 27.).into(), &control), None);
    assert_eq!(p.hit(root, (639.99, 29.).into(), &control), None);
    assert_eq!(p.hit(root, (688., 14.99).into(), &control), None);
    let beyond = (618.5, 24.).into();
    assert_eq!(p.local(child, beyond), Location::from((-15., -1.)));
    assert_eq!(p.global(child, (-15., -1.).into()), beyond);
    let popup = Projection { popup: true, ..p };
    let menu = Bounds::new((55, 3).into(), (8, 3).into());
    let overhang = (707., 15.).into();
    assert_eq!(p.hit(menu, overhang, &control), None);
    assert_eq!(
        popup.hit(menu, overhang, &control),
        Some(Hit::Owner { x: 1., y: 1. })
    );
    control.keyboard(preview);
    assert_eq!(p.hit(child, location, &control), Some(Hit::Preview));
    assert_eq!(popup.hit(menu, overhang, &control), None);
}

#[test]
fn adjacent_fractional_children_share_one_physical_edge() {
    let (control, p, _) = pair();
    let a = Bounds::new((12, 11).into(), (6, 4).into());
    let b = Bounds::new((18, 11).into(), (8, 4).into());
    let raster = |bounds| {
        p.raster(
            bounds,
            (640., 0.).into(),
            1.5,
            Rectangle::from_size((960, 720).into()),
            None,
        )
        .unwrap()
        .visible
    };
    let left = raster(a);
    let right = raster(b);
    assert_eq!(left.loc.x, 2);
    assert_eq!(left.loc.x + left.size.w, right.loc.x);
    assert_eq!(right.loc.x, 15);
    let point = (650., 25.5).into();
    assert_eq!(p.hit(a, point, &control), None);
    assert_eq!(p.hit(b, point, &control), Some(Hit::Owner { x: 0., y: 0. }));
}

#[test]
fn rounded_gate_applies_to_owner_and_preview_but_not_menu_or_grab() {
    let (mut control, mut p, preview) = pair();
    let slot = rect(650, 30, 64, 64);
    p.fit = Fit::rounded(rect(0, 0, 64, 64), slot, slot, 12).unwrap();
    let bounds = Bounds::from_size((64, 64).into());
    let corner = (651., 31.).into();
    assert_eq!(p.hit(bounds, corner, &control), None);
    let popup = Projection { popup: true, ..p };
    assert_eq!(
        popup.hit(bounds, corner, &control),
        Some(Hit::Owner { x: 1., y: 1. })
    );
    assert_eq!(
        p.local(bounds, (646., 31.).into()),
        Location::from((-4., 1.))
    );
    control.keyboard(preview);
    assert_eq!(p.hit(bounds, corner, &control), None);
    assert_eq!(
        p.hit(bounds, (662., 31.).into(), &control),
        Some(Hit::Preview)
    );
}

#[test]
fn grouped_workspace_clips_at_centers_without_resnapping_the_source_or_menu() {
    let (_, mut p, _) = pair();
    let owner = rect(640, 0, 16, 16);
    p.fit = Fit::new(rect(0, 0, 16, 16), owner, rect(641, 1, 4, 4)).unwrap();
    let bounds = Bounds::from_size((16, 16).into());
    let screen = Rectangle::from_size((960, 720).into());
    let raster = |p: Projection, outer| p.grouped(bounds, (640., 0.).into(), 1.5, screen, outer);
    let owner_pixels = raster(p, None).unwrap();
    assert_eq!(
        owner_pixels.visible,
        Rectangle::from_extremities((1, 1), (7, 7))
    );
    let outer = Fit::new(owner, owner, rect(643, 3, 4, 4)).unwrap();
    let nested = raster(p, Some(&outer)).unwrap();
    assert_eq!(nested.visible, Rectangle::from_extremities((4, 4), (7, 7)));
    assert_eq!(nested.full, owner_pixels.full);
    let hidden = Fit::new(owner, owner, rect(645, 5, 4, 4)).unwrap();
    assert!(raster(p, Some(&hidden)).is_none());
    let popup = Projection { popup: true, ..p };
    assert_eq!(
        raster(popup, None).unwrap().visible,
        Rectangle::from_size((24, 24).into())
    );
}

#[test]
fn fractional_pages_share_the_same_seam_for_bodies_popups_and_hits() {
    let (control, p, _) = pair();
    let area = rect(-394, 0, 394, 209);
    let origin = (-394., 0.).into();
    let screen = Rectangle::from_size((670, 356).into());
    let fit = Fit::new(rect(0, 0, 394, 209), area, area).unwrap();
    let bounds = Bounds::from_size((394, 209).into());
    let page = |x| Projection {
        fit: fit.translated(Translation {
            area,
            scale: Scale::new(204).unwrap(),
            size: Size::new(670, 355).unwrap(),
            pixels: Point { x, y: 0 },
        }),
        page: Some(area),
        ..p
    };
    for seam in [1, 51, 334, 335, 340, 621, 669] {
        let left = page(seam - 670);
        let right = page(seam);
        let first = left.grouped(bounds, origin, 1.7, screen, None).unwrap();
        let second = right.raster(bounds, origin, 1.7, screen, None).unwrap();
        assert_eq!(
            first.visible,
            Rectangle::from_extremities((0, 0), (seam, 355))
        );
        assert_eq!(
            second.visible,
            Rectangle::from_extremities((seam, 0), (670, 355))
        );
        assert_eq!(first.full.loc.x, f64::from(seam - 670));
        assert_eq!(second.full.loc.x, f64::from(seam));
        let popup = Projection {
            popup: true,
            ..right
        };
        let menu = Bounds::new((-8, 0).into(), (16, 8).into());
        let raster = popup.raster(menu, origin, 1.7, screen, None).unwrap();
        assert_eq!(raster.visible.loc.x, seam);
        assert_eq!(raster.full.loc.x, f64::from(seam - 14));
        let point = |dx: f64| (-394. + (f64::from(seam) + dx) / 1.7, 2.).into();
        assert!(
            matches!(left.hit(bounds, point(-0.1), &control), Some(Hit::Owner { x, .. }) if x == 394. - 1. / 256.)
        );
        assert_eq!(left.hit(bounds, point(0.), &control), None);
        assert!(left.local(bounds, point(-0.1)).x > 394.);
        for (tree, rect) in [(right, bounds), (popup, menu)] {
            assert_eq!(tree.hit(rect, point(-0.5), &control), None);
            assert!(matches!(
                tree.hit(rect, point(0.5), &control),
                Some(Hit::Owner { .. })
            ));
        }
    }
}

#[test]
fn popup_overhang_stops_at_the_page_seam_without_shifting_texels() {
    let (control, p, _) = pair();
    let slot = rect(648, 8, 4, 4);
    let page = rect(640, 9, 15, 471);
    let popup = Projection {
        fit: Fit::new(rect(0, 0, 4, 4), slot, page).unwrap(),
        page: Some(page),
        popup: true,
        ..p
    };
    let bounds = Bounds::new((-4, -4).into(), (16, 16).into());
    assert_eq!(
        popup.visible_bounds(bounds),
        ((644., 9.).into(), (655., 20.).into())
    );
    assert_eq!(
        popup.hit(bounds, (645., 9.).into(), &control),
        Some(Hit::Owner { x: 1., y: 5. })
    );
    assert_eq!(popup.hit(bounds, (645., 8.99).into(), &control), None);
    assert_eq!(popup.hit(bounds, (655., 10.).into(), &control), None);

    // At 150%, the top includes center 13.5 and the right excludes 22.5.
    let screen = Rectangle::from_size((960, 720).into());
    let origin = (640., 0.).into();
    for raster in [
        popup.raster(bounds, origin, 1.5, screen, None),
        popup.grouped(bounds, origin, 1.5, screen, None),
    ] {
        let raster = raster.unwrap();
        assert_eq!(
            raster.visible,
            Rectangle::from_extremities((6, 13), (22, 30))
        );
        assert_eq!(
            raster.full,
            Rectangle::from_extremities((6., 6.), (30., 30.))
        );
    }
}

#[test]
fn fractional_scene_preserves_the_linear_copy_not_the_backdrop_or_input() {
    use std::os::fd::AsFd;

    use yambaru_color::style::{Role, Style};
    use yambaru_core::geometry::PixelRect;

    use super::{Canvas, Scene, Visual};

    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(listener, Host::Headless, || {}).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&0x8080_8080u32.to_ne_bytes().repeat(64 * 64))
        .unwrap();
    let (conn, _queue, _client, surface) = attach(&mut session, &file);
    let (_viewport, shm, qh) = bind_viewporter(&mut session, &conn, &surface);
    let pool = shm.create_pool(file.as_fd(), 64 * 64 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();

    let (_, mut p, _) = pair();
    let viewport = rect(640, 0, 640, 480);
    let fit = |x| Fit::rounded(rect(0, 0, 64, 64), rect(x, 120, 64, 64), viewport, 12).unwrap();
    p.fit = fit(700);
    session.state.layers[0].projection = Some(p);
    let mut canvas = Canvas::default();
    let mut visual = Visual {
        target: p.target,
        fit: p.fit,
        style: Style::default(),
        role: Role::Active,
        opacity: 1.,
        snapshot: None,
    };
    let paint =
        |session: &mut Session, canvas: &mut Canvas, visual: &Visual, damage: &[PixelRect]| {
            let head = &mut session.outputs[1];
            canvas
                .draw(
                    &mut session.renderer,
                    &head.head,
                    &mut head.image,
                    &mut session.state.layers,
                    Scene {
                        visuals: std::slice::from_ref(visual),
                        damage,
                        backdrop: &mut [],
                        cast: None,
                        departing: &mut Default::default(),
                    },
                )
                .unwrap()
        };
    let rgb = |session: &Session, x: usize, y: usize| {
        let image = &session.outputs[1].image;
        assert!(x < image.width() && y < image.height());
        // SAFETY: The frame is complete and the checked point is in the
        // head's owned XRGB buffer.
        unsafe { *image.data().add(y * (image.stride() / 4) + x) & 0xffffff }
    };
    let mut live = paint(&mut session, &mut canvas, &visual, &[]);
    let background = rgb(&session, 40, 220);
    let red = |session: &Session, x| rgb(session, x, 220) >> 16;
    // 64 logical pixels occupy [90,186) on the second head. Two logical
    // pixels of inset stroke are three physical pixels here.
    assert_eq!(rgb(&session, 92, 220), 0x80b5ff);
    assert!((187..=189).contains(&red(&session, 93)));
    assert!(red(&session, 89) < red(&session, 80));
    assert!(red(&session, 80) < red(&session, 71));
    assert_eq!(rgb(&session, 71, 220), background);
    assert_ne!(rgb(&session, 90, 180), 0x80b5ff);
    assert_eq!(live.len(), 1);

    // Draw the same translucent SHM image as an independent native tree.
    // Behind the window it cannot tint the opaque ring. A second copy above
    // it must mix in light, and neither pass can dirty the retained base.
    {
        let visible = Rectangle::new((0, 180).into(), (96, 96).into());
        let raster = super::Raster {
            full: visible.to_f64(),
            visible,
        };
        let mut panels = [super::sample(
            &mut session.renderer,
            &session.state.layers[0].surface,
            raster,
        )
        .unwrap()];
        let head = &mut session.outputs[1];
        canvas
            .draw(
                &mut session.renderer,
                &head.head,
                &mut head.image,
                &mut session.state.layers,
                Scene {
                    visuals: std::slice::from_ref(&visual),
                    damage: &[],
                    backdrop: &mut panels,
                    cast: None,
                    departing: &mut Default::default(),
                },
            )
            .unwrap();
        assert!((187..=189).contains(&red(&session, 40)));
        assert_eq!(rgb(&session, 92, 220), 0x80b5ff);
        let head = &mut session.outputs[1];
        super::front(
            &mut session.renderer,
            &head.head,
            &mut head.image,
            &mut panels,
            true,
        )
        .unwrap();
        assert!((224..=226).contains(&red(&session, 40)));
    }
    paint(&mut session, &mut canvas, &visual, &[]);
    assert_eq!(rgb(&session, 40, 220), background);

    // The hard crop spans pixel centers 91.5 through 96.5. Its left edge
    // includes the ring, and the opposite edge excludes center 97.5.
    p.fit = Fit::rounded(
        rect(0, 0, 64, 64),
        rect(700, 120, 64, 64),
        rect(701, 120, 4, 64),
        12,
    )
    .unwrap();
    visual.fit = p.fit;
    session.state.layers[0].projection = Some(p);
    paint(
        &mut session,
        &mut canvas,
        &visual,
        &[PixelRect {
            left: 72,
            top: 162,
            right: 204,
            bottom: 294,
        }],
    );
    assert_eq!(rgb(&session, 90, 220), background);
    assert_eq!(rgb(&session, 91, 220), 0x80b5ff);
    assert!((187..=189).contains(&red(&session, 96)));
    assert_eq!(rgb(&session, 97, 220), background);
    visual.snapshot = Some(live.pop().unwrap().1);
    surface.destroy();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    session.state.layers.clear();
    visual.fit = fit(800);
    visual.opacity = 0.5;
    let damage = [
        PixelRect {
            left: 72,
            top: 162,
            right: 204,
            bottom: 294,
        },
        PixelRect {
            left: 222,
            top: 162,
            right: 354,
            bottom: 294,
        },
        // A second invalidation inside the translucent exit must not change
        // the opacity at (260, 220).
        PixelRect {
            left: 248,
            top: 208,
            right: 271,
            bottom: 231,
        },
    ];
    let snapshots = paint(&mut session, &mut canvas, &visual, &damage);
    assert!(snapshots.is_empty());
    assert!(session.state.layers.is_empty());
    assert_eq!(rgb(&session, 89, 220), background);
    assert_eq!(rgb(&session, 93, 220), background);
    assert!((137..=140).contains(&red(&session, 260)));
    visual.opacity = 0.;
    paint(&mut session, &mut canvas, &visual, &damage[1..]);
    for x in [239, 241, 260] {
        assert_eq!(rgb(&session, x, 220), background);
    }
}

#[derive(Default)]
pub(in crate::session) struct Viewporter(
    Option<wp_viewporter::WpViewporter>,
    Option<wl_shm::WlShm>,
);

impl Dispatch<wl_registry::WlRegistry, ()> for Viewporter {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wp_viewporter" => state.0 = Some(reg.bind(name, 1, qh, ())),
                "wl_shm" => state.1 = Some(reg.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

delegate_noop!(Viewporter: ignore wl_shm::WlShm);
delegate_noop!(Viewporter: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Viewporter: ignore wl_buffer::WlBuffer);
delegate_noop!(Viewporter: ignore wp_viewporter::WpViewporter);
delegate_noop!(Viewporter: ignore wp_viewport::WpViewport);

pub(in crate::session) fn bind_viewporter(
    session: &mut Session,
    conn: &Connection,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
) -> (
    wp_viewport::WpViewport,
    wl_shm::WlShm,
    QueueHandle<Viewporter>,
) {
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    queue.prepare_read().unwrap().read().unwrap();
    let mut globals = Viewporter::default();
    queue.dispatch_pending(&mut globals).unwrap();
    let viewport = globals.0.unwrap().get_viewport(surface, &qh, ());
    (viewport, globals.1.unwrap(), qh)
}

#[test]
fn clipped_surface_preserves_fractional_viewport_phase_on_second_head() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(listener, Host::Headless, || {}).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    let pixels: [_; 64 * 64] =
        std::array::from_fn(|i| (((i / 64) as u32) << 8 | (i % 64) as u32).to_ne_bytes());
    file.write_all(pixels.as_flattened()).unwrap();
    let (conn, _queue, _client, surface) = attach(&mut session, &file);
    let (viewport, shm, qh) = bind_viewporter(&mut session, &conn, &surface);
    viewport.set_source(4.75, 0., 18., 64.);
    viewport.set_destination(64, 64);
    surface.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    let (_, projection, _) = pair();
    let head = &mut session.outputs[1];
    let layers = &mut session.state.layers;
    layers[0].projection = Some(projection);
    draw(
        &mut session.renderer,
        &head.head,
        &mut head.image,
        layers,
        &mut [],
        None,
    )
    .unwrap();
    let pixel = |x: usize, y: usize| {
        assert!(x < head.image.width() && y < head.image.height());
        let offset = y * head.image.stride() / 4 + x;
        // SAFETY: Pixman finished the owned XRGB8888 target; the coordinates
        // above and the target stride place this read within the live image.
        unsafe { *head.image.data().add(offset) & 0xffffff }
    };
    // Whole projected surface is [-25,119), with 8 physical pixels per
    // source texel. Its leftmost visible pixel samples source x=7.9375.
    assert_eq!(pixel(0, 23) & 255, 7);
    assert_eq!(pixel(1, 23) & 255, 8);
    assert_eq!(pixel(94, 112) & 255, 19);
    let background = pixel(96, 115);
    assert_eq!(pixel(95, 80), background);
    assert_eq!(pixel(9, 22), background);
    assert_eq!(pixel(9, 113), background);
    assert_ne!(background, 19);
    layers[0].bounds.loc.x = 57;
    draw(
        &mut session.renderer,
        &head.head,
        &mut head.image,
        layers,
        &mut [],
        None,
    )
    .unwrap();
    assert!(layers.is_empty());

    // A source 2/256 pixels wide straddles one step. Expanding it to the
    // enclosing texels would require a 245760-pixel-wide virtual destination.
    viewport.set_source(31. + 255. / 256., 0., 2. / 256., 64.);
    surface.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    let layers = &mut session.state.layers;
    let head = &mut session.outputs[1];
    let slot = rect(640, 0, 640, 640);
    layers[0].projection = Some(Projection {
        fit: Fit::new(rect(0, 0, 64, 64), slot, slot).unwrap(),
        ..projection
    });
    draw(
        &mut session.renderer,
        &head.head,
        &mut head.image,
        layers,
        &mut [],
        None,
    )
    .unwrap();
    // SAFETY: The 960x720 XRGB8888 image has finished rendering. Both
    // samples are in its first row.
    unsafe {
        assert_eq!(*head.image.data().add(479) & 0xffffff, 31);
        assert_eq!(*head.image.data().add(480) & 0xffffff, 32);
    }

    // The original projected rectangle is [-7, 39) x [-4, 42). Expanding
    // to integer texels and then re-rounding destination edges incorrectly
    // advances the source row at (0,38) from 7 to 8.
    use wayland_client::protocol::wl_output::Transform as WlTransform;
    let slot = rect(635, -3, 31, 31);
    let clip = rect(640, 0, 25, 27);
    viewport.set_source(4.375, 3.125, 2.5, 5.25);
    for (mode, expected) in [
        (WlTransform::Normal, [4, 7]),
        (WlTransform::_90, [7, 59]),
        (WlTransform::_180, [59, 56]),
        (WlTransform::_270, [56, 4]),
        (WlTransform::Flipped, [59, 7]),
        (WlTransform::Flipped90, [7, 4]),
        (WlTransform::Flipped180, [4, 56]),
        (WlTransform::Flipped270, [56, 59]),
    ] {
        surface.set_buffer_transform(mode);
        surface.commit();
        conn.flush().unwrap();
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        let layers = &mut session.state.layers;
        let head = &mut session.outputs[1];
        layers[0].projection = Some(Projection {
            fit: Fit::new(rect(0, 0, 64, 64), slot, clip).unwrap(),
            ..projection
        });
        draw(
            &mut session.renderer,
            &head.head,
            &mut head.image,
            layers,
            &mut [],
            None,
        )
        .unwrap();
        // SAFETY: Pixman finished this image; row 38 is visible on this head.
        let value = unsafe { *head.image.data().add(38 * head.image.stride() / 4) };
        assert_eq!([value & 255, (value >> 8) & 255], expected, "{mode:?}");
    }

    // The visible clip crosses a single source texel boundary even when the
    // full projected surface is wider than Pixman's signed 16.16 range.
    surface.set_buffer_transform(WlTransform::Normal);
    viewport.set_source(5. - 1. / 256., 0., 1. + 2. / 256., 64.);
    surface.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    let head = &mut session.outputs[1];
    let layers = &mut session.state.layers;
    let slot = rect(640, 0, 40000, 40000);
    layers[0].projection = Some(Projection {
        fit: Fit::new(rect(0, 0, 64, 64), slot, rect(640, 0, 640, 480)).unwrap(),
        ..projection
    });
    draw(
        &mut session.renderer,
        &head.head,
        &mut head.image,
        layers,
        &mut [],
        None,
    )
    .unwrap();
    // SAFETY: Both coordinates are on the first row of this completed target.
    unsafe {
        assert_eq!(*head.image.data() & 255, 4);
        assert_eq!(*head.image.data().add(900) & 255, 5);
    }

    // Even cropping at zero, Pixman will not paint an image reaching its
    // signed limit. Suppress hit routing too, then recover on a valid attach.
    use std::os::fd::AsFd;
    let wide = tempfile::tempfile().unwrap();
    let limit = i32::from(i16::MAX);
    wide.set_len((limit * 4) as u64).unwrap();
    let pool = shm.create_pool(wide.as_fd(), limit * 4, &qh, ());
    viewport.set_source(0., 0., 2., 1.);
    for width in [limit, limit - 1] {
        let buffer = pool.create_buffer(0, width, 1, width * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        conn.flush().unwrap();
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        let layers = &mut session.state.layers;
        let head = &mut session.outputs[1];
        layers[0].projection = Some(projection);
        draw(
            &mut session.renderer,
            &head.head,
            &mut head.image,
            layers,
            &mut [],
            None,
        )
        .unwrap();
        assert_eq!(layers.is_empty(), width == limit);
        // SAFETY: As above, (1,23) lies within the completed output.
        let value = unsafe { *head.image.data().add(23 * head.image.stride() / 4 + 1) };
        assert_eq!(
            value & 0xffffff,
            if width == limit { background } else { 0 }
        );
    }
}

#[test]
fn alternating_fractional_phases_preserve_clipped_premultiplied_pixels() {
    use std::os::fd::AsFd;

    use wayland_client::protocol::wl_output::Transform as WlTransform;

    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(listener, Host::Headless, || {}).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    let pixels: [_; 64 * 64] = std::array::from_fn(|i| {
        (0x8000_0000 | (((i / 64) as u32) << 8) | (i % 64) as u32).to_ne_bytes()
    });
    file.write_all(pixels.as_flattened()).unwrap();
    let (conn, _queue, _client, surface) = attach(&mut session, &file);
    let (viewport, shm, qh) = bind_viewporter(&mut session, &conn, &surface);
    let pool = shm.create_pool(file.as_fd(), 64 * 64 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    viewport.set_destination(64, 48);
    // Just off half-step, the phase crosses a texel boundary part way
    // through the crop on both axes. Its 66 x 48 disjoint correction boxes
    // exceed the 84 + 60 visible-axis budget, including after quarter turns.
    let start = 0.25 - 1. / 256.;
    let w = 48. + 4. / 256.;
    let h = 36. + 4. / 256.;
    viewport.set_source(start, start, w, h);
    let (_, projection, _) = pair();
    let fit = Fit::new(
        rect(0, 0, 64, 48),
        rect(640, 0, 64, 48),
        rect(644, 4, 56, 40),
    )
    .unwrap();
    for mode in [
        WlTransform::Normal,
        WlTransform::_90,
        WlTransform::Flipped270,
    ] {
        surface.set_buffer_transform(mode);
        surface.commit();
        conn.flush().unwrap();
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        let head = &mut session.outputs[1];
        let layers = &mut session.state.layers;
        layers[0].projection = Some(Projection { fit, ..projection });
        draw(
            &mut session.renderer,
            &head.head,
            &mut head.image,
            layers,
            &mut [],
            None,
        )
        .unwrap();
        // SAFETY: All probed pixels are in the completed 960x720 output.
        let pixel = |x: usize, y: usize| unsafe {
            *head.image.data().add(y * head.image.stride() / 4 + x) & 0xffffff
        };
        let background = pixel(0, 0);
        let behind = (background & 0xfefefe) >> 1;
        for y in 5..67 {
            for x in 5..91 {
                if !(6..90).contains(&x) || !(6..66).contains(&y) {
                    assert_eq!(pixel(x, y), background);
                    continue;
                }
                let u = start + (x as f64 + 0.5) * w / 96.;
                let v = start + (y as f64 + 0.5) * h / 72.;
                let (col, row) = match mode {
                    WlTransform::Normal => (u, v),
                    WlTransform::_90 => (v, 64. - u),
                    WlTransform::Flipped270 => (64. - v, 64. - u),
                    _ => unreachable!(),
                };
                let expected = behind + ((row as u32) << 8) + col as u32;
                assert_eq!(pixel(x, y), expected, "{mode:?} at {x},{y}");
            }
        }
    }
}
