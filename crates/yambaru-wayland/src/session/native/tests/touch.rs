use wayland_client::protocol::{wl_pointer, wl_touch};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use yambaru_core::geometry::{Point, Rect, Size};

use super::{Fixture, HEAD, density, ms};
use crate::native::{Event, Touch};

#[derive(Debug, PartialEq)]
enum Report {
    Down(f64, f64),
    Motion(f64, f64),
    Up,
    Frame,
    Cancel,
}

#[derive(Default)]
struct Log(Vec<(u32, Report)>);

impl Dispatch<wl_touch::WlTouch, u32> for Log {
    fn event(
        log: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        resource: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let report = match event {
            wl_touch::Event::Down { x, y, .. } => Report::Down(x, y),
            wl_touch::Event::Motion { x, y, .. } => Report::Motion(x, y),
            wl_touch::Event::Up { .. } => Report::Up,
            wl_touch::Event::Frame => Report::Frame,
            wl_touch::Event::Cancel => Report::Cancel,
            other => panic!("unexpected touch event {other:?}"),
        };
        log.0.push((*resource, report));
    }
}

fn bind(f: &mut Fixture, queue: &EventQueue<Log>, id: u32) {
    f.session.state.touch_capability(true);
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_touch(&queue.handle(), id);
    f.dispatch();
}

fn send(f: &mut Fixture, phase: Touch) {
    for phase in [phase, Touch::Frame] {
        f.session
            .state
            .native_event(Event::Touch { device: 3, phase });
    }
}

fn reports(f: &mut Fixture, queue: &mut EventQueue<Log>) -> Vec<(u32, Report)> {
    f.done();
    let mut log = Log::default();
    queue.dispatch_pending(&mut log).unwrap();
    log.0
}

#[test]
fn contacts_follow_only_presented_geometry_and_original_resources() {
    use Report::*;

    let mut f = Fixture::new();
    f.commit(1, 0);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(1)));
    let mut queue = f.conn.new_event_queue();
    bind(&mut f, &queue, 1);
    let position = (0.25, 0.5);
    send(
        &mut f,
        Touch::Down {
            slot: 0,
            position,
            time: 1,
        },
    );
    assert_eq!(
        reports(&mut f, &mut queue),
        [(1, Down(24., 32.)), (1, Frame)]
    );

    // A second binding has never seen this slot. A rejected flip cannot
    // change the original contact's surface-local coordinates either.
    bind(&mut f, &queue, 2);
    f.commit(2, 48);
    f.submit(1, 2);
    assert!(f.session.state.discard_scanout(1, 2));
    send(
        &mut f,
        Touch::Motion {
            slot: 0,
            position,
            time: 2,
        },
    );
    assert_eq!(
        reports(&mut f, &mut queue),
        [(1, Motion(24., 32.)), (1, Frame)]
    );
    f.submit(1, 3);
    assert!(f.session.state.flipped(1, 3, ms(3)));
    send(
        &mut f,
        Touch::Motion {
            slot: 0,
            position,
            time: 3,
        },
    );
    send(&mut f, Touch::Up { slot: 0, time: 4 });
    assert_eq!(
        reports(&mut f, &mut queue),
        [(1, Motion(-24., 32.)), (1, Frame), (1, Up), (1, Frame)]
    );
    // These v1 bindings cannot issue release. Never resurrect them on replug.
    f.session.state.touch_capability(false);
    bind(&mut f, &queue, 3);
    send(
        &mut f,
        Touch::Down {
            slot: 0,
            position: (0.75, 0.5),
            time: 5,
        },
    );
    send(&mut f, Touch::Cancel);
    assert_eq!(
        reports(&mut f, &mut queue),
        [(3, Down(24., 32.)), (3, Frame), (3, Cancel)]
    );
}

