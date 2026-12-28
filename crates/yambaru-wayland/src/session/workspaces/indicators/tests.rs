use std::io::Write;
use std::os::fd::AsFd;
use std::time::Instant;

use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use wayland_client::protocol::{
    wl_compositor, wl_registry, wl_shm, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_server::ListeningSocket;
use yambaru_core::Subscription;
use yambaru_core::layout::Mode;

use crate::native::Event;
use crate::session::TestInput::{Button, Key, Motion};
use crate::session::projected::tests::bind_viewporter;
use crate::session::scene::Queued;
use crate::session::tests::attach;
use crate::session::workspaces::Hud;
use crate::session::{Session, Target};

const LEFT: u32 = 0x110;

#[derive(Default)]
struct Children {
    compositor: Option<wl_compositor::WlCompositor>,
    sub: Option<wl_subcompositor::WlSubcompositor>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Children {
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
                "wl_compositor" => state.compositor = Some(reg.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.sub = Some(reg.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

delegate_noop!(Children: ignore wl_compositor::WlCompositor);
delegate_noop!(Children: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Children: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Children: ignore wl_surface::WlSurface);

fn blue_child(session: &mut Session, conn: &Connection, parent: &wl_surface::WlSurface) {
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let (_, shm, buffers) = bind_viewporter(session, conn, parent);
    let mut globals = Children::default();
    queue.dispatch_pending(&mut globals).unwrap();
    let child = globals.compositor.unwrap().create_surface(&qh, ());
    let sub = globals.sub.unwrap().get_subsurface(&child, parent, &qh, ());
    sub.set_position(8, 8);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&0x80000080u32.to_ne_bytes().repeat(16 * 16))
        .unwrap();
    let pool = shm.create_pool(file.as_fd(), 1024, &buffers, ());
    let buffer = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Argb8888, &buffers, ());
    child.attach(Some(&buffer), 0, 0);
    child.damage(0, 0, 16, 16);
    child.commit();
    parent.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
}

fn stage(session: &mut Session, id: usize) -> (Option<Hud>, Queued) {
    let mut queued = Queued::default();
    session.state.stage_workspace(id, &mut queued);
    let plan = queued.workspace.as_mut().unwrap();
    plan.accepted(&queued.layers);
    let hud = session
        .state
        .workspace_hud(id, &session.outputs[id].head, plan)
        .unwrap();
    (hud, queued)
}

fn pixel(hud: &Hud, x: i32, y: i32) -> u32 {
    let col = (x - hud.origin[0]) as usize;
    let row = (y - hud.origin[1]) as usize;
    assert!(col < hud.size[0] as usize && row < hud.size[1] as usize);
    let offset = row * hud.stride as usize + col * 4;
    u32::from_ne_bytes(hud.pixels()[offset..offset + 4].try_into().unwrap())
}

#[test]
fn cropped_chips_keep_physical_ink_and_leave_unpainted_pixels_transparent() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    session.state.enable_workspaces().unwrap();
    for output in &session.outputs {
        session
            .state
            .connect_workspace(output.id, &output.head, &output.head.name())
            .unwrap();
    }
    for id in [0, 1] {
        let output = session.workspace_output(id).unwrap();
        let workspace = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        session
            .workspace_subscribe(workspace, "studio", Subscription::Saved)
            .unwrap();
    }
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    for (id, edge, width, height, gap) in [(0, 8, 100, 24, 4), (1, 12, 150, 36, 6)] {
        let (Some(hud), queued) = stage(&mut session, id) else {
            panic!("missing idle shelf");
        };
        assert_eq!(hud.origin, [edge, edge]);
        assert_eq!(hud.size, [width as u32, (2 * height + gap) as u32]);
        assert_eq!(pixel(&hud, edge, edge), 0xff80b5ff);
        assert_eq!(pixel(&hud, edge, edge + height), 0);
        assert_eq!(pixel(&hud, edge, edge + height + gap), 0xffbf9bff);
        assert!(queued.workspace.unwrap().targets.indicators.is_empty());
        let mut ink = 0;
        for x in edge..edge + width {
            for y in edge + height + gap..edge + 2 * height + gap {
                let [a, r, g, b] = pixel(&hud, x, y).to_be_bytes();
                assert!(r <= a && g <= a && b <= a);
                if [r, g, b] == [255; 3] {
                    assert_eq!(
                        session.workspace_pixel(id, x as usize, y as usize),
                        Some([255; 3])
                    );
                    ink += 1;
                }
            }
        }
        assert!(ink > 0);
        assert!(stage(&mut session, id).0.as_ref() == Some(&hud));
    }
}

#[test]
fn fractional_head_blends_the_live_ghost_without_granting_control() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    session.state.enable_workspaces().unwrap();
    for output in &session.outputs {
        session
            .state
            .connect_workspace(output.id, &output.head, &output.head.name())
            .unwrap();
    }
    let [left, right] = [0, 1].map(|id| session.workspace_output(id).unwrap());
    let [home, guest] = [left, right].map(|id| {
        session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(id)
            .unwrap()
    });
    session.workspace_layout(home, Mode::Master).unwrap();
    session.workspace_layout(guest, Mode::Master).unwrap();
    session
        .workspace_subscribe(guest, "studio", Subscription::Saved)
        .unwrap();
    let mut file = tempfile::tempfile().unwrap();
    let pixels: [_; 64 * 64] = std::array::from_fn(|i| {
        if i % 64 < 32 {
            0x00ff0000u32
        } else {
            0x0000ff00u32
        }
        .to_ne_bytes()
    });
    file.write_all(pixels.as_flattened()).unwrap();
    let (conn, _queue, _client, surface) = attach(&mut session, &file);
    blue_child(&mut session, &conn, &surface);
    let owner = session
        .workspace_scene()
        .unwrap()
        .views(left)
        .next()
        .unwrap()
        .target;
    let id = owner.placement.window;
    assert_eq!(session.workspace_pixel(0, 551, 9), Some([76, 230, 194]));
    session.input(Motion(320., 240., 1));
    session.input(Key(125, true, 2));
    session.input(Key(42, true, 3));
    session.input(Button(LEFT, true, 4));
    session.present_workspaces().unwrap();
    let background = session.workspace_pixel(1, 300, 360).unwrap();
    // The half-transparent blue child over red must fade as one tree.
    // Its shifted pixels lie over the green half of the original.
    session.input(Motion(560., 240., 5));
    session.present_workspaces().unwrap();
    assert_eq!(session.workspace_pixel(0, 440, 120), Some([70, 115, 70]));
    let seam = session.workspace_pixel(0, 639, 120).unwrap();
    assert!((135..165).contains(&seam[1]) && seam[0] < 20);
    assert_eq!(session.workspace_pixel(1, 0, 180), Some(seam));
    session.input(Motion(960., 240., 5));
    session.present_workspaces().unwrap();
    // The upload carries only the ghost outline, never the client image.
    let (Some(hud), queued) = stage(&mut session, 1) else {
        panic!("missing drag overlay");
    };
    assert_eq!(pixel(&hud, 300, 360), 0);
    let lab = session.state.workspaces.as_ref().unwrap();
    assert_eq!(
        queued.workspace.unwrap().targets.indicators,
        lab.displayed_targets(right).unwrap().indicators
    );
    let [red, green] = [300, 660].map(|x| session.workspace_pixel(1, x, 360).unwrap());
    let child = session.workspace_pixel(1, 300, 180).unwrap();
    for ((actual, component), bg) in child.into_iter().zip([70_u8, 0, 70]).zip(background) {
        assert!(actual.abs_diff(component + (u16::from(bg) * 115 / 255) as u8) <= 1);
    }
    assert!((135..165).contains(&red[0]) && red[1] < 20, "{red:?}");
    assert!((135..165).contains(&green[1]) && green[0] < 20, "{green:?}");
    // XRGB sources need group opacity, not a dark Src replacement.
    assert!(background[2] > 0);
    for pixel in [red, green] {
        assert!(pixel[2].abs_diff((u16::from(background[2]) * 115 / 255) as u8) <= 1);
    }
    let scene = session.workspace_scene().unwrap();
    assert_eq!(scene.control().owner(id), Some(owner));
    assert_eq!(scene.desktop().tags(id).next(), None);
    session.input(Motion(696., 48., 6));
    session.present_workspaces().unwrap();
    let (Some(hud), _) = stage(&mut session, 1) else {
        panic!("missing tag highlight");
    };
    assert_eq!(pixel(&hud, 12, 72), 0xff4ce6c2);
    assert_eq!(session.workspace_pixel(1, 12, 72), Some([76, 230, 194]));
    assert_ne!(session.workspace_pixel(1, 11, 72), Some([76, 230, 194]));
    session.input(Button(LEFT, false, 7));
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(session.workspace_pixel(1, 827, 13), Some([191, 155, 255]));
    let scene = session.workspace_scene().unwrap();
    assert_eq!(scene.control().owner(id), Some(owner));
    assert_eq!(scene.desktop().tags(id).collect::<Vec<_>>(), ["studio"]);
}

#[test]
fn cramped_share_pages_require_a_flip_and_distinguish_truncated_names() {
    let mut numeric = None;
    for (width, height, confirmed, count, short) in [
        (192, 136, false, 2, "a"),
        (192, 136, true, 2, "a"),
        (84, 55, true, 2, "a"),
        (36, 52, true, 2, "a"),
        (84, 48, true, 2, "a"),
        (36, 48, true, 2, "a"),
        (32, 48, false, 2, "a"),
        (84, 55, true, 1000, "a"),
        (36, 52, true, 2, "12"),
        (36, 52, true, 2, "32"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
        let mut session = Session::new(listener, Target::Virtual { width, height }, || {}).unwrap();
        session.state.enable_workspaces().unwrap();
        let head = &session.outputs[0].head;
        session
            .state
            .connect_workspace(0, head, &head.name())
            .unwrap();
        let output = session.workspace_output(0).unwrap();
        let workspace = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        session.workspace_layout(workspace, Mode::Master).unwrap();
        let narrow = width < 100;
        let names = if narrow {
            [short, "b"]
        } else {
            ["long-shared-prefix-A", "long-shared-prefix-B"]
        };
        for n in 2..count {
            session
                .workspace_subscribe(workspace, &format!("{n:04}"), Subscription::Saved)
                .unwrap();
        }
        for name in names {
            session
                .workspace_subscribe(workspace, name, Subscription::Saved)
                .unwrap();
        }
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[0x5a; 16384]).unwrap();
        let _client = attach(&mut session, &file);
        let id = session
            .workspace_scene()
            .unwrap()
            .views(output)
            .next()
            .unwrap()
            .target
            .placement
            .window;
        session.input(Motion(f64::from(width / 2), f64::from(height / 2), 1));
        session.input(Key(125, true, 2));
        session.input(Key(42, true, 3));
        session.input(Button(LEFT, true, 4));
        session.present_workspaces().unwrap();
        let bounds = |s: &Session| {
            let lab = s.state.workspaces.as_ref().unwrap();
            let receipt = lab.displayed_targets(output).unwrap();
            for (rect, _) in &receipt.indicators {
                assert!(rect.origin.x >= 0 && rect.origin.y >= 0);
                assert!(rect.right() <= i64::from(width) && rect.bottom() <= i64::from(height));
            }
            receipt.indicators.get(1).map(|(rect, _)| *rect)
        };
        if width < 36 {
            assert!(
                session
                    .state
                    .workspaces
                    .as_ref()
                    .unwrap()
                    .displayed_targets(output)
                    .unwrap()
                    .indicators
                    .is_empty()
            );
            continue;
        }
        let wheel = |s: &mut Session, delta| {
            s.workspace_input(Event::Axis {
                device: 41,
                frame: AxisFrame::new(6)
                    .source(AxisSource::Wheel)
                    .value(Axis::Vertical, delta),
            });
        };
        if height < 52 {
            // Only the workspace line fits. With two columns no wheel
            // page exists; with one, the first step must expose the tail.
            let displayed = |s: &Session| {
                let lab = s.state.workspaces.as_ref().unwrap();
                lab.displayed_targets(output).unwrap().indicators.clone()
            };
            session.input(Motion(12., 12., 5));
            session.present_workspaces().unwrap();
            let first = displayed(&session);
            wheel(&mut session, 15.);
            session.present_workspaces().unwrap();
            let second = displayed(&session);
            if width == 84 {
                assert_eq!(first.len(), 2);
                assert_eq!(first, second);
                let lab = session.state.workspaces.as_ref().unwrap();
                assert!(!lab.pages.contains_key(&output));
            } else {
                assert_eq!(first.len(), 1);
                assert_eq!(second.len(), 1);
                assert_ne!(first[0].1, second[0].1);
            }
            continue;
        }
        if count > 2 {
            // With one column, step back past the trailing empty workspace
            // and two bands, to the penultimate subscription.
            session.input(Motion(12., 12., 5));
            for _ in 0..3 {
                wheel(&mut session, -15.);
                session.present_workspaces().unwrap();
            }
        }
        let chip = bounds(&session).unwrap();
        // Hover at the far left so the pointer cannot affect the name cell.
        session.input(Motion(
            f64::from(chip.origin.x + 2),
            f64::from(chip.origin.y + 12),
            5,
        ));
        session.present_workspaces().unwrap();
        let glyph = |s: &Session| {
            let rect = bounds(s).unwrap();
            // Compare only the actual name cell on compact heads, not
            // the changing page number. High counts cross 999 -> 1000.
            let cell = if short.len() > 1 {
                0
            } else {
                match (narrow, count) {
                    (false, _) => 1,
                    (true, 2) => 2,
                    (true, _) => 5,
                }
            };
            let x = rect.origin.x as usize + 6 + cell * 8;
            let y = rect.origin.y as usize + 3;
            assert!(x + 8 <= rect.right() as usize - 6);
            (y..y + 18)
                .flat_map(|y| {
                    (x..x + 8).map(move |x| {
                        s.workspace_pixel(0, x, y)
                            .unwrap()
                            .into_iter()
                            .all(|c| c > 180)
                    })
                })
                .collect::<Vec<_>>()
        };
        let first = glyph(&session);
        if short.len() > 1 {
            // Same workspace and same ordinal: changing the actual key
            // must change visible ink and the tag applied on release.
            assert!(first.contains(&true));
            if let Some(previous) = numeric.take() {
                assert_ne!(previous, first);
            }
            numeric = Some(first);
            session.input(Button(LEFT, false, 7));
            assert!(
                session
                    .workspace_scene()
                    .unwrap()
                    .desktop()
                    .tags(id)
                    .eq([short])
            );
            continue;
        }
        wheel(&mut session, 15.);
        if confirmed {
            session.present_workspaces().unwrap();
            let second = glyph(&session);
            assert!(first.contains(&true) && second.contains(&true));
            assert_ne!(first, second);
        }
        session.input(Button(LEFT, false, 7));
        let mut tags = session.workspace_scene().unwrap().desktop().tags(id);
        assert_eq!(tags.next(), confirmed.then_some(names[1]));
        assert_eq!(tags.next(), None);
    }
}
