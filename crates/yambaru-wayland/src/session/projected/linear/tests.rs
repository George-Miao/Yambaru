use std::io::Write;
use std::os::fd::AsFd;

use smithay::reexports::pixman::{Box32, Operation};
use wayland_client::protocol::wl_shm;
use wayland_server::ListeningSocket;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::geometry::PixelRect;

use super::{Canvas, Pixels, Scene};
use crate::session::projected::tests::bind_viewporter;
use crate::session::projected::{Raster, sample};
use crate::session::tests::{attach, attach_window};
use crate::session::{Session, Target};

fn panel(x: i32) -> Raster {
    let visible = Pixels::new((x, 8).into(), (8, 8).into());
    Raster {
        full: visible.to_f64(),
        visible,
    }
}

fn pixel(session: &Session, x: usize) -> u32 {
    let image = &session.outputs[0].image;
    assert!(x < image.width() && 10 < image.height());
    // SAFETY: The frame has finished and the checked pixel lies on an
    // initialized row of the fixture's owned XRGB image.
    unsafe { *image.data().add(10 * (image.stride() / 4) + x) & 0xffffff }
}

fn repaint(
    session: &mut Session,
    canvas: &mut Canvas,
    stack: &[(&WlSurface, i32)],
    damage: &[PixelRect],
) -> usize {
    let mut backdrop: Vec<_> = stack
        .iter()
        .map(|&(surface, x)| sample(&mut session.renderer, surface, panel(x)).unwrap())
        .collect();
    let head = &mut session.outputs[0];
    let mut repaint = canvas
        .repaint(
            &mut session.renderer,
            &head.head,
            &head.image,
            &mut Vec::new(),
            Scene {
                visuals: &[],
                damage,
                backdrop: &mut backdrop,
                cast: None,
                departing: &mut Default::default(),
            },
        )
        .unwrap();
    let resolved = repaint.planes().map(|p| p.pixels.len()).sum();
    canvas.resolve(&mut head.image, repaint);
    assert!(backdrop.iter().all(Option::is_some));
    resolved
}

#[test]
fn a_flush_page_edge_does_not_blend_the_last_column_with_the_backdrop() {
    use std::rc::Rc;

    use yambaru_core::geometry::{Point, Rect, Scale, Size};
    use yambaru_core::presented::Translation;

    use super::{Fit, Plane, Role, Snapshot, Style, View, Visual};
    use crate::session::projected::tests::pair;

    let area = Rect {
        origin: Point::default(),
        size: Size::new(394, 209).unwrap(),
    };
    let fit = Fit::new(area, area, area).unwrap().translated(Translation {
        area,
        scale: Scale::new(204).unwrap(),
        size: Size::new(670, 355).unwrap(),
        pixels: Point { x: -330, y: 0 },
    });
    let view = View {
        origin: Default::default(),
        scale: 1.7,
    };
    let visual = Visual {
        target: pair().1.target,
        fit,
        role: Role::Active,
        style: Style {
            radius: 0,
            ring: 0,
            shadow: 0,
            ..Style::default()
        },
        opacity: 1.,
        snapshot: None,
    };
    let area = Pixels::new((339, 10).into(), (2, 1).into());
    let red = [1., 0., 0., 1.];
    let blue = [0., 0., 1., 1.];
    let body = Snapshot {
        body: Rc::new(Plane::new(area, red).unwrap()),
        bounds: view.bounds(fit),
    };
    let mut pixels = [blue; 2];
    let mut dst = Plane {
        area,
        pixels: &mut pixels[..],
    };
    view.paint(&mut dst, &visual, &body, [0., 0., 340., 355.]);
    assert_eq!(pixels, [red, blue]);
}

