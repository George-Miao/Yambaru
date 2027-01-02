use super::*;
use crate::control::{ColorKey, Content, Transfer};
use crate::geometry::{Scale, Size};
use crate::{Desktop, Placement, SavedOutput, Subscription};

const WAIT: Duration = Duration::from_millis(20);
const START: Duration = Duration::from_millis(5);

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width, height).unwrap(),
    }
}

fn pair() -> (Desktop, Control, View, View, Surface) {
    let mut desktop = Desktop::new(42);
    let first = desktop.connect(SavedOutput::new("a", None)).unwrap();
    let second = desktop.connect(SavedOutput::new("b", None)).unwrap();
    let home = desktop.active(first).unwrap();
    let shared = desktop.active(second).unwrap();
    let window = desktop.open(home).unwrap();
    desktop.share(window, "docs").unwrap();
    desktop
        .subscribe(shared, "docs", Subscription::Saved)
        .unwrap();
    let view = |output, workspace, slot, clip, scale, color| View {
        target: Target {
            placement: Placement { window, workspace },
            output,
        },
        slot,
        clip,
        scale: Scale::new(scale).unwrap(),
        color: ColorKey(color),
        content: Content::Provisional,
        tab: None,
    };
    let slot = rect(10, 20, 400, 200);
    let mut a = view(first, home, slot, slot, 120, 1);
    let mut b = view(
        second,
        shared,
        rect(-30, 10, 300, 300),
        rect(0, 10, 220, 300),
        180,
        2,
    );
    let mut control = Control::default();
    control.reconcile(&desktop, [a, b]);
    let mut surface = Surface::new(window, WAIT);
    let request = surface
        .sync(&control, u32::MAX - 1, START)
        .unwrap()
        .unwrap();
    assert_eq!(request.feedback.target, a.target);
    assert_eq!(control.owner(window), None);
    assert!(surface.plan(&control, a.target).is_none());
    surface.ack(window, request.serial).unwrap();
    let geometry = rect(7, -3, 400, 200);
    surface.commit(window, 1, geometry).unwrap();
    for view in [&mut a, &mut b] {
        assert!(Fit::new(geometry, view.slot, view.clip).is_some());
        view.content = Content::Mapped;
    }
    control.reconcile(&desktop, [a, b]);
    assert_eq!(surface.sync(&control, u32::MAX, START), Ok(None));
    (desktop, control, a, b, surface)
}

fn flip(surface: &mut Surface, control: &Control, target: Target) -> Frame {
    let frame = surface.plan(control, target).unwrap();
    assert!(surface.submit(control, &frame));
    assert!(surface.present(frame));
    frame
}

#[test]
fn mixed_scale_input_and_popups_follow_confirmed_poses_only() {
    let (_, mut control, a, b, mut surface) = pair();
    let first = flip(&mut surface, &control, a.target);
    let previous = flip(&mut surface, &control, b.target);
    let head = rect(-20, -15, 270, 250);
    let slot = rect(61, 43, 200, 100);
    let moving = surface
        .plan_at(&control, b.target, slot, head, 20, Sizing::Contain)
        .unwrap();
    assert_eq!(
        moving.fit().scale() * f64::from(b.scale.units()) / 120.,
        0.75
    );
    assert!(surface.submit(&control, &moving));
    assert_eq!(surface.hit(&control, b.target, 161., 60.), None);
    assert_eq!(surface.displayed(b.target.output), Some(&previous));
    let failed = surface
        .plan_at(&control, b.target, b.slot, head, 20, Sizing::Contain)
        .unwrap();
    assert!(surface.submit(&control, &failed));
    assert!(surface.discard(failed));
    assert!(surface.present(moving));
    assert_eq!(surface.hit(&control, b.target, 61.5, 43.5), None);
    assert_eq!(
        surface.hit(&control, b.target, 161., 60.),
        Some(Hit::Preview)
    );
    assert_eq!(surface.hit(&control, b.target, 250., 93.), None);
    assert_eq!(
        surface.hit(&control, b.target, 249.999, 93.),
        Some(Hit::Preview)
    );
    assert_eq!(surface.displayed(a.target.output), Some(&first));
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    let feedback = surface.sync(&control, u32::MAX, START).unwrap().unwrap();
    assert_eq!(feedback.feedback.size, b.slot.size);
    assert_eq!(feedback.feedback.scale.units(), 180);
    assert_eq!(
        surface.hit(&control, b.target, 161.125, 93.25),
        Some(Hit::Owner { x: 207.25, y: 97.5 })
    );
    assert_eq!(
        surface.popup(&control, Point { x: -28, y: -40 }),
        Some((b.target, 47., 23.))
    );
    let queued = surface
        .plan_at(
            &control,
            b.target,
            rect(10, 15, 200, 100),
            head,
            12,
            Sizing::Contain,
        )
        .unwrap();
    assert!(surface.submit(&control, &queued));
    let final_frame = flip(&mut surface, &control, b.target);
    assert!(!surface.present(queued));
    assert_eq!(surface.displayed(b.target.output), Some(&final_frame));
    assert_eq!(surface.hit(&control, b.target, 161., 60.), None);
    assert_eq!(surface.sync(&control, 0, START), Ok(None));
}

#[test]
fn translated_receipt_moves_the_stationary_crop_and_input_together() {
    let (_, control, view, _, mut surface) = pair();
    let area = rect(-640, 10, 640, 480);
    let by = Translation {
        area,
        scale: Scale::new(204).unwrap(),
        size: Size::new(1088, 816).unwrap(),
        pixels: Point { x: 0, y: 257 },
    };
    let pose = Fit::new(
        rect(7, -3, 400, 200),
        rect(-600, 10, 400, 200),
        rect(-600, 27, 400, 183),
    )
    .unwrap();
    let frame = surface
        .plan_with(&control, view.target, |_, _| Some(pose.translated(by)))
        .unwrap();
    assert!(surface.submit(&control, &frame));
    let y = |pixel: f64| 10. + pixel / 1.7;
    assert_eq!(surface.hit(&control, view.target, -500., y(286.5)), None);
    assert!(surface.present(frame));
    assert_eq!(surface.hit(&control, view.target, -500., y(285.5)), None);
    let Some(Hit::Owner { x, y: local }) = surface.hit(&control, view.target, -500., y(286.5))
    else {
        panic!("first visible row missed");
    };
    assert_eq!(x, 107.);
    assert!((local - (29.5 / 1.7 - 3.)).abs() < 1e-10);
    let bounds = frame.fit().damage(area, by.scale, Some(0)).unwrap();
    assert_eq!((bounds.top, bounds.bottom), (285, 597));
    let reversed = frame.fit().translated(Translation {
        pixels: Point { x: 0, y: -257 },
        ..by
    });
    assert_eq!(reversed.untranslated(), pose);
    assert_eq!(reversed.clip()[1], 10.);
    assert!((reversed.clip()[3] - y(83.)).abs() < 1e-10);
}

#[test]
fn transferred_controller_requires_its_own_successful_receipt() {
    let (desktop, mut control, a, b, mut surface) = pair();
    flip(&mut surface, &control, a.target);
    let preview = surface.plan(&control, b.target).unwrap();
    assert!(surface.submit(&control, &preview));
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    assert!(surface.present(preview));
    let owner = surface.plan(&control, b.target).unwrap();
    assert!(surface.submit(&control, &owner));
    assert!(surface.discard(owner));
    for target in [a.target, b.target] {
        assert_eq!(
            surface.displayed_role(&desktop, &control, target),
            Some(Role::Preview)
        );
    }
    flip(&mut surface, &control, b.target);
    assert_eq!(
        surface.displayed_role(&desktop, &control, b.target),
        Some(Role::Owner)
    );
}

