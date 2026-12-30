use std::num::NonZeroU32;

use yambaru_core::WindowId;
use yambaru_core::drag::{Drag, Hit, Kind, Preview, Sample};
use yambaru_core::geometry::Size;
use yambaru_core::layout::{Center, ColumnEdit, Direction, Limits, Mode, Target, Width};
use yambaru_core::scene::{Client, Scene};

use super::{grab, present, rect, sample, setup, solve};

fn begin(scene: &mut Scene, window: WindowId, at: Sample<'_>) -> Drag {
    let id = grab(scene, window);
    Drag::begin(scene, id, Kind::Resize, at).unwrap()
}

#[test]
fn separate_grabs_on_one_physical_edge_toggle_and_restore_the_strip_preset() {
    for mode in [Mode::Scroll, Mode::Vertical] {
        let (mut scene, a, b, w) = setup();
        let layout = scene.layout_mut(a.space).unwrap();
        layout.set_mode(mode);
        layout.set_width(w, Width::Logical(NonZeroU32::new(217).unwrap()));
        solve(&mut scene, a, b);
        let initial = a.view(&scene, w).slot;
        for expected in [a.head.area, initial] {
            let view = a.view(&scene, w);
            let tile = present(&scene, view, view.slot);
            let head = a.stamp(&scene);
            let press = Sample {
                x: f64::from(view.slot.origin.x) + if mode == Mode::Scroll { 12. } else { 50. },
                y: view.slot.bottom() as f64 - if mode == Mode::Vertical { 12. } else { 50. },
                ..sample(&head, Hit::Window(&tile), 0., 0)
            };
            let first = begin(&mut scene, w, press);
            let edge = first.resize_edge(&scene, press).unwrap();
            let id = scene.control().grab().unwrap();
            let _ = first.finish(&mut scene, press);
            scene.control_mut().end_grab(id);
            solve(&mut scene, a, b);
            assert_eq!(a.view(&scene, w), view);

            let next = Sample {
                x: press.x - 1.,
                y: press.y + 1.,
                ..press
            };
            let second = begin(&mut scene, w, next);
            assert_eq!(second.resize_edge(&scene, next), Some(edge));
            let id = scene.control().grab().unwrap();
            assert!(second.finish_edge(&mut scene, next, edge, None));
            assert_eq!(scene.control().grab(), Some(id));
            scene.control_mut().end_grab(id);
            solve(&mut scene, a, b);
            assert_eq!(a.view(&scene, w).slot, expected);
        }
    }
}

#[test]
fn fixed_strip_resets_rows_without_dragging_or_focusing_the_pressed_member() {
    for mode in [Mode::Scroll, Mode::Vertical] {
        let (mut scene, a, b, w) = setup();
        let sibling = scene.desktop_mut().open(a.space).unwrap();
        let layout = scene.layout_mut(a.space).unwrap();
        layout.set_mode(mode);
        let (direction, min, max) = if mode == Mode::Scroll {
            (Direction::Down, (300, 1), (300, 300))
        } else {
            (Direction::Right, (1, 150), (600, 150))
        };
        assert!(layout.place(
            sibling,
            Target {
                window: w,
                direction
            }
        ));
        let limits = Limits::new(
            Size::new(min.0, min.1).unwrap(),
            Size::new(max.0, max.1).unwrap(),
        )
        .unwrap();
        let project = |scene: &mut Scene| {
            scene
                .solve(
                    |id| if id == a.id { a.head } else { b.head },
                    |id| Client {
                        geometry: Some(rect(0, 0, 300, 150)),
                        limits: if id == w {
                            limits
                        } else {
                            Client::default().limits
                        },
                    },
                )
                .unwrap();
        };
        project(&mut scene);
        let automatic = a.view(&scene, w).slot;
        let from = scene.control().lifetime(a.view(&scene, w).target).unwrap();
        assert!(scene.edit_column(from, ColumnEdit::CycleHeight, |_| true));
        scene.focus(a.placement(sibling)).unwrap();
        project(&mut scene);
        assert_ne!(a.view(&scene, w).slot, automatic);
        for _ in 0..2 {
            let view = a.view(&scene, w);
            let head = a.stamp(&scene);
            let tile = present(&scene, view, view.slot);
            let press = Sample {
                x: f64::from(view.slot.origin.x) + if mode == Mode::Vertical { 1. } else { 50. },
                y: f64::from(view.slot.origin.y) + if mode == Mode::Scroll { 1. } else { 50. },
                ..sample(&head, Hit::Window(&tile), 0., 0)
            };
            let mut first = begin(&mut scene, w, press);
            let edge = first.resize_edge(&scene, press).unwrap();
            let moved = Sample {
                x: press.x + 35.,
                y: press.y + 35.,
                ..press
            };
            assert_eq!(first.update(&scene, moved), Some(Preview::default()));
            assert_eq!(first.finish(&mut scene, moved), None);
            let id = scene.control().grab().unwrap();
            scene.control_mut().end_grab(id);

            let second = begin(&mut scene, w, press);
            assert!(second.finish_edge(&mut scene, press, edge, None));
            let id = scene.control().grab().unwrap();
            scene.control_mut().end_grab(id);
            project(&mut scene);
            assert_eq!(a.view(&scene, w).slot, automatic);
            assert_eq!(scene.desktop().focused(a.space), Some(sibling));
        }

        // A fixed row has no drag grip, but the rest of its column is
        // flexible. A double click still fits the column and restores it.
        for fit in [true, false] {
            let view = a.view(&scene, w);
            let head = a.stamp(&scene);
            let tile = present(&scene, view, view.slot);
            let press = Sample {
                x: f64::from(view.slot.origin.x) + if mode == Mode::Scroll { 1. } else { 50. },
                y: f64::from(view.slot.origin.y) + if mode == Mode::Vertical { 1. } else { 50. },
                ..sample(&head, Hit::Window(&tile), 0., 0)
            };
            let drag = begin(&mut scene, w, press);
            let edge = drag.resize_edge(&scene, press).unwrap();
            assert!(drag.finish_edge(&mut scene, press, edge, None));
            let id = scene.control().grab().unwrap();
            scene.control_mut().end_grab(id);
            project(&mut scene);
            let size = a.view(&scene, sibling).slot.size;
            let span = if mode == Mode::Scroll {
                size.width()
            } else {
                size.height()
            };
            let extent = if mode == Mode::Scroll { 600 } else { 300 };
            assert_eq!(span, if fit { extent } else { extent / 2 });
            assert_eq!(a.view(&scene, w).slot.size, automatic.size);
            assert_eq!(scene.desktop().focused(a.space), Some(sibling));
        }
    }
}