#[test]
fn stationary_backdrop_skips_linear_resolve_and_retires_only_its_footprint() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 64,
            height: 64,
        },
        || {},
    )
    .unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&0xff0000ff_u32.to_ne_bytes().repeat(64 * 64))
        .unwrap();
    let (conn, mut queue, mut client, window) = attach(&mut session, &file);
    let surface = session.state.layers[0].surface.clone();
    let mut canvas = Canvas::default();
    let mut backdrop = [sample(&mut session.renderer, &surface, panel(8)).unwrap()];
    let head = &mut session.outputs[0];
    canvas
        .draw(
            &mut session.renderer,
            &head.head,
            &mut head.image,
            &mut Vec::new(),
            Scene {
                visuals: &[],
                damage: &[],
                backdrop: &mut backdrop,
                cast: None,
                departing: &mut Default::default(),
            },
        )
        .unwrap();
    assert_eq!(pixel(&session, 10), 0x0000ff);
    let background = pixel(&session, 30);

    // A marker on the rotating target moved away. Restore from the packed
    // display base without another head-sized linear allocation or resolve.
    session.outputs[0]
        .image
        .fill_boxes(
            Operation::Src,
            0xffffffff_u32,
            &[Box32 {
                x1: 8,
                y1: 8,
                x2: 16,
                y2: 16,
            }],
        )
        .unwrap();
    let resolved = repaint(&mut session, &mut canvas, &[(&surface, 8)], &[]);
    assert_eq!(pixel(&session, 10), 0x0000ff);
    assert_eq!(resolved, 0, "unchanged backdrop forced a linear repaint");

    // An attach without wl_surface.damage does not advance Smithay's
    // damage counter. Its new translucent content must still be sampled.
    let (_viewport, shm, qh) = bind_viewporter(&mut session, &conn, &window);
    let mut red = tempfile::tempfile().unwrap();
    red.write_all(&0x80800000_u32.to_ne_bytes().repeat(64 * 64))
        .unwrap();
    let pool = shm.create_pool(red.as_fd(), 64 * 64 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
    window.attach(Some(&buffer), 0, 0);
    window.commit();
    conn.flush().unwrap();
    session.dispatch().unwrap();
    assert_eq!(
        repaint(&mut session, &mut canvas, &[(&surface, 8)], &[]),
        64
    );
    let translucent = pixel(&session, 10);
    assert_eq!(translucent >> 16, 188);

    let _second = attach_window(&mut session, &file, &conn, &mut queue, &mut client);
    let blue = session
        .state
        .layers
        .iter()
        .find(|l| l.surface != surface)
        .unwrap()
        .surface
        .clone();
    let stack = [(&surface, 8), (&blue, 12)];
    assert_eq!(repaint(&mut session, &mut canvas, &stack, &[]), 64);
    assert_eq!(pixel(&session, 14), 0xbc00bb);
    let sparse = [
        PixelRect {
            left: 12,
            top: 8,
            right: 15,
            bottom: 12,
        },
        PixelRect {
            left: 13,
            top: 8,
            right: 16,
            bottom: 12,
        },
    ];
    assert_eq!(repaint(&mut session, &mut canvas, &stack, &sparse), 16);
    assert_eq!(pixel(&session, 14), 0xbc00bb);
    let reversed = [(&blue, 12), (&surface, 8)];
    assert_eq!(repaint(&mut session, &mut canvas, &reversed, &[]), 32);
    assert_eq!(pixel(&session, 14), 0x0000ff);
    assert_eq!(pixel(&session, 10), translucent);

    // Moving the translucent panel clears the old position and reveals
    // the unchanged blue layer. Withdrawal restores precisely the two boxes.
    let moved = [(&blue, 12), (&surface, 32)];
    assert_eq!(repaint(&mut session, &mut canvas, &moved, &[]), 128);
    assert_eq!(pixel(&session, 10), background);
    assert_eq!(pixel(&session, 14), 0x0000ff);
    assert_eq!(pixel(&session, 34), translucent);
    assert_eq!(repaint(&mut session, &mut canvas, &[], &[]), 128);
    for x in [10, 14, 34] {
        assert_eq!(pixel(&session, x), background);
    }
    assert_eq!(repaint(&mut session, &mut canvas, &[], &[]), 0);
}