#[test]
fn clipped_parent_retains_independent_menu_coordinates_and_a_real_cull_ticket() {
    let (desktop, control, a, _, mut surface) = pair();
    let head = rect(-400, 0, 400, 200);
    let slot = rect(10, 0, 200, 100);
    let parent = surface
        .plan_at(&control, a.target, slot, head, 24, Sizing::Contain)
        .unwrap();
    assert!(surface.submit(&control, &parent));
    assert!(surface.present(parent));
    let fit = parent.fit();
    assert_eq!(fit.bounds(), [10., 0., 210., 100.]);
    assert_eq!(fit.clip(), [10., 0., 10., 0.]);
    assert_eq!(surface.displayed_role(&desktop, &control, a.target), None);
    assert_eq!(fit.damage(head, a.scale, Some(0)), None);
    assert_eq!(
        surface.popup(&control, Point { x: -60, y: 30 }),
        Some((a.target, -20., 15.))
    );
    assert_eq!(fit.unmap(-20., 15.), (-53., 27.));
    assert_eq!(surface.hit(&control, a.target, 110., 50.), None);
    assert_eq!(surface.hit(&control, a.target, -20., 15.), None);
    assert!(Fit::rounded(parent.commit().geometry, slot, head, 24).is_none());
    let next = surface
        .plan_at(&control, a.target, slot, head, 24, Sizing::Contain)
        .unwrap();
    let cull = surface.submit_culled(&control, &next).unwrap();
    assert_eq!(surface.displayed(a.target.output), Some(&parent));
    assert!(surface.present(cull));
    assert!(surface.displayed(a.target.output).is_none());
}

#[test]
fn rejoining_an_identical_target_does_not_restore_old_pose_authority() {
    let (mut desktop, mut control, a, b, mut surface) = pair();
    let window = b.target.placement.window;
    flip(&mut surface, &control, b.target);
    let unsent = surface
        .plan_at(&control, b.target, a.slot, a.clip, 9, Sizing::Contain)
        .unwrap();
    desktop.unshare(window, "docs").unwrap();
    desktop.share(window, "docs").unwrap();
    assert_eq!(surface.displayed_role(&desktop, &control, b.target), None);
    control.reconcile(&desktop, [a, b]);
    assert_eq!(control.view(b.target), Some(b));
    assert_eq!(surface.hit(&control, b.target, 100., 100.), None);
    assert!(!surface.submit(&control, &unsent));
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    assert_eq!(surface.popup(&control, Point { x: -10, y: 3 }), None);
    flip(&mut surface, &control, b.target);
    assert!(matches!(
        surface.hit(&control, b.target, 100., 100.),
        Some(Hit::Owner { .. })
    ));
}

#[test]
fn fullscreen_commit_fills_the_moving_slot_only_on_presentation() {
    let (desktop, mut control, mut a, b, mut surface) = pair();
    let window = a.target.placement.window;
    let head = rect(-300, 120, 640, 480);
    a.slot = head;
    a.clip = head;
    control.reconcile(&desktop, [a, b]);
    let request = surface.sync(&control, u32::MAX, START).unwrap().unwrap();
    surface.ack(window, request.serial).unwrap();
    let commit = surface.commit(window, 2, rect(7, -3, 640, 480)).unwrap();
    let slot = rect(-340, 120, 320, 480);
    let planned = surface
        .plan_at(&control, a.target, slot, head, 140, Sizing::Contain)
        .unwrap();
    assert_eq!(planned.fit().bounds(), [-340., 240., -20., 480.]);
    assert_eq!(planned.fit().radius(), 120.);
    let moving = surface
        .plan_at(
            &control,
            a.target,
            slot,
            head,
            140,
            Sizing::Stretch(slot.into()),
        )
        .unwrap();
    assert_eq!(moving.commit(), commit);
    let fit = moving.fit();
    assert_eq!(fit.bounds(), [-340., 120., -20., 600.]);
    assert_eq!(fit.clip(), [-300., 120., -20., 600.]);
    assert_eq!(fit.radius(), 140.);
    assert!(!fit.contains(-300., 121.));
    assert!(fit.contains(-300., 260.));
    assert!(!fit.contains(-20., 260.));
    assert!(!fit.contains(-180., 600.));
    assert_eq!(fit.map(327.5, 7.25), (-179.75, 130.25));
    assert_eq!(fit.unmap(-179.75, 130.25), (327.5, 7.25));
    assert_eq!(
        fit.damage(head, Scale::new(180).unwrap(), Some(0)),
        Some(PixelRect {
            left: 0,
            top: 0,
            right: 420,
            bottom: 720,
        })
    );
    assert!(surface.submit(&control, &moving));
    assert!(!surface.present(planned));
    assert_eq!(surface.hit(&control, a.target, -179.75, 130.25), None);
    assert!(surface.present(moving));
    assert_eq!(
        surface.hit(&control, a.target, -179.75, 130.25),
        Some(Hit::Owner { x: 327.5, y: 7.25 })
    );
    let settled = flip(&mut surface, &control, a.target);
    assert_eq!(settled.fit().bounds(), [-300., 120., 340., 600.]);
}

#[test]
fn return_commit_stretches_across_the_still_wide_slot() {
    let (desktop, mut control, mut a, b, mut surface) = pair();
    let window = a.target.placement.window;
    let head = rect(30, -50, 640, 480);
    a.slot = head;
    a.clip = head;
    control.reconcile(&desktop, [a, b]);
    let wide = surface.sync(&control, u32::MAX, START).unwrap().unwrap();
    surface.ack(window, wide.serial).unwrap();
    surface.commit(window, 2, rect(-7, 11, 640, 480)).unwrap();
    flip(&mut surface, &control, a.target);

    a.slot = rect(30, -50, 320, 480);
    a.clip = a.slot;
    control.reconcile(&desktop, [a, b]);
    let request = surface.sync(&control, 0, START).unwrap().unwrap();
    surface.ack(window, request.serial).unwrap();
    let delayed = surface.plan(&control, a.target).unwrap();
    assert_eq!(delayed.fit().bounds(), [30., 70., 350., 310.]);
    surface.commit(window, 3, rect(-7, 11, 320, 480)).unwrap();
    let slot = rect(50, -70, 480, 480);
    let moving = surface
        .plan_at(
            &control,
            a.target,
            slot,
            head,
            0,
            Sizing::Stretch(slot.into()),
        )
        .unwrap();
    let fit = moving.fit();
    assert_eq!(fit.bounds(), [50., -70., 530., 410.]);
    assert_eq!(fit.clip(), [50., -50., 530., 410.]);
    assert_eq!(fit.map(313., 491.), (530., 410.));
    assert_eq!(fit.unmap(50., -50.), (-7., 31.));
    assert!(surface.submit(&control, &moving));
    assert!(surface.present(moving));
    assert_eq!(
        surface.hit(&control, a.target, 51.5, -50.),
        Some(Hit::Owner { x: -6., y: 31. })
    );
    assert_eq!(surface.hit(&control, a.target, 530., 0.), None);
    assert_eq!(surface.hit(&control, a.target, 50., 410.), None);
    assert_eq!(
        surface.popup(&control, Point { x: 330, y: 30 }),
        Some((a.target, 545., -40.))
    );
}

