use super::{
    Fixture, GraphicsConfig, HEAD, Point, Portal, Rect, Size, TestInput, desktop, left_tile, ms,
};

const FLOAT: [(u32, u32); 4] = [(48, 40), (49, 40), (48, 41), (49, 41)];

fn display(f: &Fixture) -> [[u8; 3]; 4] {
    FLOAT.map(|(x, y)| {
        let offset = y as usize * 400 + x as usize * 4;
        f.slot.0[offset..offset + 3].try_into().unwrap()
    })
}

fn held_copy(cursor: bool, x: f64, y: f64) -> (Fixture, Portal) {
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
    left_tile(&mut f);
    let placement = f.session.state.focused_target().unwrap().placement;
    f.session
        .workspace_float(
            placement,
            Some(Rect {
                origin: Point { x: 48, y: 40 },
                size: Size::new(2, 2).unwrap(),
            }),
        )
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();

    // Present the indicator with the pointer clear of the fitted client.
    f.session.input(TestInput::Motion(24., 40., 1));
    let mut portal = Portal::new(&mut f.session);
    portal.start(&mut f.session, HEAD, cursor);
    portal.capture(&mut f.session);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    assert_eq!(display(&f), [[73; 3]; 4]);
    f.session.dispatch_cast().unwrap();

    f.session.input(TestInput::Motion(x, y, 2));
    f.submit(1, 2);
    assert!(!portal.read(&mut f.session));
    assert!(!portal.failed());
    assert_eq!(portal.pixel(49, 41), [0; 4]);
    (f, portal)
}

fn deliver(f: &mut Fixture, portal: &mut Portal) -> bool {
    let float = f.client.toplevel.as_ref().unwrap();
    float.set_app_id("Vault".into());
    float.set_app_id("Left".into());
    f.dispatch();
    f.session.state.flipped(1, 2, ms(20));
    f.session.dispatch_cast().unwrap();
    portal.read(&mut f.session)
}

#[test]
fn either_crosshair_stroke_can_hide_the_entire_float_from_a_monitor_copy() {
    for (x, y) in [(43., 40.), (48., 35.)] {
        let (mut f, mut portal) = held_copy(true, x, y);
        assert_eq!(display(&f), [[255; 3]; 4]);
        assert!(deliver(&mut f, &mut portal));
        assert!(!portal.failed());
        assert_eq!(portal.presented(), Some(ms(20)));
        for (x, y) in FLOAT {
            assert_eq!(portal.pixel(x, y), [255; 4]);
        }
    }
}

fn expect_revoked(f: &mut Fixture, portal: &mut Portal) {
    assert!(!deliver(f, portal));
    assert!(portal.failed());
    assert_eq!(portal.presented(), None);
    for (x, y) in FLOAT.into_iter().chain([(0, 0), (95, 63)]) {
        assert_eq!(portal.pixel(x, y), [0, 0, 0, 255]);
    }
}

#[test]
fn a_display_only_crosshair_does_not_hide_the_float_from_a_monitor_copy() {
    let (mut f, mut portal) = held_copy(false, 43., 40.);
    assert_eq!(display(&f), [[255; 3]; 4]);
    expect_revoked(&mut f, &mut portal);
}

#[test]
fn one_exposed_pixel_between_crosshair_strokes_revokes_the_monitor_copy() {
    let (mut f, mut portal) = held_copy(true, 47., 39.);
    // The horizontal stroke covers the top row, the vertical one the left
    // column.
    assert_eq!(display(&f), [[255; 3], [255; 3], [255; 3], [73; 3]]);
    expect_revoked(&mut f, &mut portal);
}