#[test]
fn fitting_a_panned_neighbor_nudges_only_a_fully_hidden_owner_back_into_view() {
    for (partial, width) in [(false, 300), (true, 300), (true, 100)] {
        let (mut scene, a, b, left) = setup();
        let owner = scene.desktop_mut().open(a.space).unwrap();
        if partial {
            scene.desktop_mut().open(a.space).unwrap();
        }
        scene.layout_mut(a.space).unwrap().center = Center::Never;
        let project = |scene: &mut Scene| {
            scene
                .solve(
                    |id| if id == a.id { a.head } else { b.head },
                    |id| Client {
                        geometry: Some(rect(4, -2, if id == owner { width } else { 300 }, 300)),
                        ..Client::default()
                    },
                )
                .unwrap();
        };
        scene.focus(a.placement(owner)).unwrap();
        project(&mut scene);
        // Even with no current overflow, panning switches to the manual
        // anchor. Widening the left column would push the owner offscreen.
        scene
            .layout_mut(a.space)
            .unwrap()
            .pan(if partial { 75 } else { 1 });
        project(&mut scene);
        let before = a.view(&scene, owner);
        let view = a.view(&scene, left);
        let head = a.stamp(&scene);
        let tile = present(&scene, view, view.slot);
        let press = sample(&head, Hit::Window(&tile), view.slot.right() as f64 - 2., 0);
        let drag = begin(&mut scene, left, press);
        let edge = drag.resize_edge(&scene, press).unwrap();
        assert!(drag.finish_edge(&mut scene, press, edge, Some(before.target)));
        let id = scene.control().grab().unwrap();
        scene.control_mut().end_grab(id);
        project(&mut scene);
        assert_eq!(a.view(&scene, left).slot.size.width(), 600);
        let after = a.view(&scene, owner);
        if partial && width == 300 {
            assert_eq!(after.slot.origin.x, before.slot.origin.x + 300);
            assert_eq!(after.clip.size.width(), 75);
        } else {
            // With width 100 the same 75 pixels are pure letterbox.
            assert_eq!(after.slot.right(), a.head.area.right());
            assert_eq!(after.clip, after.slot);
        }
        project(&mut scene);
        assert_eq!(a.view(&scene, owner), after);
        assert_eq!(scene.desktop().focused(a.space), Some(owner));
    }
}