#[test]
fn rounded_coverage_uses_unclipped_letterbox_edges_and_half_open_crop() {
    let viewport = rect(-95, -40, 180, 100);
    let fit = Fit::rounded(
        rect(4, 7, 200, 100),
        rect(-100, -100, 200, 200),
        viewport,
        30,
    )
    .unwrap();
    assert_eq!(fit.viewport(), viewport);
    assert_eq!(fit.bounds(), [-100., -50., 100., 50.]);
    assert_eq!(fit.clip(), [-95., -40., 85., 50.]);
    assert_eq!(fit.distance(-88., -44.), 0.);
    assert!(!fit.contains(-88., -44.));
    assert!(fit.contains(-95., -30.));
    assert!(!fit.contains(-95., -40.));
    assert!(!fit.contains(-95.01, -20.));
    assert!(!fit.contains(85., 0.));
    assert!(!fit.contains(0., 50.));
    assert!(fit.contains(0., 50_f64.next_down()));
    let circle = Fit::rounded(
        rect(0, 0, 60, 60),
        rect(-30, -30, 60, 60),
        viewport,
        u32::MAX,
    )
    .unwrap();
    assert_eq!(circle.radius(), 30.);
    assert_eq!(circle.distance(0., 0.), -30.);
    assert_eq!(circle.distance(-18., -24.), 0.);
    assert!(circle.contains(-18., -24.));
    assert!(!circle.contains(-18., -24.001));
    assert!(!circle.contains(f64::NAN, 0.));
}

#[test]
fn signed_damage_covers_both_poses_with_effect_support_and_unknown_fallback() {
    let head = rect(-300, 120, 301, 201);
    let scale = Scale::new(180).unwrap();
    let geometry = rect(0, 0, 6, 3);
    let before = Fit::rounded(geometry, rect(-299, 125, 101, 101), head, 4).unwrap();
    let after = Fit::rounded(geometry, rect(-80, 170, 101, 101), head, 4).unwrap();
    let pixels = |left, top, right, bottom| {
        Some(PixelRect {
            left,
            top,
            right,
            bottom,
        })
    };
    assert_eq!(before.damage(head, scale, Some(0)), pixels(1, 45, 153, 122));
    assert_eq!(before.damage(head, scale, Some(3)), pixels(0, 40, 158, 126));
    assert_eq!(
        after.damage(head, scale, Some(3)),
        pixels(325, 108, 452, 194)
    );
    assert_eq!(after.damage(head, scale, None), pixels(0, 0, 452, 302));
    assert_eq!(
        before.damage(head, scale, Some(u32::MAX)),
        pixels(0, 0, 452, 302)
    );
    let tiny = rect(0, 0, 1, 1);
    assert_eq!(before.damage(tiny, Scale::new(1).unwrap(), None), None);
    let far = rect(i32::MAX, i32::MIN, i32::MAX as u32, i32::MAX as u32);
    let huge = Fit::rounded(far, far, far, u32::MAX).unwrap();
    let scale = Scale::new(u32::MAX).unwrap();
    let extent = scale.edge(i64::from(i32::MAX));
    assert_eq!(
        huge.damage(far, scale, Some(u32::MAX)),
        pixels(0, 0, extent, extent)
    );
}

#[test]
fn live_and_passive_drag_proofs_use_the_drawn_slot_and_rounded_body() {
    use crate::control::Grab;
    use crate::drag::{Drag, Head, Hit, Kind, Sample, Tile};
    use crate::layout::Center;
    use crate::scene::{Client, Output, Scene};

    let mut scene = Scene::new(27);
    let output = scene
        .desktop_mut()
        .connect(SavedOutput::new("panel", None))
        .unwrap();
    let workspace = scene.desktop().active(output).unwrap();
    let window = scene.desktop_mut().open(workspace).unwrap();
    scene.desktop_mut().open(workspace).unwrap();
    scene.desktop_mut().open(workspace).unwrap();
    scene.layout_mut(workspace).unwrap().center = Center::Never;
    let head = Output {
        area: rect(0, 0, 600, 300),
        scale: Scale::new(180).unwrap(),
        color: ColorKey(0),
    };
    let geometry = rect(0, 0, 300, 300);
    let client = |_| Client {
        geometry: Some(geometry),
        ..Client::default()
    };
    scene.solve(|_| head, client).unwrap();
    let view = scene
        .views(output)
        .find(|view| view.target.placement.window == window)
        .unwrap();
    let mut surface = Surface::new(window, WAIT);
    let slot = rect(320, 50, 180, 180);
    let control = scene.control();
    surface.sync(control, 1, START).unwrap().unwrap();
    surface.ack(window, 1).unwrap();
    surface.commit(window, 1, geometry).unwrap();
    let frame = surface
        .plan_at(control, view.target, slot, head.area, 30, Sizing::Contain)
        .unwrap();
    let tile = Tile::new(&scene, view, &frame).unwrap();
    assert!(surface.submit(control, &frame));
    assert!(surface.present(frame));
    let stamp = Head::new(&scene, output, head).unwrap();
    let grab = scene
        .control_mut()
        .begin_grab(view.target, Grab::Drag)
        .unwrap();
    let press = Sample {
        head: &stamp,
        at: START,
        hit: Hit::Window(&tile),
        x: 322.,
        y: 52.,
    };
    assert!(Drag::begin(&scene, grab, Kind::Move, press).is_none());
    assert!(Drag::begin(&scene, grab, Kind::Move, Sample { x: 50., ..press }).is_none());
    let mut drag = Drag::begin(
        &scene,
        grab,
        Kind::Move,
        Sample {
            x: 410.,
            y: 140.,
            ..press
        },
    )
    .unwrap();
    let edge = Sample {
        hit: Hit::Background,
        x: 599.,
        y: 150.,
        ..press
    };
    let start = drag.update(&scene, edge).unwrap();
    assert_eq!(start.ghost, Some(rect(509, 60, 180, 180)));
    let later = Sample {
        at: START + Duration::from_millis(16),
        ..edge
    };
    let pan = drag.update(&scene, later).unwrap().pan.unwrap();
    let views = scene
        .preview(output, workspace, head, Some(pan.delta()), client)
        .unwrap()
        .unwrap();
    let next = views.into_iter().find(|v| v.slot.origin.x == 290).unwrap();
    let fit = Fit::rounded(geometry, next.slot, next.clip, 30).unwrap();
    let passive = Tile::preview(&scene, next, fit, pan).unwrap();
    let corner = Sample {
        x: 291.,
        y: 1.,
        hit: Hit::Window(&passive),
        ..later
    };
    assert!(!drag.update(&scene, corner).unwrap().valid);
    assert!(
        drag.update(&scene, Sample { y: 150., ..corner })
            .unwrap()
            .valid
    );
    scene.control_mut().end_grab(grab);
    assert!(drag.finish(&mut scene, corner).is_none());
}

