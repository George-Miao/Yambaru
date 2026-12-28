use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::server::zwlr_layer_surface_v1::Error;
use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone, KeyboardInteractivity, Layer};
use yambaru_core::SavedOutput;
use yambaru_core::layout::Insets;
use yambaru_core::scene::Scene;

use super::layout::{Reservations, Settings, Work};
use super::protocol::{Commit, Configures, MAX_PENDING, Mapping};
use super::{Bounds, Extent, Location, Target};

fn panel() -> Settings {
    Settings {
        layer: Layer::Top,
        anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
        zone: ExclusiveZone::Exclusive(32),
        size: (0, 32).into(),
        ..Settings::default()
    }
}

#[test]
fn placement_uses_logical_viewport_not_the_last_configure() {
    let head = Bounds::new((640, -40).into(), (640, 480).into());
    let bar = Settings {
        left: 12,
        right: 19,
        top: 2,
        bottom: i32::MAX,
        ..panel()
    };
    let (configure, origin) = bar.geometry(head, Some((501, 24).into()));
    assert_eq!(configure, Extent::from((609, 32)));
    assert_eq!(origin, Location::from((706, -38)));
    let toast = Settings {
        anchor: Anchor::BOTTOM | Anchor::RIGHT,
        size: (100, 60).into(),
        right: 7,
        bottom: -3,
        ..Settings::default()
    };
    let (_, position) = toast.geometry(head, Some((76, 41).into()));
    assert_eq!(position, Location::from((1197, 402)));
}

#[test]
fn only_mapped_exclusive_edges_stack_and_negative_margins_cannot_return_space() {
    let mut work = Work::new(Bounds::from_size((640, 480).into()));
    work.place(&panel(), None);
    let size = Some((640, 32).into());
    let first = Settings { top: -4, ..panel() };
    assert_eq!(work.place(&first, size).1.y, -4);
    let second = Settings { top: 5, ..panel() };
    assert_eq!(work.place(&second, size).1.y, 33);
    work.place(
        &Settings {
            top: -50,
            ..panel()
        },
        size,
    );
    let corner = Settings {
        anchor: Anchor::RIGHT | Anchor::TOP,
        size: (50, 20).into(),
        ..panel()
    };
    assert_eq!(
        work.place(&corner, Some(corner.size)).1,
        Location::from((590, 65))
    );
    assert_eq!(
        work.reserved,
        Insets {
            top: 65,
            ..Insets::default()
        }
    );
    let wallpaper = Settings {
        anchor: Anchor::all(),
        zone: ExclusiveZone::DontCare,
        ..Settings::default()
    };
    assert_eq!(
        work.place(&wallpaper, None),
        ((640, 480).into(), (0, 0).into())
    );
}

#[test]
fn exhausted_edges_leave_a_real_workspace_and_never_wrap() {
    let mut work = Work::new(Bounds::new((-320, 120).into(), (320, 200).into()));
    let huge = Settings {
        zone: ExclusiveZone::Exclusive(i32::MAX as u32),
        bottom: i32::MAX,
        anchor: Anchor::BOTTOM,
        size: (20, 10).into(),
        ..Settings::default()
    };
    work.place(&huge, Some(huge.size));
    work.place(&panel(), Some((320, 32).into()));
    let side = Settings {
        anchor: Anchor::LEFT,
        left: i32::MAX,
        ..huge
    };
    work.place(&side, Some(side.size));
    assert_eq!(
        work.reserved,
        Insets {
            left: 319,
            bottom: 199,
            ..Insets::default()
        }
    );
    let fill = Settings {
        anchor: Anchor::all(),
        ..Settings::default()
    };
    assert_eq!(work.place(&fill, None), ((1, 1).into(), (-1, 120).into()));
    let bleed = Settings {
        left: i32::MIN,
        right: i32::MIN,
        ..fill
    };
    assert_eq!(work.place(&bleed, None).0.w, i32::MAX);
}

#[test]
fn unmap_resets_settings_and_all_authority_from_the_old_configure_sequence() {
    let mut map = Mapping::new(Layer::Top);
    map.pending = panel();
    map.commit(false).unwrap();
    map.pending.layer = Layer::Overlay;
    map.pending.keyboard = KeyboardInteractivity::Exclusive;
    let Some(Commit::Apply(first)) = map.apply() else {
        panic!("initial commit missing")
    };
    assert_eq!(first, panel());
    map.configures.suggest((640, 32).into(), |_| 17);
    map.configures.ack(17).unwrap();
    map.configures.suggest((800, 32).into(), |_| 19);
    assert!(map.configures.may_attach());
    map.commit(true).unwrap();
    assert!(matches!(map.apply(), Some(Commit::Unmap)));
    assert!(!map.configures.may_attach());
    assert_eq!(map.configures.ack(19), Err(Error::InvalidSurfaceState));
    assert_eq!(map.pending.keyboard, KeyboardInteractivity::None);
    assert_eq!(map.pending.layer, Layer::Top);
    assert_eq!(map.pending.zone, ExclusiveZone::Neutral);
    assert_eq!(map.commit(false), Err(Error::InvalidSize));
    map.pending = panel();
    map.commit(false).unwrap();
    assert!(matches!(map.apply(), Some(Commit::Apply(_))));
    map.configures.suggest((800, 32).into(), |_| 21);
    map.configures.ack(21).unwrap();
    assert!(map.configures.may_attach());
}