#[test]
fn a_fit_that_hides_the_other_rows_content_across_the_strip_is_rejected() {
    let (mut scene, a, b, tile) = setup();
    let owner = scene.desktop_mut().open(a.space).unwrap();
    let layout = scene.layout_mut(a.space).unwrap();
    assert!(layout.place(
        owner,
        Target {
            window: tile,
            direction: Direction::Down
        }
    ));
    let geometry = rect(0, 0, 1350, 450);
    let project = |scene: &mut Scene, height| {
        let limits = |height| {
            Limits::new(
                Size::new(1, height).unwrap(),
                Size::new(1500, height).unwrap(),
            )
            .unwrap()
        };
        scene
            .solve(
                |id| if id == a.id { a.head } else { b.head },
                |id| Client {
                    geometry: Some(if id == owner {
                        geometry
                    } else {
                        rect(0, 0, 600, 450)
                    }),
                    limits: limits(if id == owner { height } else { 450 }),
                },
            )
            .unwrap();
    };
    scene.focus(a.placement(tile)).unwrap();
    project(&mut scene, 350);
    let lifetime = scene
        .control()
        .lifetime(a.view(&scene, tile).target)
        .unwrap();
    assert!(scene.edit_column(lifetime, ColumnEdit::ToggleFit, |_| true));
    scene.focus(a.placement(owner)).unwrap();
    project(&mut scene, 350);
    let before = a.view(&scene, owner);
    assert_eq!(before.slot.size.width(), 600);
    assert_eq!(before.clip.size.height(), 150);
    let view = a.view(&scene, tile);
    let head = a.stamp(&scene);
    let source = present(&scene, view, view.slot);
    let press = Sample {
        y: f64::from(view.clip.origin.y) + 50.,
        ..sample(
            &head,
            Hit::Window(&source),
            view.slot.right() as f64 - 2.,
            0,
        )
    };
    let drag = begin(&mut scene, tile, press);
    let edge = drag.resize_edge(&scene, press).unwrap();
    assert!(drag.finish_edge(&mut scene, press, edge, Some(before.target)));
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    // The client raises its minimum after release, but before publication.
    // At height 350 a 300-wide slot would show 25 px of content. At 450
    // the same slot would expose only the top letterbox in the 150px clip.
    project(&mut scene, 450);
    let after = a.view(&scene, owner);
    assert_eq!(after.slot.size.height(), 450);
    assert_eq!(after.clip, before.clip);
    assert_eq!(a.view(&scene, tile), view);
}

#[test]
fn a_queued_fit_cannot_follow_the_pressed_tile_into_another_column() {
    let (mut scene, a, b, left) = setup();
    let right = scene.desktop_mut().open(a.space).unwrap();
    scene.focus(a.placement(right)).unwrap();
    solve(&mut scene, a, b);
    let view = a.view(&scene, right);
    let lifetime = scene.control().lifetime(view.target).unwrap();
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, right);
    let press = sample(&head, Hit::Window(&tile), view.slot.right() as f64 - 2., 0);
    let drag = begin(&mut scene, right, press);
    let edge = drag.resize_edge(&scene, press).unwrap();
    assert!(drag.finish_edge(&mut scene, press, edge, Some(view.target)));
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);

    assert!(scene.edit_column(lifetime, ColumnEdit::StackLeft, |_| true));
    solve(&mut scene, a, b);
    for window in [left, right] {
        assert_eq!(
            a.view(&scene, window).slot.size,
            Size::new(300, 150).unwrap()
        );
    }
}

#[test]
fn closing_an_unrelated_offscreen_column_does_not_retire_a_fit() {
    let (mut scene, a, b, left) = setup();
    scene.desktop_mut().open(a.space).unwrap();
    let far = scene.desktop_mut().open(a.space).unwrap();
    scene.focus(a.placement(left)).unwrap();
    solve(&mut scene, a, b);
    assert!(scene.control().owner(far).is_none());
    let view = a.view(&scene, left);
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, left);
    let press = sample(&head, Hit::Window(&tile), view.slot.right() as f64 - 2., 0);
    let drag = begin(&mut scene, left, press);
    let edge = drag.resize_edge(&scene, press).unwrap();
    assert!(drag.finish_edge(&mut scene, press, edge, Some(view.target)));
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    scene.desktop_mut().close(far).unwrap();
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, left).slot, a.head.area);
}

#[test]
fn resetting_a_partly_visible_column_does_not_scroll_away_from_the_keyboard_owner() {
    let (mut scene, a, b, _) = setup();
    let neighbor = scene.desktop_mut().open(a.space).unwrap();
    let sibling = scene.desktop_mut().open(a.space).unwrap();
    let owner = scene.desktop_mut().open(a.space).unwrap();
    let layout = scene.layout_mut(a.space).unwrap();
    assert!(layout.place(
        sibling,
        Target {
            window: neighbor,
            direction: Direction::Down
        }
    ));
    scene.focus(a.placement(neighbor)).unwrap();
    solve(&mut scene, a, b);
    let from = scene
        .control()
        .lifetime(a.view(&scene, neighbor).target)
        .unwrap();
    assert!(scene.edit_column(from, ColumnEdit::CycleHeight, |_| true));
    scene.focus(a.placement(owner)).unwrap();
    solve(&mut scene, a, b);
    let before = a.view(&scene, owner);
    let view = a.view(&scene, neighbor);
    assert!(view.clip.size.width() < view.slot.size.width());
    assert_ne!(view.slot.size.height(), 150);
    let head = a.stamp(&scene);
    let tile = present(&scene, view, view.slot);
    let press = Sample {
        x: f64::from(view.clip.origin.x) + 50.,
        y: f64::from(view.clip.origin.y) + 2.,
        ..sample(&head, Hit::Window(&tile), 0., 0)
    };
    let drag = begin(&mut scene, neighbor, press);
    let edge = drag.resize_edge(&scene, press).unwrap();
    assert!(drag.finish_edge(&mut scene, press, edge, Some(before.target)));
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, neighbor).slot.size.height(), 150);
    assert_eq!(a.view(&scene, owner), before);
    assert_eq!(scene.desktop().focused(a.space), Some(owner));
}