#[test]
fn delayed_response_after_return_cannot_change_feedback_or_displayed_pixels() {
    let (_, mut control, a, b, mut surface) = pair();
    let window = a.target.placement.window;
    let first = flip(&mut surface, &control, a.target);
    flip(&mut surface, &control, b.target);
    assert_eq!(
        surface.hit(&control, b.target, 120., 160.),
        Some(Hit::Preview)
    );
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    let to_b = surface.sync(&control, u32::MAX, START).unwrap().unwrap();
    assert_eq!(to_b.feedback.target, b.target);
    assert_eq!(to_b.feedback.size, b.slot.size);
    assert_eq!(to_b.feedback.scale.units(), 180);
    assert_eq!(to_b.feedback.color, b.color);
    surface.ack(window, to_b.serial).unwrap();
    assert_eq!(
        surface.barrier(START + WAIT - Duration::from_nanos(1)),
        Some(to_b.deadline)
    );
    assert_eq!(surface.barrier(START + WAIT), None);
    assert_eq!(surface.barrier(START), None);
    let fitted = flip(&mut surface, &control, b.target);
    assert_eq!(fitted.commit(), first.commit());
    assert_eq!(
        surface.hit(&control, a.target, 210., 120.),
        Some(Hit::Preview)
    );
    assert_eq!(
        surface.hit(&control, b.target, 120.1875, 160.375),
        Some(Hit::Owner { x: 207.25, y: 97.5 })
    );
    assert_eq!(
        surface.popup(&control, Point { x: 12, y: 8 }),
        Some((b.target, -21., 91.))
    );

    assert_eq!(control.keyboard(a.target), Transfer::Applied);
    let to_a = surface.sync(&control, 0, START + WAIT).unwrap().unwrap();
    assert_eq!(to_a.feedback.target, a.target);
    assert_eq!(to_a.feedback.scale.units(), 120);
    assert_eq!(to_a.feedback.color, a.color);
    let late = surface.commit(window, 2, rect(13, 9, 300, 300)).unwrap();
    assert_eq!(late.serial, to_b.serial);
    assert_eq!(surface.requested(), Some(to_a));
    let next = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &next));
    assert_eq!(surface.displayed(a.target.output), Some(&first));
    assert_eq!(
        surface.hit(&control, a.target, 20., 120.),
        Some(Hit::Owner { x: 17., y: 97. })
    );
    assert!(surface.present(next));
    assert_eq!(surface.hit(&control, a.target, 20., 120.), None);
    assert_eq!(
        surface.hit(&control, a.target, 210., 120.),
        Some(Hit::Owner { x: 163., y: 159. })
    );
    assert_eq!(
        surface.popup(&control, Point { x: 30, y: 15 }),
        Some((a.target, 130., 30.))
    );
    assert_eq!(surface.displayed(b.target.output), Some(&fitted));
    surface.ack(window, 0).unwrap();
    let actual = surface.commit(window, 3, rect(-8, 5, 380, 190)).unwrap();
    assert_eq!(actual.serial, 0);
    assert_eq!(surface.displayed(a.target.output).unwrap().commit(), late);
    assert_eq!(flip(&mut surface, &control, a.target).commit(), actual);
}

#[test]
fn acknowledgments_consume_in_send_order_and_only_the_last_applies() {
    let (_, mut control, a, b, _) = pair();
    let window = a.target.placement.window;
    let stale = WindowId::new(window.epoch(), window.slot(), window.generation() + 1);
    let mut surface = Surface::new(window, WAIT);
    let geometry = rect(7, -3, 400, 200);
    let initial = surface
        .sync(&control, u32::MAX - 1, START)
        .unwrap()
        .unwrap();
    assert_eq!(surface.commit(window, 1, geometry), Err(Error::MissingAck));
    assert!(surface.plan(&control, a.target).is_none());
    assert_eq!(surface.ack(stale, initial.serial), Err(Error::WrongWindow));
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    let to_b = surface
        .sync(&control, u32::MAX, START + START)
        .unwrap()
        .unwrap();
    assert_eq!(to_b.deadline, initial.deadline);
    assert_eq!(control.keyboard(a.target), Transfer::Applied);
    for serial in [u32::MAX - 1, u32::MAX, i32::MAX as u32] {
        assert_eq!(
            surface.sync(&control, serial, START + START),
            Err(Error::InvalidSerial)
        );
    }
    let to_a = surface.sync(&control, 0, START + START).unwrap().unwrap();
    assert_eq!(surface.ack(window, 1), Err(Error::InvalidSerial));
    surface.ack(window, to_b.serial).unwrap();
    assert_eq!(
        surface.ack(window, initial.serial),
        Err(Error::InvalidSerial)
    );
    assert_eq!(surface.ack(window, to_b.serial), Err(Error::InvalidSerial));
    let late = surface.commit(window, 1, geometry).unwrap();
    assert_eq!(late.serial, to_b.serial);
    assert!(surface.barrier(START + START).is_some());
    surface.ack(window, to_a.serial).unwrap();
    assert!(surface.barrier(START + START).is_some());
    assert_eq!(surface.commit(stale, 2, geometry), Err(Error::WrongWindow));
    assert_eq!(surface.commit(window, 1, geometry), Err(Error::StaleCommit));
    assert_eq!(surface.committed(), Some(late));
    assert!(surface.barrier(START + START).is_some());
    assert_eq!(surface.commit(window, 2, geometry).unwrap().serial, 0);
    assert_eq!(surface.barrier(START + START), None);
    assert_eq!(surface.commit(window, 3, geometry).unwrap().serial, 0);
    assert_eq!(surface.sync(&control, 1, START), Err(Error::TimeReversed));
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    surface.sync(&control, 1, START + START).unwrap();
    surface.ack(window, 1).unwrap();
    assert_eq!(control.keyboard(a.target), Transfer::Applied);
    surface.sync(&control, 2, START + START).unwrap();
    surface.ack(window, 2).unwrap();
    assert_eq!(surface.commit(window, 4, geometry).unwrap().serial, 2);
}

#[test]
fn inverse_rejects_bars_and_half_open_clip_edges_without_rounding_pointer_motion() {
    let (_, mut control, _, b, mut surface) = pair();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    surface.sync(&control, u32::MAX, START).unwrap();
    let frame = surface.plan(&control, b.target).unwrap();
    assert!(surface.submit(&control, &frame));
    assert_eq!(surface.hit(&control, b.target, 120., 160.), None);
    assert!(surface.present(frame));
    for (x, y) in [
        (-0.01, 100.),
        (220., 100.),
        (5., 84.99),
        (5., 235.),
        (f64::NAN, 100.),
        (10., f64::INFINITY),
    ] {
        assert_eq!(surface.hit(&control, b.target, x, y), None);
    }
    assert_eq!(
        surface.hit(&control, b.target, 0., 85.),
        Some(Hit::Owner { x: 47., y: -3. })
    );
    let x = 42.001953125;
    let y = 111.00390625;
    let Some(Hit::Owner { x: sx, y: sy }) = surface.hit(&control, b.target, x, y) else {
        panic!("fractional pointer inside clipped content");
    };
    let (mapped_x, mapped_y) = frame.fit().map(sx, sy);
    assert!((mapped_x - x).abs() < 1e-12 && (mapped_y - y).abs() < 1e-12);
    assert!(Fit::new(frame.commit().geometry, b.slot, rect(0, 10, 220, 75)).is_none());
}