#[test]
fn the_last_fractional_cell_stays_inside_on_enter_but_not_during_a_grab() {
    use yambaru_core::geometry::Scale;
    use yambaru_core::presented::{Fit, Translation};

    use super::TestInput;

    #[derive(Default)]
    struct Pointer(Option<f64>);

    impl Dispatch<wl_pointer::WlPointer, ()> for Pointer {
        fn event(
            pointer: &mut Self,
            _: &wl_pointer::WlPointer,
            event: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Enter { surface_y, .. } = event {
                pointer.0 = Some(surface_y);
            }
        }
    }

    let mut f = density::panel(0);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    f.session.state.enter_scanout();
    let mut touch = f.conn.new_event_queue();
    let mut mouse = f.conn.new_event_queue();
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&mouse.handle(), ());
    bind(&mut f, &touch, 1);

    // A 34-row page covers 57.8 pixels, so the last 0.2 pixel belongs
    // to the client even though the inverse passes row 64.
    let state = &mut f.session.state;
    let output = state.heads[0].output.clone();
    let origin = (0, -640).into();
    output.change_current_state(
        None,
        None,
        Some(smithay::output::Scale::Fractional(1.7)),
        Some(origin),
    );
    state.space.map_output(&output, origin);
    let layer = &mut state.layers[0];
    let area = Rect {
        origin: Point { x: 0, y: -640 },
        size: Size::new(34, 34).unwrap(),
    };
    let source = Rect {
        origin: Point::default(),
        size: Size::new(64, 64).unwrap(),
    };
    let view = layer.projection.as_mut().unwrap();
    view.fit = Fit::new(source, area, area)
        .unwrap()
        .translated(Translation {
            area,
            scale: Scale::new(204).unwrap(),
            size: Size::new(58, 58).unwrap(),
            pixels: Point { x: 0, y: -24 },
        });
    view.page = Some(area);
    f.session.input(TestInput::Motion(55., -615., 1));
    f.session.input(TestInput::Motion(17., -620.0625, 2));
    // Keep x inside the same fixed-point cell, not on its rounding tie.
    let position = (28.901 / 95., 33.89375 / 63.);
    send(
        &mut f,
        Touch::Down {
            slot: 0,
            position,
            time: 3,
        },
    );
    let last = 64. - 1. / 256.;
    assert_eq!(
        reports(&mut f, &mut touch),
        [(1, Report::Down(32., last)), (1, Report::Frame)]
    );
    let mut pointer = Pointer::default();
    mouse.dispatch_pending(&mut pointer).unwrap();
    assert_eq!(pointer.0, Some(last));
    send(
        &mut f,
        Touch::Motion {
            slot: 0,
            position,
            time: 4,
        },
    );
    assert!(matches!(reports(&mut f, &mut touch).as_slice(),
        [(1, Report::Motion(_, y)), (1, Report::Frame)] if *y > 64.));
}

#[test]
fn panel_rotation_precedes_fractional_fit_and_lock_revokes_every_contact() {
    use Report::*;

    // The same point (30, 21) in the upright image maps to (20, 14) logical
    // and then (32, 16) in the 64x64 buffer fitted into the 24x24 float.
    for (angle, x, y) in [
        (0, 30., 21.),
        (90, 21., 33.),
        (180, 65., 42.),
        (270, 74., 30.),
    ] {
        let mut f = density::panel(angle);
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
        f.session.state.enter_scanout();
        let mut queue = f.conn.new_event_queue();
        bind(&mut f, &queue, 1);
        let position = (x / 95., y / 63.);
        send(
            &mut f,
            Touch::Down {
                slot: 0,
                position,
                time: 1,
            },
        );
        send(
            &mut f,
            Touch::Down {
                slot: 1,
                position,
                time: 2,
            },
        );
        assert_eq!(
            reports(&mut f, &mut queue),
            [
                (1, Down(32., 16.)),
                (1, Frame),
                (1, Down(32., 16.)),
                (1, Frame)
            ],
            "{angle}"
        );
        assert!(f.session.request_lock());
        send(&mut f, Touch::Up { slot: 0, time: 3 });
        send(
            &mut f,
            Touch::Down {
                slot: 2,
                position,
                time: 4,
            },
        );
        assert_eq!(reports(&mut f, &mut queue), [(1, Cancel)]);
    }
}