#[test]
fn a_corner_press_cannot_become_a_different_edge_or_an_ordinary_drag_on_release() {
    let (mut scene, a, b, w) = setup();
    solve(&mut scene, a, b);
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, w);
    let initial = a.view(&scene, w);
    let press = Sample {
        x: f64::from(initial.slot.origin.x) + 2.,
        y: f64::from(initial.slot.origin.y) + 2.,
        ..sample(&head, Hit::Window(&tile), 0., 0)
    };
    let drag = begin(&mut scene, w, press);
    let edge = drag.resize_edge(&scene, press).unwrap();
    assert_eq!(
        drag.resize_edge(
            &scene,
            Sample {
                y: press.y + 1.,
                ..press
            }
        ),
        Some(edge)
    );
    let top = Sample {
        x: press.x + 1.,
        ..press
    };
    assert_eq!(drag.resize_edge(&scene, top), None);
    assert!(!drag.finish_edge(&mut scene, top, edge, None));
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, w), initial);
}

#[test]
fn a_stationary_edge_requires_the_original_solution_and_live_grab() {
    let (mut scene, a, b, w) = setup();
    solve(&mut scene, a, b);
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, w);
    let press = sample(&head, Hit::Window(&tile), -598., 0);
    let drag = begin(&mut scene, w, press);
    let edge = drag.resize_edge(&scene, press).unwrap();
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    let current = begin(&mut scene, w, press);
    assert!(!drag.finish_edge(&mut scene, press, edge, None));
    scene
        .layout_mut(a.space)
        .unwrap()
        .set_width(w, Width::Logical(NonZeroU32::new(301).unwrap()));
    // No new frame or control view yet. The press is already obsolete.
    assert!(!current.finish_edge(&mut scene, press, edge, None));
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, w).slot.size.width(), 301);
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    let view = a.view(&scene, w);
    let new_tile = present(&scene, view, view.slot);
    let next = Sample {
        hit: Hit::Window(&new_tile),
        ..press
    };
    let replacement = begin(&mut scene, w, next);
    let new_edge = replacement.resize_edge(&scene, next).unwrap();
    assert_ne!(new_edge, edge);
    assert!(!replacement.finish_edge(&mut scene, next, edge, None));
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, w), view);
}

#[test]
fn clipping_and_letterboxing_do_not_create_edges_even_inside_the_hot_zone() {
    let (mut scene, a, b, w) = setup();
    scene.desktop_mut().open(a.space).unwrap();
    scene.desktop_mut().open(a.space).unwrap();
    scene.layout_mut(a.space).unwrap().center = Center::Never;
    scene.focus(a.placement(w)).unwrap();
    solve(&mut scene, a, b);
    scene.layout_mut(a.space).unwrap().pan(4);
    solve(&mut scene, a, b);
    let view = a.view(&scene, w);
    assert_eq!(view.clip.origin.x - view.slot.origin.x, 4);
    let head = a.stamp(&scene);
    for (width, inset) in [(300, 4.), (280, 10.)] {
        let tile = present(&scene, view, rect(0, 0, width, 300));
        let x = f64::from(view.slot.origin.x) + inset + 0.5;
        let press = sample(&head, Hit::Window(&tile), x, 0);
        let drag = begin(&mut scene, w, press);
        assert_eq!(drag.resize_edge(&scene, press), None);
        let id = scene.control().grab().unwrap();
        scene.control_mut().end_grab(id);
    }
    let tile = a.tile(&scene, w);
    for (inset, eligible) in [(12., true), (12.01, false)] {
        let press = sample(
            &head,
            Hit::Window(&tile),
            view.slot.right() as f64 - inset,
            0,
        );
        let drag = begin(&mut scene, w, press);
        assert_eq!(drag.resize_edge(&scene, press).is_some(), eligible);
        let id = scene.control().grab().unwrap();
        scene.control_mut().end_grab(id);
    }
}