#[test]
fn scrolling_supersedes_unsent_work_not_actual_flips_or_other_outputs() {
    let (desktop, mut control, mut a, b, mut surface) = pair();
    let old = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &old));
    let other = surface.plan(&control, b.target).unwrap();
    let obsolete = surface.plan(&control, a.target).unwrap();
    a.slot.origin.x += 80;
    a.clip = a.slot;
    control.reconcile(&desktop, [a, b]);
    assert_eq!(surface.sync(&control, u32::MAX, START).unwrap(), None);
    assert!(!surface.submit(&control, &obsolete));
    let scrolled = surface.plan(&control, a.target).unwrap();
    assert!(surface.present(old));
    assert_eq!(
        surface.popup(&control, Point::default()),
        Some((a.target, 10., 20.))
    );
    assert!(surface.submit(&control, &other));
    assert!(surface.present(other));
    assert!(surface.submit(&control, &scrolled));
    assert!(!surface.submit(&control, &scrolled));
    assert!(surface.present(scrolled));
    assert_eq!(
        surface.popup(&control, Point::default()),
        Some((a.target, 90., 20.))
    );
    assert_eq!(surface.hit(&control, a.target, 20., 120.), None);
    let replaced = surface.plan(&control, a.target).unwrap();
    let pending = surface.plan(&control, a.target).unwrap();
    assert!(!surface.submit(&control, &replaced));
    assert!(!surface.present(replaced));
    assert!(surface.submit(&control, &pending));
    let w = a.target.placement.window;
    surface.commit(w, 2, rect(50, 50, 200, 200)).unwrap();
    let latest = flip(&mut surface, &control, a.target);
    assert!(!surface.present(pending));
    assert!(!surface.present(latest));
    assert_eq!(surface.hit(&control, a.target, 100., 80.), None);
    assert_eq!(surface.displayed(a.target.output), Some(&latest));
}

#[test]
fn commits_invalidate_unsent_plans_but_failure_never_publishes_a_later_fit() {
    let (_, control, a, b, mut surface) = pair();
    let old = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &old));
    let unsent = surface.plan(&control, b.target).unwrap();
    let window = a.target.placement.window;
    surface.commit(window, 2, rect(14, -9, 30, 30)).unwrap();
    assert!(!surface.submit(&control, &unsent));
    let newer = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &newer));
    assert!(surface.present(old));
    assert!(surface.discard(newer));
    assert!(!surface.present(newer));
    assert_eq!(
        surface.hit(&control, a.target, 10., 20.),
        Some(Hit::Owner { x: 7., y: -3. })
    );
    assert_eq!(surface.displayed(a.target.output), Some(&old));
}

#[test]
fn preview_changes_issue_nothing_and_backpressure_keeps_legal_serials() {
    let (desktop, mut control, mut a, mut b, _) = pair();
    let window = a.target.placement.window;
    let mut surface = Surface::new(window, WAIT);
    surface.sync(&control, 0, START).unwrap();
    b.color = ColorKey(8);
    b.scale = Scale::new(240).unwrap();
    b.slot.size = Size::new(500, 300).unwrap();
    control.reconcile(&desktop, [a, b]);
    assert_eq!(surface.sync(&control, 1, START), Ok(None));
    for serial in 1..MAX_CONFIGURES as u32 {
        a.color = ColorKey(u64::from(serial) + 1);
        control.reconcile(&desktop, [a, b]);
        let request = surface.sync(&control, serial, START).unwrap().unwrap();
        assert_eq!(request.feedback.color, a.color);
        assert_eq!(request.feedback.scale, a.scale);
    }
    let next = MAX_CONFIGURES as u32;
    let deadline = surface.barrier(START).unwrap();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    assert_eq!(
        surface.sync_with(&control, START, None, |_| panic!(
            "sent despite backpressure"
        )),
        Err(Error::Backpressure)
    );
    assert_eq!(surface.barrier(START), Some(deadline));
    assert_eq!(surface.requested(), None);
    assert_eq!(
        surface.configure_with(START, || panic!("activation bypassed backpressure")),
        Err(Error::Backpressure)
    );
    surface.ack(window, 0).unwrap();
    let latest = surface
        .sync_with(&control, START + START, None, |_| next)
        .unwrap()
        .unwrap();
    assert_eq!(latest.deadline, deadline);
    assert_eq!(latest.feedback.scale, b.scale);
    assert_eq!(latest.feedback.color, b.color);
    surface.ack(window, next).unwrap();
    assert_eq!(surface.ack(window, next - 1), Err(Error::InvalidSerial));
}

#[test]
fn backpressure_cannot_reinstate_a_withdrawn_owners_response() {
    let (desktop, mut control, mut a, b, mut surface) = pair();
    let window = a.target.placement.window;
    a.slot.size = Size::new(500, 200).unwrap();
    control.reconcile(&desktop, [a]);
    let resize = surface.sync(&control, 1, START).unwrap().unwrap();
    let full = MAX_CONFIGURES as u32;
    for serial in 2..=full {
        surface.configure_with(START, || serial).unwrap();
    }
    control.reconcile(&desktop, [b]);
    assert_eq!(
        surface.sync(&control, full + 1, START),
        Err(Error::Backpressure)
    );
    surface.ack(window, resize.serial).unwrap();
    surface.commit(window, 2, a.slot).unwrap();
    assert_eq!(surface.barrier(START), Some(resize.deadline));
    assert!(surface.awaiting_size(b.target));
    assert!(!surface.awaiting_size(a.target));
    control.reconcile(&desktop, []);
    surface.sync(&control, full + 1, START).unwrap();
    control.reconcile(&desktop, [a]);
    let next = surface.sync(&control, full + 1, START).unwrap().unwrap();
    assert_eq!(next.feedback.target, a.target);
    assert!(surface.barrier(START).is_some());
}

#[test]
fn same_size_expansion_changes_require_a_new_response() {
    let (_, control, a, _, mut surface) = pair();
    let window = a.target.placement.window;
    for (serial, expansion) in [
        (1, Some(Expansion::Maximized)),
        (2, Some(Expansion::Fullscreen)),
        (3, None),
    ] {
        let change = surface
            .sync_with(&control, START, expansion, |_| serial)
            .unwrap()
            .unwrap();
        assert_eq!(change.feedback.size, a.slot.size);
        surface.ack(window, serial).unwrap();
        assert!(surface.barrier(START).is_some());
        surface
            .commit(window, u64::from(serial) + 1, a.slot)
            .unwrap();
        assert_eq!(surface.barrier(START), None);
    }
}

#[test]
fn returning_to_a_committed_placement_does_not_request_another_frame() {
    let (desktop, mut control, mut a, _, mut surface) = pair();
    let original = surface.requested().unwrap();
    control.reconcile(&desktop, []);
    surface.sync(&control, 1, START).unwrap();
    assert_eq!(surface.requested(), None);
    assert_eq!(surface.barrier(START), None);

    a.slot.origin.x = -100;
    a.clip = rect(0, 20, 300, 200);
    control.reconcile(&desktop, [a]);
    assert_eq!(surface.sync(&control, 1, START), Ok(None));
    assert_eq!(surface.requested(), Some(original));
    assert!(!surface.awaiting_size(a.target));
    assert_eq!(surface.barrier(START), None);
    assert_eq!(flip(&mut surface, &control, a.target).commit().id, 1);
}

#[test]
fn revealing_changed_feedback_still_waits_for_the_client() {
    let (desktop, mut control, a, b, _) = pair();
    let mut resized = a;
    resized.slot.size = Size::new(500, 200).unwrap();
    for changed in [
        resized,
        View {
            scale: b.scale,
            ..a
        },
        View {
            color: b.color,
            ..a
        },
        View {
            target: b.target,
            ..a
        },
    ] {
        let mut surface = Surface::new(a.target.placement.window, WAIT);
        let window = a.target.placement.window;
        control.reconcile(&desktop, [a]);
        surface.sync(&control, 1, START).unwrap();
        surface.ack(window, 1).unwrap();
        surface.commit(window, 1, a.slot).unwrap();
        control.reconcile(&desktop, []);
        surface.sync(&control, 2, START).unwrap();
        control.reconcile(&desktop, [changed]);
        let request = surface.sync(&control, 2, START).unwrap().unwrap();
        assert_eq!(request.feedback.target, changed.target);
        assert!(surface.awaiting_size(changed.target));
        assert!(surface.barrier(START).is_some());
    }
}