#[test]
fn acknowledgements_are_role_local_and_consume_in_send_order_across_wrap() {
    let mut a = Configures::default();
    let mut b = Configures::default();
    a.suggest((640, 32).into(), |_| u32::MAX);
    b.suggest((640, 32).into(), |_| 1);
    a.suggest((700, 32).into(), |_| 2);
    a.suggest((720, 32).into(), |_| 3);
    assert_eq!(a.ack(1), Err(Error::InvalidSurfaceState));
    assert!(!a.may_attach());
    a.ack(2).unwrap();
    assert!(!b.may_attach());
    assert_eq!(a.ack(u32::MAX), Err(Error::InvalidSurfaceState));
    assert_eq!(a.ack(2), Err(Error::InvalidSurfaceState));
    a.ack(3).unwrap();
    b.ack(1).unwrap();
}

#[test]
fn slow_client_keeps_its_in_flight_serial_and_receives_the_latest_size() {
    let mut configures = Configures::default();
    for i in 1..=MAX_PENDING as u32 {
        configures.suggest((i as i32, 24).into(), |_| i);
    }
    configures.suggest((900, 24).into(), |_| panic!("unbounded queue"));
    configures.suggest((980, 24).into(), |_| panic!("unbounded queue"));
    assert_eq!(configures.ack(1).unwrap(), Some((980, 24).into()));
    configures.suggest((980, 24).into(), |_| 1000);
    configures.ack(1000).unwrap();
    configures.suggest((980, 24).into(), |_| panic!("redundant configure"));
    configures.retarget();
    configures.suggest((980, 24).into(), |_| 1001);
    configures.ack(1001).unwrap();
}

#[test]
fn unplug_closes_explicit_roles_but_implicit_roles_keep_their_surviving_head() {
    let explicit = Target::Explicit(1);
    let implicit = Target::Automatic(Some(1));
    assert_eq!(explicit.reconcile(|id| id == 0, Some(0)), None);
    let moved = implicit.reconcile(|id| id == 0, Some(0)).unwrap();
    assert_eq!(moved.head(), Some(0));
    assert_eq!(moved.reconcile(|_| true, Some(1)), Some(moved));
    let detached = moved.reconcile(|_| false, None).unwrap();
    assert_eq!(detached.head(), None);
    assert_eq!(
        detached.reconcile(|_| false, Some(2)).unwrap().head(),
        Some(2)
    );
}

#[test]
fn reservations_follow_new_tails_and_migrating_previews_then_restore_the_layout() {
    let mut scene = Scene::new(1);
    let a = scene
        .desktop_mut()
        .connect(SavedOutput::new("a", None))
        .unwrap();
    let b = scene
        .desktop_mut()
        .connect(SavedOutput::new("b", None))
        .unwrap();
    let home = scene.desktop().active(a).unwrap();
    let other = scene.desktop().active(b).unwrap();
    let mut zones = Reservations::default();
    let heads = [(0, a), (1, b)];
    let base = Insets {
        right: 8,
        ..Insets::default()
    };
    scene.layout_mut(home).unwrap().reserved = base;
    zones.set(
        0,
        Insets {
            top: 32,
            ..Insets::default()
        },
        (640, 480).into(),
    );
    zones.apply(&mut scene, heads.into_iter());
    scene.desktop_mut().rename(home, Some("work")).unwrap();
    let tail = *scene.desktop().list(a).unwrap().last().unwrap();
    zones.apply(&mut scene, heads.into_iter());
    assert_eq!(
        scene.layout(home).unwrap().reserved,
        Insets { top: 32, ..base }
    );
    assert_eq!(scene.layout(tail).unwrap().reserved.top, 32);
    scene.desktop_mut().move_workspace(home, b, 0).unwrap();
    zones.apply(&mut scene, heads.into_iter());
    assert_eq!(scene.desktop().active(b), Some(other));
    assert_eq!(scene.layout(home).unwrap().reserved, base);
    zones.set(
        1,
        Insets {
            left: 639,
            ..Insets::default()
        },
        (640, 480).into(),
    );
    zones.apply(&mut scene, heads.into_iter());
    assert_eq!(
        scene.layout(home).unwrap().reserved,
        Insets { left: 631, ..base }
    );
    zones.clear_heads();
    zones.apply(&mut scene, heads.into_iter());
    assert_eq!(scene.layout(tail).unwrap().reserved, Insets::default());
    assert_eq!(scene.layout(home).unwrap().reserved, base);
}