#[test]
fn a_late_resize_response_cannot_settle_a_returning_placement() {
    for late_commit in [false, true] {
        let (desktop, mut control, mut a, _, mut surface) = pair();
        let window = a.target.placement.window;
        a.slot.size = Size::new(500, 200).unwrap();
        control.reconcile(&desktop, [a]);
        let resize = surface.sync(&control, 1, START).unwrap().unwrap();
        assert_eq!(surface.barrier(resize.deadline), None);
        control.reconcile(&desktop, []);
        surface.sync(&control, 2, resize.deadline).unwrap();
        assert!(!surface.awaiting_size(a.target));
        surface.ack(window, resize.serial).unwrap();
        if late_commit {
            surface.commit(window, 2, a.slot).unwrap();
        }
        control.reconcile(&desktop, [a]);
        let next = surface.sync(&control, 2, resize.deadline).unwrap().unwrap();
        assert_eq!(surface.barrier(resize.deadline), Some(next.deadline));
        surface.ack(window, next.serial).unwrap();
        surface.commit(window, 3, a.slot).unwrap();
        assert_eq!(surface.barrier(resize.deadline), None);
    }
}

#[test]
fn wire_send_requires_changed_owner_feedback_and_monotonic_time() {
    let (desktop, mut control, a, b, mut surface) = pair();
    let window = a.target.placement.window;
    assert_eq!(
        surface.sync_with(&control, START, None, |_| panic!("unchanged")),
        Ok(None)
    );
    control.reconcile(&desktop, []);
    assert_eq!(
        surface.sync_with(&control, START, None, |_| panic!("hidden")),
        Ok(None)
    );
    control.reconcile(&desktop, [a, b]);
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    assert_eq!(
        surface.sync_with(&control, Duration::ZERO, None, |_| panic!("clock reversed")),
        Err(Error::TimeReversed)
    );
    let request = surface
        .sync_with(&control, START, None, |feedback| {
            assert_eq!(feedback.target, b.target);
            assert_eq!(feedback.scale, b.scale);
            7
        })
        .unwrap()
        .unwrap();
    assert_eq!(request.serial, 7);
    assert_eq!(surface.ack(window, 6), Err(Error::InvalidSerial));
    surface.ack(window, 7).unwrap();
    assert_eq!(surface.commit(window, 2, b.slot).unwrap().serial, 7);
}

#[test]
fn activation_acks_cover_only_preceding_placements_and_never_latch_content() {
    let (_, mut control, a, b, mut surface) = pair();
    let window = a.target.placement.window;
    let old = surface.committed().unwrap();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    let placement = surface
        .sync_with(&control, START, None, |_| u32::MAX)
        .unwrap()
        .unwrap();
    let focus = surface.configure_with(START + START, || 0).unwrap();
    assert_eq!(surface.requested(), Some(placement));
    assert_eq!(surface.ack(window, 1), Err(Error::InvalidSerial));
    surface.ack(window, focus).unwrap();
    assert_eq!(
        surface.ack(window, placement.serial),
        Err(Error::InvalidSerial)
    );
    assert_eq!(surface.committed(), Some(old));
    assert!(surface.barrier(START + START).is_some());
    let next = surface.configure_with(START + START, || 1).unwrap();
    assert_eq!(surface.commit(window, 2, b.slot).unwrap().serial, focus);
    assert_eq!(surface.barrier(START + START), None);

    assert_eq!(control.keyboard(a.target), Transfer::Applied);
    let returned = surface
        .sync_with(&control, START + START, None, |_| 2)
        .unwrap()
        .unwrap();
    surface.ack(window, next).unwrap();
    assert_eq!(surface.commit(window, 3, b.slot).unwrap().serial, next);
    assert!(surface.barrier(START + START).is_some());
    surface.ack(window, returned.serial).unwrap();
    surface.commit(window, 4, a.slot).unwrap();
    assert_eq!(surface.barrier(START + START), None);
}

#[test]
fn promotion_keeps_the_dialogs_ack_history_but_not_old_placement_pixels() {
    let (_, control, a, ..) = pair();
    let window = a.target.placement.window;
    let mut dialog = Configures::default();
    let first = dialog.configure_with(START, || 11).unwrap();
    dialog.ack(first).unwrap();
    let buffer = dialog.commit(1, a.slot).unwrap();
    let second = dialog.configure_with(START, || 12).unwrap();
    dialog.ack(second).unwrap();
    let delayed = dialog.configure_with(START, || 14).unwrap();
    let mut surface = dialog.into_surface(window, WAIT);
    let owner = surface
        .sync_with(&control, START, None, |_| 15)
        .unwrap()
        .unwrap();
    assert_eq!(surface.committed(), Some(buffer));
    assert_eq!(surface.ack(window, 13), Err(Error::InvalidSerial));
    assert_eq!(surface.ack(window, second), Err(Error::InvalidSerial));
    surface.ack(window, delayed).unwrap();
    assert_eq!(surface.commit(window, 2, a.slot).unwrap().serial, delayed);
    assert!(surface.barrier(START).is_some());
    flip(&mut surface, &control, a.target);
    let pending = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &pending));
    let mut dialog = surface.into_configures();
    dialog.ack(owner.serial).unwrap();
    let new_buffer = dialog.commit(3, a.slot).unwrap();
    let fresh = WindowId::new(window.epoch(), window.slot(), window.generation() + 1);
    let mut promoted = dialog.into_surface(fresh, WAIT);
    assert_eq!(promoted.committed(), Some(new_buffer));
    assert_eq!(promoted.requested(), None);
    assert_eq!(promoted.displayed(a.target.output), None);
    assert!(!promoted.present(pending));
    assert_eq!(promoted.ack(window, delayed), Err(Error::WrongWindow));
    assert_eq!(promoted.ack(fresh, delayed), Err(Error::InvalidSerial));
    assert_eq!(promoted.commit(fresh, 3, a.slot), Err(Error::StaleCommit));
}

#[test]
fn desynchronized_child_reprojects_without_latching_a_parent_ack() {
    let (_, mut control, a, b, mut surface) = pair();
    let window = a.target.placement.window;
    let stale = WindowId::new(window.epoch(), window.slot(), window.generation() + 1);
    let displayed = flip(&mut surface, &control, b.target);
    let old = displayed.commit();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    let request = surface
        .sync_with(&control, START, None, |_| u32::MAX)
        .unwrap()
        .unwrap();
    surface.ack(window, request.serial).unwrap();
    let pending = surface.plan(&control, b.target).unwrap();
    assert!(surface.submit(&control, &pending));
    let unsent = surface.plan(&control, b.target).unwrap();
    let geometry = rect(-10, -30, 400, 400);
    assert_eq!(
        surface.update_geometry(stale, geometry),
        Err(Error::WrongWindow)
    );
    let changed = surface.update_geometry(window, geometry).unwrap().unwrap();
    assert_eq!(changed, Commit { geometry, ..old });
    assert!(surface.barrier(START).is_some());
    assert_eq!(surface.displayed(b.target.output), Some(&displayed));
    assert!(surface.present(pending));
    assert_eq!(surface.hit(&control, b.target, 120., 50.), None);
    surface.update_geometry(window, old.geometry).unwrap();
    assert!(!surface.submit(&control, &unsent));
    surface.update_geometry(window, geometry).unwrap();
    flip(&mut surface, &control, b.target);
    assert_eq!(
        surface.hit(&control, b.target, 120., 160.),
        Some(Hit::Owner { x: 190., y: 170. })
    );
    assert_eq!(
        surface.commit(window, 2, geometry).unwrap().serial,
        request.serial
    );
    assert_eq!(surface.barrier(START), None);
}

#[test]
fn popup_and_grab_coordinates_extend_outside_the_parent_without_admitting_hits() {
    let (_, mut control, _, b, mut surface) = pair();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    surface.sync(&control, u32::MAX, START).unwrap();
    let fit = flip(&mut surface, &control, b.target).fit();
    let (target, x, y) = surface.popup(&control, Point { x: -21, y: -7 }).unwrap();
    assert_eq!(target, b.target);
    assert_eq!(fit.unmap(x, y), (-14., -10.));
    assert_eq!(surface.hit(&control, target, x, y), None);

    // The right and bottom edges remain exclusive for hits, but a pointer
    // already grabbed by this surface can continue past either edge.
    let [_, _, right, bottom] = fit.clip();
    assert_eq!(fit.unmap(right, bottom), (7. + 1000. / 3., 197.));
    assert_eq!(fit.unmap(270., bottom), (407., 197.));
    assert_eq!(fit.unmap(270.1875, bottom + 0.375), (407.25, 197.5));
    assert_eq!(surface.hit(&control, target, right, 160.), None);
    assert_eq!(surface.hit(&control, target, 120., bottom), None);
    let (x, y) = (right.next_down(), bottom.next_down());
    let (local_x, local_y) = fit.unmap(x, y);
    assert!(local_x < 407. && local_y < 197.);
    assert_eq!(
        surface.hit(&control, target, x, y),
        Some(Hit::Owner {
            x: local_x,
            y: local_y
        })
    );
}

#[test]
fn roundoff_at_distant_origins_cannot_address_the_exclusive_edge() {
    let (_, control, a, _, mut surface) = pair();
    let window = a.target.placement.window;
    let geometry = rect(i32::MAX, i32::MAX, 2, 1);
    surface.commit(window, 2, geometry).unwrap();
    flip(&mut surface, &control, a.target);
    let right = a.slot.right() as f64;
    let bottom = a.slot.bottom() as f64;
    let Some(Hit::Owner { x, y }) =
        surface.hit(&control, a.target, right.next_down(), bottom.next_down())
    else {
        panic!("point is inside the displayed slot");
    };
    assert!(x < geometry.right() as f64 && y < geometry.bottom() as f64);
    assert_eq!(surface.hit(&control, a.target, right, bottom), None);
}

#[test]
fn an_expired_deadline_is_not_inherited_even_when_unobserved() {
    for observe in [false, true] {
        let (_, mut control, a, b, mut surface) = pair();
        assert_eq!(control.keyboard(b.target), Transfer::Applied);
        let request = surface.sync(&control, u32::MAX, START).unwrap().unwrap();
        let now = request.deadline + Duration::from_millis(1);
        if observe {
            assert_eq!(surface.barrier(now), None);
        }
        assert_eq!(control.keyboard(a.target), Transfer::Applied);
        let replacement = surface.sync(&control, 0, now).unwrap().unwrap();
        assert_eq!(replacement.deadline, now + WAIT);
        assert_eq!(surface.barrier(now), Some(replacement.deadline));
        assert_eq!(surface.barrier(now + WAIT), None);
    }
}

#[test]
fn culled_draws_replace_pixels_only_on_confirmation_and_in_submission_order() {
    let (_, control, a, _, mut surface) = pair();
    let old = flip(&mut surface, &control, a.target);
    let earlier = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &earlier));
    let plan = surface.plan(&control, a.target).unwrap();
    let culled = surface.submit_culled(&control, &plan).unwrap();
    assert!(!surface.submit(&control, &plan));
    assert!(!surface.present(plan));
    assert_eq!(surface.displayed(a.target.output), Some(&old));
    assert!(surface.present(earlier));
    assert!(surface.discard(culled));
    assert!(!surface.present(culled));
    assert_eq!(surface.displayed(a.target.output), Some(&earlier));

    let plan = surface.plan(&control, a.target).unwrap();
    let culled = surface.submit_culled(&control, &plan).unwrap();
    let newer = flip(&mut surface, &control, a.target);
    assert!(!surface.present(culled));
    assert_eq!(surface.displayed(a.target.output), Some(&newer));

    let late = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit(&control, &late));
    let plan = surface.plan(&control, a.target).unwrap();
    let culled = surface.submit_culled(&control, &plan).unwrap();
    assert!(surface.present(culled));
    assert!(!surface.present(late));
    assert_eq!(surface.displayed(a.target.output), None);
    assert_eq!(surface.hit(&control, a.target, 20., 20.), None);
    assert_eq!(control.owner(a.target.placement.window), Some(a.target));
    assert!(surface.sync(&control, u32::MAX, START).unwrap().is_none());
    flip(&mut surface, &control, a.target);
    assert!(surface.hit(&control, a.target, 20., 20.).is_some());
}

#[test]
fn culled_draws_require_the_current_plan_content_and_role() {
    let (_, mut control, a, b, mut surface) = pair();
    let old = flip(&mut surface, &control, a.target);
    let stale = surface.plan(&control, a.target).unwrap();
    let plan = surface.plan(&control, a.target).unwrap();
    assert!(surface.submit_culled(&control, &stale).is_none());
    surface
        .commit(a.target.placement.window, 2, a.slot)
        .unwrap();
    assert!(surface.submit_culled(&control, &plan).is_none());
    let plan = surface.plan(&control, a.target).unwrap();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    assert!(surface.submit_culled(&control, &plan).is_none());
    assert_eq!(surface.displayed(a.target.output), Some(&old));
    surface.retire(a.target.output);
    assert!(surface.submit_culled(&control, &plan).is_none());
}

#[test]
fn omission_keeps_real_flips_until_a_confirmed_exclusion() {
    let (desktop, mut control, a, b, mut surface) = pair();
    let output = b.target.output;
    let first = flip(&mut surface, &control, b.target);
    assert!(surface.submit_exclusion(&control, output).is_none());
    let incoming = surface.plan(&control, b.target).unwrap();
    assert!(surface.submit(&control, &incoming));
    let unsent = surface.plan(&control, b.target).unwrap();

    // Only the bars now intersect the viewport. No input or new visible
    // plans, but hardware has not yet switched to a scene without the window.
    assert!(Fit::new(first.commit().geometry, b.slot, rect(0, 10, 220, 75)).is_none());
    control.reconcile(&desktop, [a]);
    surface.sync(&control, u32::MAX, START).unwrap();
    assert!(!surface.submit(&control, &unsent));
    assert!(surface.plan(&control, b.target).is_none());
    assert_eq!(surface.hit(&control, b.target, 120., 160.), None);
    assert_eq!(surface.displayed(output), Some(&first));
    let removal = surface.submit_exclusion(&control, output).unwrap();
    assert!(surface.present(incoming));
    assert_eq!(surface.displayed(output), Some(&incoming));
    assert!(surface.discard(removal));
    assert_eq!(surface.displayed(output), Some(&incoming));
    let confirmed = surface.submit_exclusion(&control, output).unwrap();
    assert!(surface.present(confirmed));
    assert_eq!(surface.displayed(output), None);
    assert!(!surface.present(incoming));

    control.reconcile(&desktop, [a, b]);
    surface.sync(&control, u32::MAX, START).unwrap();
    assert_eq!(surface.hit(&control, b.target, 120., 160.), None);
    flip(&mut surface, &control, b.target);
    control.reconcile(&desktop, [a]);
    surface.sync(&control, u32::MAX, START).unwrap();
    let obsolete = surface.submit_exclusion(&control, output).unwrap();
    control.reconcile(&desktop, [a, b]);
    surface.sync(&control, u32::MAX, START).unwrap();
    let latest = flip(&mut surface, &control, b.target);
    assert!(!surface.present(obsolete));
    assert_eq!(surface.displayed(output), Some(&latest));
    assert_eq!(
        surface.hit(&control, b.target, 120., 160.),
        Some(Hit::Preview)
    );
}

#[test]
fn fitted_edges_agree_with_half_open_hits_at_a_negative_half_pixel_tie() {
    let (desktop, mut control, a, mut b, mut surface) = pair();
    b.slot = rect(-11, -20, 76, 77);
    b.clip = b.slot;
    let geometry = rect(-17, -23, 64, 66);
    control.reconcile(&desktop, [a, b]);
    surface.sync(&control, u32::MAX, START).unwrap();
    surface
        .commit(a.target.placement.window, 2, geometry)
        .unwrap();
    let fit = flip(&mut surface, &control, b.target).fit();
    let (left, top) = fit.map(-17., -23.);
    let (right, bottom) = fit.map(47., 43.);
    assert_eq!([left, top, right, bottom], fit.clip());
    let pixel = (left * f64::from(b.scale.units()) / 120. + 0.5).floor();
    assert_eq!(pixel, -15.);
    assert_eq!(
        surface.hit(&control, b.target, left, top),
        Some(Hit::Preview)
    );
    assert_eq!(surface.hit(&control, b.target, right, top), None);
    assert_eq!(surface.hit(&control, b.target, left, bottom), None);
}

#[test]
fn widened_slots_preserve_flush_inclusive_and_exclusive_edges() {
    let (desktop, mut control, a, mut b, mut surface) = pair();
    let geometry = rect(-17, -23, 4_194_305, 4_194_305);
    surface
        .commit(a.target.placement.window, 2, geometry)
        .unwrap();
    for (x, y) in [(i32::MAX, -20), (i32::MIN, i32::MAX), (i32::MAX, i32::MIN)] {
        b.slot = rect(x, y, 101, 101);
        b.clip = b.slot;
        control.reconcile(&desktop, [a, b]);
        surface.sync(&control, u32::MAX, START).unwrap();
        let fit = flip(&mut surface, &control, b.target).fit();
        let (left, top) = (f64::from(x), f64::from(y));
        let (right, bottom) = (b.slot.right() as f64, b.slot.bottom() as f64);
        assert_eq!(fit.clip(), [left, top, right, bottom]);
        assert_eq!(fit.map(-17., -23.), (left, top));
        assert_eq!(
            fit.map(geometry.right() as f64, geometry.bottom() as f64),
            (right, bottom)
        );
        assert_eq!(
            surface.hit(&control, b.target, left, top),
            Some(Hit::Preview)
        );
        assert_eq!(surface.hit(&control, b.target, right, top), None);
        assert_eq!(surface.hit(&control, b.target, left, bottom), None);
    }
}

#[test]
fn extreme_letterbox_keeps_the_center_of_subpixel_content_addressable() {
    let (desktop, mut control, mut a, b, mut surface) = pair();
    a.slot = rect(0, -1_000_000_000, 1, 2_000_000_000);
    a.clip = a.slot;
    let width = i32::MAX as u32;
    control.reconcile(&desktop, [a, b]);
    surface.sync(&control, u32::MAX, START).unwrap();
    surface
        .commit(a.target.placement.window, 2, rect(0, 0, width, 1))
        .unwrap();
    flip(&mut surface, &control, a.target);
    assert_eq!(
        surface.hit(&control, a.target, 0.5, 0.),
        Some(Hit::Owner {
            x: f64::from(width) / 2.,
            y: 0.5
        })
    );
}

#[test]
fn translated_popup_preserves_fractional_output_pixel_ties() {
    let (desktop, mut control, a, mut b, mut surface) = pair();
    assert_eq!(control.keyboard(b.target), Transfer::Applied);
    let raster = |x: f64| (x * f64::from(b.scale.units()) / 120. + 0.5).floor() as i64;
    for (serial, src, slot, offset, expected) in [
        (
            0,
            rect(-17, -23, 66, 66),
            rect(-11, -20, 66, 66),
            Point { x: 2, y: 0 },
            (-9, -20),
        ),
        (
            1,
            rect(23, 17, 66, 66),
            rect(20, 11, 66, 66),
            Point { x: -3, y: 68 },
            (17, 79),
        ),
        // Scale 7/6 with a 2/3-unit inset. Both axes land on 150% pixel ties.
        (
            2,
            rect(-17, 23, 64, 66),
            rect(-11, 6, 76, 77),
            Point { x: 8, y: 6 },
            (-1, 13),
        ),
        (
            3,
            rect(23, -17, 66, 64),
            rect(6, -11, 77, 76),
            Point { x: 6, y: 8 },
            (13, -1),
        ),
    ] {
        b.slot = slot;
        b.clip = rect(
            slot.origin.x + 1,
            slot.origin.y,
            slot.size.width() - 1,
            slot.size.height(),
        );
        control.reconcile(&desktop, [a, b]);
        surface.sync(&control, serial, START).unwrap();
        surface
            .commit(a.target.placement.window, u64::from(serial) + 2, src)
            .unwrap();
        flip(&mut surface, &control, b.target);
        let (target, x, y) = surface.popup(&control, offset).unwrap();
        assert_eq!(target, b.target);
        assert_eq!((x, y), (expected.0 as f64, expected.1 as f64));
        assert_eq!(
            (raster(x), raster(y)),
            (b.scale.edge(expected.0), b.scale.edge(expected.1))
        );
    }
}

#[test]
fn disconnected_output_cannot_reanimate_a_preview_or_accept_pre_replug_work() {
    let (mut desktop, mut control, a, mut b, mut surface) = pair();
    let lost = b.target;
    flip(&mut surface, &control, lost);
    let pending = surface.plan(&control, lost).unwrap();
    assert!(surface.submit(&control, &pending));
    desktop.disconnect(lost.output).unwrap();
    surface.retire(lost.output);
    control.reconcile(&desktop, [a]);
    surface.sync(&control, u32::MAX, START).unwrap();
    assert!(surface.displayed(lost.output).is_none());
    assert_eq!(surface.hit(&control, lost, 100., 100.), None);
    b.target.output = desktop.connect(SavedOutput::new("b", None)).unwrap();
    control.reconcile(&desktop, [a, b]);
    surface.sync(&control, u32::MAX, START).unwrap();
    let current = flip(&mut surface, &control, b.target);
    surface.retire(lost.output);
    assert!(!surface.present(pending));
    assert!(surface.plan(&control, lost).is_none());
    assert_eq!(surface.displayed(b.target.output), Some(&current));
    let late = surface.plan(&control, b.target).unwrap();
    assert!(surface.submit(&control, &late));
    control.reconcile(&desktop, []);
    surface.sync(&control, u32::MAX, START).unwrap();
    assert_eq!(surface.requested(), None);
    assert_eq!(surface.displayed(b.target.output), Some(&current));
    let excluded = surface.submit_exclusion(&control, b.target.output).unwrap();
    assert!(surface.present(excluded));
    assert!(surface.displayed(b.target.output).is_none());
    assert!(!surface.present(late));
    assert_eq!(surface.popup(&control, Point::default()), None);
}
