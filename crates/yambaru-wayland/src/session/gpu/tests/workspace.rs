use std::io::Write;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::{sleep_until, timeout, timeout_at};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use wayland_client::protocol::wl_pointer;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_server::ListeningSocket;
use yambaru_color::{Kind, Target};
use yambaru_core::Subscription;
use yambaru_core::control::{Role, Target as Owner};
use yambaru_core::layout::Mode;
use yambaru_render::Renderer;

use super::{Client, Session, TestInput, attach, pixel, sync, wait};
use crate::keyboard::Profile;
use crate::native::{Event, Gesture, Owner as InputOwner, Phase};
use crate::session::State;
use crate::session::tests::{Client as App, receive};
use crate::{GraphicsConfig, SceneProfile, Style, Timing, WindowConfig, WorkspaceMode};

mod damage;
mod feedback;
mod flight;
mod fps;
mod groups;
mod help;
mod jumps;
mod magnification;
mod pages;
mod recent;
mod routing;
mod scratch;
mod terminal;
mod transitions;

pub(super) fn render(heads: usize, test: impl AsyncFnOnce(&mut Session)) {
    run(heads, State::enable_render_workspaces, test);
}

pub(super) fn render_desktop(test: impl AsyncFnOnce(&mut Session)) {
    run(1, State::enable_desktop, test);
}

fn run(
    heads: usize,
    enable: fn(&mut State) -> std::io::Result<()>,
    test: impl AsyncFnOnce(&mut Session),
) {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("scheduler")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            enable(&mut session.state).unwrap();
            for id in 0..heads {
                session.add_render_workspace(id).unwrap();
            }
            session.workspace_time(Duration::ZERO).unwrap();
            test(&mut session).await;
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

fn exercise(test: impl AsyncFnOnce(&mut Session)) {
    render(2, async |session| {
        session
            .configure_scene(
                GraphicsConfig::default(),
                Some(WindowConfig {
                    profile: SceneProfile {
                        timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                        style: Default::default(),
                    },
                    ..WindowConfig::default()
                }),
            )
            .unwrap();
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        let _left = attach(session, &file);
        settle(session).await;
        session.workspace_open_on(1).unwrap();
        let _right = attach(session, &file);
        settle(session).await;
        test(session).await;
    });
}

pub(super) async fn settle(session: &mut Session) {
    loop {
        session.dispatch().unwrap();
        if let Some(target) = (0..2).find_map(|head| session.pending_target(head)) {
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        } else if session.reset_metrics() {
            return;
        } else if let Some(at) = session.deadline() {
            if let Ok(result) = timeout_at(at, session.ready()).await {
                result.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn alternating_scanout_slots_match_the_full_resolve_across_cursor_moves() {
    use smithay::utils::Transform;
    use yambaru_kms::Encoding;

    use crate::session::native::slot::Slot;

    render_desktop(async |session| {
        let _clients = columns(session).await;
        let mut pair = [vec![0xaa; 640 * 480 * 4], vec![0x55; 640 * 480 * 4]];
        let mut damage = None;
        for (index, x) in [59., 63., 65., 72., 72., 120., 510., 510.]
            .into_iter()
            .enumerate()
        {
            match index {
                4 => session
                    .state
                    .shortcut(crate::keyboard::Action::ZoomIn, None),
                7 => session
                    .state
                    .shortcut(crate::keyboard::Action::ResetZoom, None),
                _ => session.input(TestInput::Motion(x, 202., 2 + index as u32)),
            }
            let target = wait(session, 0).await;
            let frame = session.gpu_frame(0).unwrap();
            let pixels = &mut pair[index % 2];
            damage = Slot::new(pixels, 640, 480, 640 * 4)
                .unwrap()
                .resolve(frame, Encoding::Sdr, Transform::Normal, damage)
                .unwrap();
            let reference = frame.xrgb8888().unwrap().unwrap();
            assert!(
                pixels.as_slice() == reference,
                "stale cursor or background at frame {index}"
            );
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
            if index == 3 {
                let [left, top, right, bottom] = session.workspace_gpu_damage(0).unwrap();
                assert!((right - left) * (bottom - top) < 640 * 480 / 8);
            }
        }
    });
}

// A proposed owner is still inactive before the flip. Compare the actual
// client buffer independently of focus and preview dimming on each head.
pub(super) fn unshaded(session: &mut Session) {
    session
        .set_workspace_scene(SceneProfile {
            timing: Timing::REDUCED,
            style: Style {
                preview_dim: 0,
                inactive_dim: 0,
                ..Style::default()
            },
        })
        .unwrap();
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn desktop_shared_window_keeps_sdr_while_its_primary_switches_to_pq_and_back() {
    run(2, State::enable_desktop, async |session| {
        unshaded(session);
        session.input(TestInput::Motion(540., 410., 1));
        let patches = |gray| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[255; 8192]).unwrap();
            file.write_all(&[gray; 8192]).unwrap();
            file
        };
        let original = patches(173);
        let (conn, queue, app, surface) = attach(session, &original);
        settle(session).await;
        let desktop = session.workspace_scene().unwrap().desktop();
        let window = desktop.windows().next().unwrap();
        let other = desktop
            .active(session.workspace_output(1).unwrap())
            .unwrap();
        session
            .workspace_subscribe(other, "editor", Subscription::Saved)
            .unwrap();
        session.workspace_share(window, "editor").unwrap();
        settle(session).await;

        let mut client = Client::default();
        let mut events = conn.new_event_queue();
        let qh = events.handle();
        conn.display().get_registry(&qh, ());
        sync(session, &conn, &mut events, &mut client);
        let _feedback = client
            .colors
            .as_ref()
            .unwrap()
            .get_surface_feedback(&surface, &qh, ());
        let repaint = |file: &std::fs::File| {
            app.attach_buffer(&queue.handle(), &surface, file);
            conn.flush().unwrap();
        };
        // The square client is centered in a 320x480 tile on both heads.
        let sdr = |s: &Session, head, gray: u8| {
            let (x, top, bottom) = if head == 0 {
                (160, 160, 320)
            } else {
                (240, 240, 480)
            };
            // The display dither changes the last code, never the hue.
            for (y, expected) in [(top, 255), (bottom, gray)] {
                let [b, g, r, a] = pixel(s, head, x, y);
                assert_eq!([g, r, a], [b, b, 255]);
                assert!(b.abs_diff(expected) <= 1, "head {head}: {b} vs {expected}");
            }
        };
        repaint(&original);
        for head in 0..2 {
            let frame = wait(session, head).await;
            sdr(session, head, 173);
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        }

        session
            .fixture_target(0, Target::hdr10(203, 1000).unwrap())
            .unwrap();
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        repaint(&original);
        let pq = wait(session, 0).await;
        let (_, bytes) = session.resolved(0, Kind::Hdr10).unwrap();
        let offset = (160 * 640 + 160) * 4;
        let white = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        for shift in [0, 10, 20] {
            let code = (white >> shift) & 1023;
            assert!((593..=595).contains(&code), "203-nit PQ white: {code}");
        }
        let right = wait(session, 1).await;
        sdr(session, 1, 173);
        assert!(session.flip(right, session.state.started.elapsed(), right.frame));
        sync(session, &conn, &mut events, &mut client);
        assert!(client.color_changes.is_empty());
        assert!(session.flip(pq, session.state.started.elapsed(), pq.frame));
        sync(session, &conn, &mut events, &mut client);
        assert_eq!(client.color_changes.len(), 1);

        // Reject a new PQ image. Restoring the original SDR bytes would
        // lose the client's changed lower patch.
        repaint(&patches(73));
        let failed = wait(session, 0).await;
        session.fallback(failed).unwrap();
        let right = wait(session, 1).await;
        sdr(session, 1, 73);
        assert!(session.flip(right, session.state.started.elapsed(), right.frame));
        let restored = wait(session, 0).await;
        sdr(session, 0, 73);
        sync(session, &conn, &mut events, &mut client);
        assert_eq!(client.color_changes.len(), 1);
        assert!(session.flip(restored, session.state.started.elapsed(), restored.frame));
        sync(session, &conn, &mut events, &mut client);
        assert_eq!(client.color_changes.len(), 2);
        assert_ne!(client.color_changes[0], client.color_changes[1]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_restore_cannot_authorize_keyboard_focus() {
    render_desktop(async |session| {
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        unshaded(session);
        session.input(TestInput::Motion(540., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, mut queue, mut app, root) = attach(session, &file);
        app.seat.as_ref().unwrap().get_keyboard(&queue.handle(), ());
        conn.flush().unwrap();
        settle(session).await;
        receive(&mut queue, &mut app);
        assert_eq!(app.focused.as_ref(), Some(&root));
        let (head, owner) = session.workspace_keyboard().unwrap();
        let owner = owner.unwrap();

        app.toplevel.as_ref().unwrap().set_minimized();
        conn.flush().unwrap();
        let hidden = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 160, 240), pixel(session, 0, 480, 240));
        assert!(session.flip(hidden, session.state.started.elapsed(), hidden.frame));
        settle(session).await;
        receive(&mut queue, &mut app);
        assert_eq!(app.focused, None);
        assert_eq!(session.workspace_keyboard(), Some((head, None)));

        for (i, code) in [125, 42, 35, 35, 42, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 3, 10 + i as u32));
        }
        let rejected = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 160, 240), [173, 173, 173, 255]);
        assert_eq!(session.workspace_keyboard(), Some((head, None)));
        assert!(session.fail(rejected));
        let retry = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 160, 240), [173, 173, 173, 255]);
        assert_eq!(session.workspace_keyboard(), Some((head, None)));
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        receive(&mut queue, &mut app);
        assert_eq!(app.focused.as_ref(), Some(&root));
        assert_eq!(session.workspace_keyboard(), Some((head, Some(owner))));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_switch_cannot_publish_the_sticky_copy_or_its_keyboard_focus() {
    render_desktop(async |session| {
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        unshaded(session);
        session.input(TestInput::Motion(540., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[255; 16384]).unwrap();
        let _client = attach(session, &file);
        settle(session).await;
        let (head, home) = session.workspace_keyboard().unwrap();
        let shown = session.displayed_workspace(head);
        let desktop = session.workspace_scene().unwrap().desktop();
        let mut copy = home.unwrap();
        copy.placement.workspace = desktop.list(head).unwrap()[1];

        for (i, code) in [125, 42, 20, 20, 42, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 3, 10 + i as u32));
        }
        settle(session).await;
        for (i, code) in [125, 109, 109, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 2, 20 + i as u32));
        }

        let pending = |s: &Session| {
            assert_eq!(s.displayed_workspace(head), shown);
            assert_eq!(s.displayed_role(copy), None);
            assert_ne!(s.workspace_keyboard(), Some((head, Some(copy))));
        };
        // The sticky copy uses the client's committed 64x64 size. Its
        // center crosses the right edge of the original 320-wide tile.
        let rejected = wait(session, 0).await;
        assert!(pixel(session, 0, 340, 240)[0] >= 254);
        assert!(pixel(session, 0, 400, 240)[0] < 128);
        pending(session);
        assert!(session.fail(rejected));
        pending(session);
        let retry = wait(session, 0).await;
        assert!(pixel(session, 0, 340, 240)[0] >= 254);
        assert!(pixel(session, 0, 400, 240)[0] < 128);
        pending(session);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        assert_eq!(session.displayed_role(copy), Some(Role::Owner));
        assert_eq!(session.workspace_keyboard(), Some((head, Some(copy))));
    });
}

#[derive(Default)]
struct Buttons(Vec<wl_pointer::ButtonState>);

impl Dispatch<wl_pointer::WlPointer, ()> for Buttons {
    fn event(
        buttons: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            button,
            state: WEnum::Value(state),
            ..
        } = event
        {
            assert_eq!(button, 0x110);
            buttons.0.push(state);
        }
    }
}

struct Tile {
    conn: Connection,
    queue: EventQueue<App>,
    app: App,
    root: WlSurface,
    owner: Owner,
}

impl Tile {
    async fn map(session: &mut Session, gray: u8) -> Self {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[gray; 16384]).unwrap();
        let (conn, queue, app, root) = attach(session, &file);
        app.seat.as_ref().unwrap().get_keyboard(&queue.handle(), ());
        conn.flush().unwrap();
        settle(session).await;
        let owner = session.workspace_keyboard().unwrap().1.unwrap();
        Self {
            conn,
            queue,
            app,
            root,
            owner,
        }
    }

    fn pointer(&self) -> EventQueue<Buttons> {
        let queue = self.conn.new_event_queue();
        self.app
            .seat
            .as_ref()
            .unwrap()
            .get_pointer(&queue.handle(), ());
        self.conn.flush().unwrap();
        queue
    }

    fn focus(&mut self, session: &mut Session, expected: bool) {
        self.conn.display().sync(&self.queue.handle(), ());
        self.conn.flush().unwrap();
        session.dispatch().unwrap();
        receive(&mut self.queue, &mut self.app);
        assert_eq!(self.app.focused.as_ref(), expected.then_some(&self.root));
    }
}

async fn columns(session: &mut Session) -> [Tile; 2] {
    columns_with(session, Profile::desktop()).await
}

async fn columns_with(session: &mut Session, profile: Profile) -> [Tile; 2] {
    session.install_keyboard(profile.prepare().unwrap());
    unshaded(session);
    session.input(TestInput::Motion(540., 410., 1));
    let mut first = Tile::map(session, 73).await;
    let mut second = Tile::map(session, 185).await;
    assert_ne!(first.owner, second.owner);
    first.focus(session, false);
    second.focus(session, true);
    [first, second]
}

// Measure client pixels right up to the shared edge. The adjacent
// window's shadow normally darkens the last few pixels of a row.
fn plain_tiles(session: &mut Session) {
    session
        .set_workspace_scene(SceneProfile {
            timing: Timing::REDUCED,
            style: Style {
                radius: 0,
                ring: 0,
                shadow: 0,
                shadow_alpha: 0,
                preview_dim: 0,
                inactive_dim: 0,
                ..Style::default()
            },
        })
        .unwrap();
}

fn gray(session: &Session, x: u32, y: u32, expected: u8) {
    let [b, g, r, a] = pixel(session, 0, x, y);
    assert_eq!([g, r, a], [b, b, 255]);
    assert!(b.abs_diff(expected) <= 1, "({x}, {y}): {b} vs {expected}");
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn lost_scanout_separates_clicks_even_when_the_same_edge_returns() {
    render_desktop(async |session| {
        let [_left, mut right] = columns(session).await;
        let click = |session: &mut Session, time| {
            session.input(TestInput::Button(0x111, true, time));
            session.input(TestInput::Button(0x111, false, time + 1));
        };
        session.input(TestInput::Motion(326., 240., 10));
        session.input(TestInput::Key(125, true, 11));
        settle(session).await;
        click(session, 12);
        // Cursor damage alone produces a new image without moving the edge.
        session.input(TestInput::Motion(327., 240., 14));
        let lost = wait(session, 0).await;
        let gpu = session.gpu.as_mut().unwrap();
        assert!(gpu.discarded(&mut session.state, 0, lost.frame));
        gpu.retarget(&mut session.state, 0, Some(Target::SDR));
        settle(session).await;

        click(session, 20);
        session.input(TestInput::Motion(328., 240., 22));
        let narrow = wait(session, 0).await;
        gray(session, 160, 240, 73);
        gray(session, 480, 240, 185);
        assert!(session.flip(narrow, session.state.started.elapsed(), narrow.frame));
        settle(session).await;
        click(session, 30);
        session.input(TestInput::Key(125, false, 32));
        let wide = wait(session, 0).await;
        gray(session, 160, 240, 185);
        gray(session, 480, 240, 185);
        assert!(session.flip(wide, session.state.started.elapsed(), wide.frame));
        right.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_monocle_frames_cannot_publish_layout_or_focus() {
    render_desktop(async |session| {
        let [mut first, second] = columns(session).await;
        let first_owner = first.owner;
        let second_owner = second.owner;
        let head = first_owner.output;
        let workspace = first_owner.placement.workspace;
        let center = |s: &Session, expected| gray(s, 320, 240, expected);
        for (i, code) in [125, 42, 50, 50, 42, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 3, 10 + i as u32));
        }
        let rejected = wait(session, 0).await;
        center(session, 185);
        assert!(session.fail(rejected));
        let retry = wait(session, 0).await;
        center(session, 185);
        assert_eq!(
            session.displayed_workspace(head),
            Some((workspace, Mode::Scroll, false))
        );
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        let monocle = Some((workspace, Mode::Monocle, false));
        assert_eq!(session.displayed_workspace(head), monocle);
        assert_eq!(
            session.workspace_keyboard(),
            Some((head, Some(second_owner)))
        );

        // Super+Right wraps to the hidden first client. Neither submission
        // nor rejection of its image may grant it a keyboard enter.
        for (i, code) in [125, 106, 106, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 2, 20 + i as u32));
        }
        let rejected = wait(session, 0).await;
        center(session, 73);
        assert_ne!(
            session.workspace_keyboard(),
            Some((head, Some(first_owner)))
        );
        assert!(session.fail(rejected));
        let retry = wait(session, 0).await;
        center(session, 73);
        first.focus(session, false);
        assert_eq!(session.displayed_workspace(head), monocle);
        assert_ne!(
            session.workspace_keyboard(),
            Some((head, Some(first_owner)))
        );
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        first.focus(session, true);
        assert_eq!(
            session.workspace_keyboard(),
            Some((head, Some(first_owner)))
        );
        assert_eq!(session.displayed_workspace(head), monocle);
    });
}

async fn before_deck_return(session: &mut Session) -> [Tile; 3] {
    use crate::keyboard::Action;
    let [mut master, mut saved] = columns(session).await;
    layout_shortcut(session, 57, 10);
    settle(session).await;
    session.state.shortcut(Action::ToggleDeck, None);
    settle(session).await;
    let mut last = Tile::map(session, 220).await;
    last.focus(session, true);
    assert_eq!(session.displayed_tab(last.owner), Some((2, 2)));
    layout_shortcut(session, 108, 20);
    settle(session).await;
    saved.focus(session, true);
    assert_eq!(session.displayed_tab(saved.owner), Some((1, 2)));

    // In master-stack visit the master and then the lower stack tile.
    // On return the latter will be hidden. Neither survivor gets input
    // just because the renderer has already drawn the new scene.
    layout_shortcut(session, 57, 24);
    settle(session).await;
    layout_shortcut(session, 105, 28);
    settle(session).await;
    master.focus(session, true);
    session.input(TestInput::Motion(480., 360., 32));
    session.input(TestInput::Button(0x110, true, 33));
    session.input(TestInput::Button(0x110, false, 34));
    settle(session).await;
    last.focus(session, true);
    master.focus(session, false);
    saved.focus(session, false);
    [master, saved, last]
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn deck_return_unplugged_during_a_flip_restores_input_on_the_new_receipt() {
    use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};

    use crate::keyboard::Action;

    run(2, State::enable_desktop, async |session| {
        let [mut master, mut saved, mut last] = before_deck_return(session).await;
        let home = saved.owner.placement.workspace;
        session.state.shortcut(Action::ToggleDeck, None);
        let _held = wait(session, 0).await;
        assert_eq!(
            session.displayed_workspace(saved.owner.output),
            Some((home, Mode::Master, false))
        );
        session.input(TestInput::RemoveOutput(0));
        settle(session).await;
        last.focus(session, false);
        saved.focus(session, false);
        let fresh = session.workspace_replug(0).unwrap();
        assert_ne!(fresh, saved.owner.output);
        let accepted = wait(session, 0).await;
        saved.focus(session, false);
        assert!(session.flip(accepted, session.state.started.elapsed(), accepted.frame));
        settle(session).await;
        assert_eq!(
            session.displayed_workspace(fresh),
            Some((home, Mode::Deck, false))
        );
        saved.focus(session, true);
        saved.app.keys.clear();
        session.input(TestInput::Key(30, true, 40));
        session.input(TestInput::Key(30, false, 41));
        saved.focus(session, true);
        assert_eq!(saved.app.keys, [(30, Pressed), (30, Released)]);
        master.focus(session, false);
        last.focus(session, false);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn returning_to_deck_waits_for_the_saved_tab_instead_of_the_last_raised_master() {
    use crate::keyboard::Action;

    render_desktop(async |session| {
        let [mut master, mut saved, mut last] = before_deck_return(session).await;
        let edges = master.app.focus_edges;
        session.state.shortcut(Action::ToggleDeck, None);
        let rejected = wait(session, 0).await;
        gray(session, 160, 240, 73);
        gray(session, 480, 240, 185);
        assert!(session.fail(rejected));
        let retry = wait(session, 0).await;
        saved.focus(session, false);
        master.focus(session, false);
        let home = saved.owner.placement.workspace;
        let head = saved.owner.output;
        assert_eq!(
            session.displayed_workspace(head),
            Some((home, Mode::Master, false))
        );
        assert_eq!(session.displayed_tab(saved.owner), None);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(
            session.displayed_workspace(head),
            Some((home, Mode::Deck, false))
        );
        assert_eq!(session.displayed_tab(saved.owner), Some((1, 2)));
        last.focus(session, false);
        saved.focus(session, true);
        master.focus(session, false);
        assert_eq!(master.app.focus_edges, edges);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn deck_return_remembers_the_master_given_input_after_a_tab_closes() {
    use crate::keyboard::Action;

    render_desktop(async |session| {
        let [mut master, mut first] = columns(session).await;
        layout_shortcut(session, 57, 10);
        settle(session).await;
        session.state.shortcut(Action::ToggleDeck, None);
        settle(session).await;
        let mut middle = Tile::map(session, 220).await;
        let mut last = Tile::map(session, 130).await;
        for (time, key) in [(20, 103), (24, 105), (28, 106)] {
            layout_shortcut(session, key, time);
            settle(session).await;
        }
        middle.focus(session, true);
        middle.app.toplevel.take().unwrap().destroy();
        middle.conn.flush().unwrap();
        settle(session).await;
        // The next slot is visible, but the master was the last survivor
        // raised. Keyboard history must not follow a structural successor.
        master.focus(session, true);
        last.focus(session, false);
        assert_eq!(session.displayed_tab(last.owner), Some((2, 2)));
        layout_shortcut(session, 57, 32);
        settle(session).await;
        session.input(TestInput::Motion(480., 120., 36));
        session.input(TestInput::Button(0x110, true, 37));
        session.input(TestInput::Button(0x110, false, 38));
        settle(session).await;
        first.focus(session, true);
        session.state.shortcut(Action::ToggleDeck, None);
        settle(session).await;
        first.focus(session, false);
        master.focus(session, true);
        last.focus(session, false);
        assert_eq!(session.displayed_tab(last.owner), Some((2, 2)));
    });
}

fn layout_shortcut(s: &mut Session, key: u32, time: u32) {
    for (i, code) in [125, key, key, 125].into_iter().enumerate() {
        s.input(TestInput::Key(code, i < 2, time + i as u32));
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_split_toggles_keep_the_presented_layout_and_selected_tab() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        for (time, key) in [(10, 26), (14, 15)] {
            layout_shortcut(session, key, time);
            settle(session).await;
        }

        let owner = second.owner;
        let head = owner.output;
        let home = owner.placement.workspace;
        let edges = [first.app.focus_edges, second.app.focus_edges];
        let mut confirmed = |s: &mut Session, mode| {
            first.focus(s, false);
            second.focus(s, true);
            assert_eq!([first.app.focus_edges, second.app.focus_edges], edges);
            assert_eq!(s.workspace_keyboard(), Some((head, Some(owner))));
            assert_eq!(s.displayed_workspace(head), Some((home, mode, false)));
            assert_eq!(s.displayed_tab(first.owner), None);
            assert_eq!(
                s.displayed_tab(owner),
                (mode == Mode::Scroll).then_some((2, 2))
            );
        };
        confirmed(session, Mode::Scroll);
        for (time, key, from, to) in [
            (20, 48, Mode::Scroll, Mode::Split),
            (30, 57, Mode::Split, Mode::Scroll),
        ] {
            layout_shortcut(session, key, time);
            let image = |s: &Session| {
                assert_eq!(
                    s.workspace_scene().unwrap().layout(home).unwrap().mode(),
                    to
                );
                // The tab occupies the first 320-wide column. Split restores
                // both 320px squares centered vertically in their own slots.
                if to == Mode::Split {
                    gray(s, 160, 240, 73);
                    gray(s, 480, 240, 185);
                } else {
                    gray(s, 160, 240, 185);
                    assert!(pixel(s, 0, 480, 240)[0].abs_diff(185) > 1);
                }
            };
            let rejected = wait(session, 0).await;
            image(session);
            confirmed(session, from);
            assert!(session.fail(rejected));
            confirmed(session, from);
            let retry = wait(session, 0).await;
            image(session);
            confirmed(session, from);
            assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
            confirmed(session, to);
            settle(session).await;
            confirmed(session, to);
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn master_width_ignores_a_float_until_retiling_presents() {
    use crate::keyboard::Action;

    render_desktop(async |session| {
        let [first, _middle] = columns(session).await;
        let mut last = Tile::map(session, 220).await;
        plain_tiles(session);
        layout_shortcut(session, 57, 10);
        settle(session).await;
        session.state.shortcut(Action::ToggleFloating, None);
        settle(session).await;
        last.focus(session, true);
        session.state.shortcut(Action::ToggleFloating, None);
        session.state.shortcut(Action::CycleMasterWidth, None);
        settle(session).await;
        let boundary = |s: &Session, x| s.state.workspace_target_at((x, 240.).into());
        assert_ne!(boundary(session, 380.), Some(first.owner));
        session.state.shortcut(Action::CycleMasterWidth, None);
        settle(session).await;
        assert_eq!(boundary(session, 380.), Some(first.owner));
        last.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_master_demotion_does_not_turn_the_old_tab_into_a_background_click() {
    use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
    use yambaru_core::control::Transfer;

    use crate::keyboard::Action;

    for preview in [false, true] {
        run(
            if preview { 2 } else { 1 },
            State::enable_desktop,
            async |session| {
                let [_first, mut owner] = columns(session).await;
                session.state.shortcut(Action::ToggleDeck, None);
                settle(session).await;
                let mut last = Tile::map(session, 220).await;
                layout_shortcut(session, 108, 10);
                settle(session).await;
                session.state.shortcut(Action::IncreaseMasterCount, None);
                settle(session).await;
                if preview {
                    // A preview still takes compositor clicks over a hole in
                    // the app's input region. Its owner is on a different
                    // output.
                    let mut client = Client::default();
                    let mut queue = last.conn.new_event_queue();
                    let qh = queue.handle();
                    last.conn.display().get_registry(&qh, ());
                    sync(session, &last.conn, &mut queue, &mut client);
                    let empty = client.compositor.as_ref().unwrap().create_region(&qh, ());
                    last.root.set_input_region(Some(&empty));
                    last.root.commit();
                    sync(session, &last.conn, &mut queue, &mut client);
                    let output = session.workspace_output(1).unwrap();
                    let workspace = session
                        .workspace_scene()
                        .unwrap()
                        .desktop()
                        .active(output)
                        .unwrap();
                    let window = last.owner.placement.window;
                    session
                        .workspace_subscribe(workspace, "shared", Subscription::Saved)
                        .unwrap();
                    session.workspace_share(window, "shared").unwrap();
                    settle(session).await;
                    let other = Owner {
                        output,
                        placement: yambaru_core::Placement { window, workspace },
                    };
                    assert_eq!(session.workspace_focus(other).unwrap(), Transfer::Applied);
                    settle(session).await;
                    assert_eq!(
                        session.workspace_focus(owner.owner).unwrap(),
                        Transfer::Applied
                    );
                    settle(session).await;
                    assert_eq!(session.displayed_role(last.owner), Some(Role::Preview));
                }
                owner.focus(session, true);
                let edges = owner.app.focus_edges;
                let mut pointer = last.pointer();
                session.input(TestInput::Motion(480., 240., 20));
                settle(session).await;
                let at = (480., 240.).into();
                assert_eq!(session.state.workspace_target_at(at), Some(last.owner));
                session.state.shortcut(Action::DecreaseMasterCount, None);
                let rejected = wait(session, 0).await;
                assert!(session.fail(rejected));
                let retry = wait(session, 0).await;
                owner.app.keys.clear();
                session.input(TestInput::Button(0x110, true, 21));
                session.input(TestInput::Button(0x110, false, 22));
                session.input(TestInput::Key(30, true, 23));
                session.input(TestInput::Key(30, false, 24));
                owner.focus(session, true);
                last.focus(session, false);
                assert_eq!(owner.app.keys, [(30, Pressed), (30, Released)]);
                let mut buttons = Buttons::default();
                pointer.dispatch_pending(&mut buttons).unwrap();
                assert!(buttons.0.is_empty());
                assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
                settle(session).await;
                assert_eq!(session.state.workspace_target_at(at), Some(owner.owner));
                owner.focus(session, true);
                assert_eq!(owner.app.focus_edges, edges);
            },
        );
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn split_rotation_does_not_block_an_independent_floating_resize() {
    use yambaru_core::geometry::{Point, Rect, Size};

    use crate::keyboard::Action;

    render_desktop(async |session| {
        let [_first, second] = columns(session).await;
        layout_shortcut(session, 48, 10);
        settle(session).await;
        let float = Tile::map(session, 220).await;
        session
            .workspace_float(
                float.owner.placement,
                Some(Rect {
                    origin: Point { x: 240, y: 160 },
                    size: Size::new(160, 160).unwrap(),
                }),
            )
            .unwrap();
        settle(session).await;
        session.workspace_focus(second.owner).unwrap();
        settle(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                style: Style::default(),
            })
            .unwrap();
        session.input(TestInput::Motion(391., 240., 20));
        settle(session).await;
        session.state.shortcut(Action::RotateSplit, None);
        let moving = wait(session, 0).await;
        assert!(session.flip(moving, session.state.started.elapsed(), moving.frame));
        assert_eq!(session.workspace_scene_active(0), Some(true));
        assert_eq!(
            session.state.workspace_target_at((391., 240.).into()),
            Some(float.owner)
        );
        session.input(TestInput::Key(125, true, 21));
        session.input(TestInput::Button(0x111, true, 22));
        assert!(session.state.drag_active());
        session.input(TestInput::Motion(430., 240., 23));
        session.input(TestInput::Button(0x111, false, 24));
        session.input(TestInput::Key(125, false, 25));
        settle(session).await;
        session.workspace_time(Duration::from_millis(220)).unwrap();
        settle(session).await;
        assert_eq!(
            session.state.workspace_target_at((410., 240.).into()),
            Some(float.owner)
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn master_resize_waits_for_the_divider_even_if_the_clicked_tile_never_moves() {
    use crate::keyboard::Action;

    render_desktop(async |session| {
        let [first, _middle] = columns(session).await;
        let _last = Tile::map(session, 220).await;
        first.app.toplevel.as_ref().unwrap().set_max_size(300, 100);
        first.root.commit();
        first.conn.flush().unwrap();
        layout_shortcut(session, 57, 10);
        settle(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                style: Style {
                    inactive_dim: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        session.input(TestInput::Motion(150., 50., 20));
        settle(session).await;
        session.state.shortcut(Action::IncreaseMasterCount, None);
        let moving = wait(session, 0).await;
        assert!(session.flip(moving, session.state.started.elapsed(), moving.frame));
        assert_eq!(session.workspace_scene_active(0), Some(true));
        let resize = |s: &mut Session, time, allowed| {
            assert_eq!(
                s.state.workspace_target_at((150., 50.).into()),
                Some(first.owner)
            );
            s.input(TestInput::Key(125, true, time));
            s.input(TestInput::Button(0x111, true, time + 1));
            assert_eq!(s.state.drag_active(), allowed);
            s.input(TestInput::Button(0x111, false, time + 2));
            s.input(TestInput::Key(125, false, time + 3));
        };
        resize(session, 30, false);
        settle(session).await;
        session.workspace_time(Duration::from_millis(200)).unwrap();
        settle(session).await;
        resize(session, 40, true);
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_master_edits_cannot_navigate_or_resize_the_unseen_partition() {
    use crate::keyboard::Action;

    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        let mut last = Tile::map(session, 220).await;
        plain_tiles(session);
        layout_shortcut(session, 57, 10);
        settle(session).await;
        let owner = last.owner;
        let hits = |s: &Session| {
            [(160., 360.), (480., 120.)].map(|at| s.state.workspace_target_at(at.into()))
        };
        let before = [Some(first.owner), Some(second.owner)];
        assert_eq!(hits(session), before);
        last.focus(session, true);
        let edges = last.app.focus_edges;

        session.state.shortcut(Action::IncreaseMasterCount, None);
        // Even commands from one input batch cannot edit the proposed
        // divider again before a successful replacement.
        session.state.shortcut(Action::CycleMasterWidth, None);
        let proposed = |s: &Session| {
            gray(s, 160, 360, 185);
            gray(s, 321, 240, 220);
            assert_eq!(hits(s), before);
            assert_eq!(s.workspace_keyboard(), Some((owner.output, Some(owner))));
        };
        let rejected = wait(session, 0).await;
        proposed(session);
        layout_shortcut(session, 105, 20);
        assert!(session.fail(rejected));
        last.focus(session, true);
        session.state.shortcut(Action::DecreaseMasterCount, None);
        let retry = wait(session, 0).await;
        proposed(session);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(hits(session), [Some(second.owner), Some(owner)]);
        last.focus(session, true);
        assert_eq!(last.app.focus_edges, edges);
        session.input(TestInput::Motion(160., 360., 30));
        session.input(TestInput::Button(0x110, true, 31));
        session.input(TestInput::Button(0x110, false, 32));
        settle(session).await;
        last.focus(session, false);
        first.focus(session, false);
        second.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_split_edits_keep_arrows_and_clicks_on_the_presented_fork() {
    use wl_pointer::ButtonState::{Pressed, Released};

    render_desktop(async |session| {
        let mut tiles = columns(session).await;
        let [a, b] = tiles.each_ref().map(|tile| tile.owner);
        let edges = tiles.each_ref().map(|tile| tile.app.focus_edges);
        let mut pointers = tiles.each_ref().map(Tile::pointer);
        plain_tiles(session);
        layout_shortcut(session, 48, 10);
        settle(session).await;

        let mut confirmed = |s: &mut Session, owner, changes: usize, clicked| {
            assert_eq!(
                s.displayed_workspace(b.output),
                Some((b.placement.workspace, Mode::Split, false))
            );
            assert_eq!(s.workspace_keyboard(), Some((b.output, Some(owner))));
            for ((tile, pointer), baseline) in tiles.iter_mut().zip(&mut pointers).zip(edges) {
                assert_eq!(s.displayed_tab(tile.owner), None);
                // The keyboard round trip reads the pointer queue on the
                // same connection, including both edges of any click.
                tile.focus(s, tile.owner == owner);
                assert_eq!(tile.app.focus_edges, baseline + changes);
                let mut buttons = Buttons::default();
                pointer.dispatch_pending(&mut buttons).unwrap();
                if clicked == Some(tile.owner) {
                    assert_eq!(buttons.0, [Pressed, Released]);
                } else {
                    assert!(buttons.0.is_empty());
                }
            }
        };
        let edit = |s: &mut Session, modifier, time| {
            for (i, code) in [125, modifier, 48, 48, modifier, 125]
                .into_iter()
                .enumerate()
            {
                s.input(TestInput::Key(code, i < 3, time + i as u32));
            }
        };
        let rows = |s: &Session, divider| {
            // Both samples stay inside even the 160px square centered on
            // x=320. The precise boundary distinguishes half from thirds.
            for x in [260, 360] {
                gray(s, x, divider - 1, 73);
                gray(s, x, divider, 185);
            }
        };
        let click = |s: &mut Session, time| {
            s.input(TestInput::Motion(380., 120., time));
            s.input(TestInput::Button(0x110, true, time + 1));
            s.input(TestInput::Button(0x110, false, time + 2));
        };
        confirmed(session, b, 0, None);
        edit(session, 42, 20);
        let rejected = wait(session, 0).await;
        rows(session, 240);
        gray(session, 380, 120, 73);
        // Only the proposed rotation puts A above B and under this point.
        // Neither an arrow nor a real client press may use that image yet.
        layout_shortcut(session, 103, 30);
        confirmed(session, b, 0, None);
        click(session, 34);
        confirmed(session, b, 0, Some(b));
        assert!(session.fail(rejected));
        confirmed(session, b, 0, None);
        let retry = wait(session, 0).await;
        rows(session, 240);
        confirmed(session, b, 0, None);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        confirmed(session, b, 0, None);
        click(session, 40);
        confirmed(session, a, 1, Some(a));
        layout_shortcut(session, 108, 44);
        settle(session).await;
        confirmed(session, b, 2, None);

        // Growing B to two thirds moves this hit from A to B without
        // changing the mode, the keyboard owner or either client buffer.
        let hit = |s: &Session| s.state.workspace_target_at((320., 200.).into());
        edit(session, 29, 50);
        let rejected = wait(session, 0).await;
        rows(session, 160);
        assert_eq!(hit(session), Some(a));
        confirmed(session, b, 2, None);
        assert!(session.fail(rejected));
        assert_eq!(hit(session), Some(a));
        let retry = wait(session, 0).await;
        rows(session, 160);
        assert_eq!(hit(session), Some(a));
        confirmed(session, b, 2, None);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        assert_eq!(hit(session), Some(b));
        confirmed(session, b, 2, None);
        layout_shortcut(session, 103, 60);
        settle(session).await;
        confirmed(session, a, 3, None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn split_arrows_wait_for_the_rotated_tiles_not_just_the_first_flip() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        layout_shortcut(session, 48, 10);
        settle(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                style: Style {
                    inactive_dim: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        settle(session).await;
        for (i, code) in [125, 42, 48, 48, 42, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 3, 20 + i as u32));
        }
        let turn = wait(session, 0).await;
        gray(session, 160, 240, 73);
        gray(session, 480, 240, 185);
        assert!(session.flip(turn, session.state.started.elapsed(), turn.frame));
        assert_eq!(session.workspace_scene_active(0), Some(true));
        layout_shortcut(session, 103, 30);
        // Focus round trips can admit a second frame at the old pose on
        // a slow device. Retire it before requesting the final sample.
        settle(session).await;
        first.focus(session, false);
        second.focus(session, true);
        session.workspace_time(Duration::from_millis(200)).unwrap();
        let done = wait(session, 0).await;
        gray(session, 320, 120, 73);
        gray(session, 320, 360, 185);
        assert!(session.flip(done, session.state.started.elapsed(), done.frame));
        layout_shortcut(session, 103, 34);
        settle(session).await;
        first.focus(session, true);
        second.focus(session, false);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn split_insertion_follows_the_visible_survivor_after_close() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        layout_shortcut(session, 48, 10);
        settle(session).await;
        let mut third = Tile::map(session, 220).await;
        third.focus(session, true);
        for (time, x, y) in [(20, 160., 240.), (25, 480., 120.)] {
            session.input(TestInput::Motion(x, y, time));
            session.input(TestInput::Button(0x110, true, time + 1));
            session.input(TestInput::Button(0x110, false, time + 2));
            settle(session).await;
        }
        second.focus(session, true);
        second.app.toplevel.take().unwrap().destroy();
        second.conn.flush().unwrap();
        settle(session).await;
        first.focus(session, true);
        third.focus(session, false);
        let mut fourth = Tile::map(session, 155).await;
        fourth.focus(session, true);
        let at = |x, y| session.state.workspace_target_at((x, y).into());
        assert_eq!(at(160., 120.), Some(first.owner));
        assert_eq!(at(160., 360.), Some(fourth.owner));
        assert_eq!(at(480., 240.), Some(third.owner));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn split_insertion_follows_the_confirmed_owner_after_minimize() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        for (time, key) in [(10, 48), (14, 35)] {
            layout_shortcut(session, key, time);
            settle(session).await;
        }
        second.focus(session, false);
        first.focus(session, true);
        let mut third = Tile::map(session, 220).await;
        first.focus(session, false);
        third.focus(session, true);
        let at = |x, y| session.state.workspace_target_at((x, y).into());
        assert_eq!(at(320., 120.), Some(first.owner));
        assert_eq!(at(320., 360.), Some(third.owner));
        layout_shortcut(session, 103, 18);
        settle(session).await;
        third.focus(session, false);
        first.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_vertical_toggles_keep_the_presented_strip_and_keyboard_owner() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        let owner = second.owner;
        let confirmed = |s: &Session, mode| {
            assert_eq!(
                s.displayed_workspace(owner.output),
                Some((owner.placement.workspace, mode, false))
            );
            assert_eq!(s.workspace_keyboard(), Some((owner.output, Some(owner))));
        };

        let edges = [first.app.focus_edges, second.app.focus_edges];
        for (time, from, to, arrow) in [
            (10, Mode::Scroll, Mode::Vertical, 103),
            (30, Mode::Vertical, Mode::Scroll, 105),
        ] {
            // Sample inside the aspect-fitted squares on both sides of the
            // old split. Each pair must now belong to the same client.
            let image = |s: &Session| {
                if to == Mode::Vertical {
                    for x in [260, 380] {
                        gray(s, x, 120, 73);
                        gray(s, x, 360, 185);
                    }
                } else {
                    for y in [180, 300] {
                        gray(s, 160, y, 73);
                        gray(s, 480, y, 185);
                    }
                }
            };

            layout_shortcut(session, 47, time);
            let rejected = wait(session, 0).await;
            image(session);
            confirmed(session, from);
            // This direction would reach the first tile only in the
            // proposed layout. A transient enter and leave also fails.
            layout_shortcut(session, arrow, time + 4);
            first.focus(session, false);
            second.focus(session, true);
            assert_eq!([first.app.focus_edges, second.app.focus_edges], edges);
            assert!(session.fail(rejected));
            confirmed(session, from);
            let retry = wait(session, 0).await;
            image(session);
            first.focus(session, false);
            second.focus(session, true);
            assert_eq!([first.app.focus_edges, second.app.focus_edges], edges);
            confirmed(session, from);
            assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
            confirmed(session, to);
            settle(session).await;
            first.focus(session, false);
            second.focus(session, true);
            assert_eq!([first.app.focus_edges, second.app.focus_edges], edges);
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_vertical_flip_cancels_a_horizontal_strips_swipe() {
    render_desktop(async |session| {
        let [first, _second] = columns(session).await;
        let owner = first.owner;
        let home = owner.placement.workspace;
        layout_shortcut(session, 47, 10);
        let late = wait(session, 0).await;
        layout_shortcut(session, 47, 14);
        let swipe = |s: &mut Session, phase, time| {
            s.workspace_input(Event::Gesture {
                device: 1,
                kind: Gesture::Swipe,
                phase,
                fingers: 4,
                time,
                owner: InputOwner::Navigation,
            });
        };
        assert!(!session.state.navigation_blocked());
        swipe(session, Phase::Begin, 18);
        assert!(session.state.navigation_blocked());
        assert!(session.flip(late, session.state.started.elapsed(), late.frame));
        assert_eq!(
            session.displayed_workspace(owner.output),
            Some((home, Mode::Vertical, false))
        );
        assert!(!session.state.navigation_blocked());
        swipe(
            session,
            Phase::Update {
                delta: (0., -120.),
                scale: 1.,
                rotation: 0.,
            },
            19,
        );
        swipe(session, Phase::End { cancelled: false }, 20);
        settle(session).await;
        assert_eq!(
            session.displayed_workspace(owner.output),
            Some((home, Mode::Scroll, false))
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn returning_to_a_strip_preserves_a_clipped_owner_and_its_saved_tab() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        layout_shortcut(session, 26, 10);
        settle(session).await;
        layout_shortcut(session, 15, 14);
        settle(session).await;
        assert_eq!(session.displayed_tab(second.owner), Some((2, 2)));
        layout_shortcut(session, 47, 18);
        settle(session).await;
        layout_shortcut(session, 103, 22);
        settle(session).await;
        first.focus(session, true);
        second.focus(session, false);

        layout_shortcut(session, 47, 26);
        let returning = wait(session, 0).await;
        gray(session, 160, 240, 185);
        first.focus(session, true);
        second.focus(session, false);
        assert!(session.flip(returning, session.state.started.elapsed(), returning.frame));
        settle(session).await;
        first.focus(session, false);
        second.focus(session, true);
        assert_eq!(session.displayed_tab(second.owner), Some((2, 2)));

        // Unstack and map another column. A pan leaves its rightmost
        // 80 pixels offscreen but the keyboard owner is still reachable.
        layout_shortcut(session, 27, 30);
        settle(session).await;
        let mut third = Tile::map(session, 220).await;
        let home = third.owner.placement.workspace;
        session.workspace_pan(home, -240).unwrap();
        let clipped = async |s: &mut Session| {
            let submitted = wait(s, 0).await;
            gray(s, 380, 240, 185);
            gray(s, 440, 240, 220);
            assert!(s.flip(submitted, s.state.started.elapsed(), submitted.frame));
            settle(s).await;
        };
        clipped(session).await;
        third.focus(session, true);
        layout_shortcut(session, 47, 34);
        settle(session).await;
        layout_shortcut(session, 47, 38);
        clipped(session).await;
        third.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn vertical_insertion_follows_the_visible_owner_on_return() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        for (time, code) in [(10, 47), (14, 103), (18, 47), (22, 106), (26, 47)] {
            layout_shortcut(session, code, time);
            settle(session).await;
        }
        first.focus(session, false);
        second.focus(session, true);
        let mut third = Tile::map(session, 220).await;
        third.focus(session, true);
        layout_shortcut(session, 103, 30);
        settle(session).await;
        third.focus(session, false);
        second.focus(session, true);
        first.focus(session, false);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_tab_flip_can_replace_the_retained_vertical_insertion_point() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        for (time, code) in [(10, 26), (14, 15), (18, 47), (22, 103)] {
            layout_shortcut(session, code, time);
            settle(session).await;
        }
        first.focus(session, true);
        layout_shortcut(session, 47, 26);
        let tab = wait(session, 0).await;
        // A's controller is already withdrawn. Its shortcuts are blocked,
        // but an independent layout request can still supersede this frame.
        let home = first.owner.placement.workspace;
        layout_shortcut(session, 47, 30);
        assert_eq!(
            session
                .workspace_scene()
                .unwrap()
                .layout(home)
                .unwrap()
                .mode(),
            Mode::Scroll
        );
        session.workspace_layout(home, Mode::Vertical).unwrap();
        assert!(session.flip(tab, session.state.started.elapsed(), tab.frame));
        first.focus(session, false);
        second.focus(session, true);
        let edges = second.app.focus_edges;
        settle(session).await;
        second.focus(session, true);
        assert_eq!(second.app.focus_edges, edges);
        assert_eq!(
            session.displayed_workspace(second.owner.output),
            Some((second.owner.placement.workspace, Mode::Vertical, false))
        );

        let mut third = Tile::map(session, 220).await;
        third.focus(session, true);
        layout_shortcut(session, 103, 34);
        settle(session).await;
        second.focus(session, true);
        first.focus(session, false);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn closing_a_full_band_during_tab_restoration_recovers_only_after_the_flip() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        for (time, code) in [(10, 26), (14, 15), (18, 47), (22, 103), (26, 17)] {
            layout_shortcut(session, code, time);
            settle(session).await;
        }
        first.focus(session, true);
        second.focus(session, false);
        assert_eq!(session.displayed_role(second.owner), None);

        layout_shortcut(session, 47, 30);
        let held = wait(session, 0).await;
        gray(session, 160, 240, 185);
        first.app.toplevel.take().unwrap().destroy();
        first.conn.flush().unwrap();
        second.focus(session, false);
        assert!(session.flip(held, session.state.started.elapsed(), held.frame));
        settle(session).await;
        second.focus(session, true);
        assert_eq!(session.displayed_tab(second.owner), None);
        assert_eq!(
            session.workspace_keyboard(),
            Some((second.owner.output, Some(second.owner)))
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_tab_entry_cannot_reuse_a_split_or_strand_a_closing_destination() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        layout_shortcut(session, 26, 10);
        settle(session).await;
        let mut third = Tile::map(session, 220).await;
        layout_shortcut(session, 26, 20);
        settle(session).await;
        third.focus(session, true);
        layout_shortcut(session, 15, 30);
        let entry = wait(session, 0).await;
        gray(session, 160, 240, 220);
        assert!(session.fail(entry));

        // The first row is present in the old split. Its first image as a
        // selected tab must still land before the keyboard can follow.
        layout_shortcut(session, 108, 40);
        let first_tab = wait(session, 0).await;
        gray(session, 160, 240, 73);
        first.focus(session, false);
        assert_eq!(session.displayed_tab(first.owner), None);
        assert!(session.flip(first_tab, session.state.started.elapsed(), first_tab.frame));
        settle(session).await;
        first.focus(session, true);
        assert_eq!(session.displayed_tab(first.owner), Some((1, 3)));

        layout_shortcut(session, 108, 50);
        let next = wait(session, 0).await;
        gray(session, 160, 240, 185);
        second.focus(session, false);
        assert!(session.fail(next));
        second.app.toplevel.take().unwrap().destroy();
        second.conn.flush().unwrap();
        let survivor = wait(session, 0).await;
        gray(session, 160, 240, 220);
        third.focus(session, false);
        assert!(session.flip(survivor, session.state.started.elapsed(), survivor.frame));
        third.focus(session, true);
        first.focus(session, false);
        assert_eq!(session.displayed_tab(third.owner), Some((2, 2)));
        settle(session).await;

        // Now close the still-presented outgoing role while the next
        // selection is in flight. Losing it must not cancel the handoff.
        layout_shortcut(session, 108, 60);
        let held = wait(session, 0).await;
        gray(session, 160, 240, 73);
        third.app.toplevel.take().unwrap().destroy();
        third.conn.flush().unwrap();
        first.focus(session, false);
        assert!(session.flip(held, session.state.started.elapsed(), held.frame));
        settle(session).await;
        first.focus(session, true);
        assert_eq!(session.displayed_tab(first.owner), None);
        assert_eq!(
            session.workspace_keyboard(),
            Some((first.owner.output, Some(first.owner)))
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_tab_frames_cannot_publish_selection_or_focus() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        plain_tiles(session);
        let owners = [first.owner, second.owner];
        let tabs = |s: &Session| owners.map(|owner| s.displayed_tab(owner));
        let column = |s: &Session, top, bottom| {
            // The 64x64 buffers are aspect-fitted into their slots. Sample
            // opaque content on each side of the split, not the letterbox.
            for x in [100, 219] {
                gray(s, x, 100, top);
                gray(s, x, 159, top);
                gray(s, x, 160, bottom);
                gray(s, x, 379, bottom);
            }
            for y in [159, 160] {
                let outside = pixel(s, 0, 320, y);
                assert!(outside[0].abs_diff(73) > 1 && outside[0].abs_diff(185) > 1);
            }
        };

        layout_shortcut(session, 26, 10);
        settle(session).await;
        // Give the lower row a non-default height before hiding its sibling.
        for (i, code) in [125, 42, 19, 19, 42, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 3, 20 + i as u32));
        }
        let split = wait(session, 0).await;
        column(session, 73, 185);
        assert!(session.flip(split, session.state.started.elapsed(), split.frame));
        settle(session).await;
        assert_eq!(tabs(session), [None, None]);

        layout_shortcut(session, 15, 30);
        let rejected = wait(session, 0).await;
        column(session, 185, 185);
        assert_eq!(tabs(session), [None, None]);
        assert!(session.fail(rejected));
        let retry = wait(session, 0).await;
        column(session, 185, 185);
        assert_eq!(tabs(session), [None, None]);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        let selected = [None, Some((2, 2))];
        assert_eq!(tabs(session), selected);
        first.focus(session, false);
        second.focus(session, true);

        // Super+Down wraps to the first row. Check the submitted image and
        // the first client's keyboard independently on both attempts.
        layout_shortcut(session, 108, 40);
        let rejected = wait(session, 0).await;
        column(session, 73, 73);
        first.focus(session, false);
        assert_eq!(tabs(session), selected);
        assert!(session.fail(rejected));
        assert_eq!(tabs(session), selected);
        let retry = wait(session, 0).await;
        column(session, 73, 73);
        first.focus(session, false);
        assert_eq!(tabs(session), selected);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        assert_eq!(tabs(session), [Some((1, 2)), None]);
        first.focus(session, true);
        second.focus(session, false);
        settle(session).await;

        layout_shortcut(session, 15, 50);
        let restored = wait(session, 0).await;
        column(session, 73, 185);
        assert_eq!(tabs(session), [Some((1, 2)), None]);
        assert!(session.flip(restored, session.state.started.elapsed(), restored.frame));
        settle(session).await;
        assert_eq!(tabs(session), [None, None]);
        first.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unanswered_resize_gates_only_the_affected_head() {
    exercise(async |session| {
        let view = |s: &Session, head| {
            let output = s.workspace_output(head).unwrap();
            s.workspace_scene().unwrap().views(output).next().unwrap()
        };
        let left = view(session, 0);
        let right = view(session, 1);
        let fit = |s: &Session| {
            s.workspace_surface(left.target.placement.window)
                .unwrap()
                .displayed(left.target.output)
                .unwrap()
                .fit()
        };
        let original = fit(session);
        let mut slot = left.slot;
        slot.origin.x = if slot.origin.x == 0 { 160 } else { 0 };
        session
            .workspace_float(left.target.placement, Some(slot))
            .unwrap();
        settle(session).await;
        assert_eq!(session.workspace_scene_active(0), Some(true));
        assert_eq!(fit(session), original);
        // Both heads are eligible for a new display frame. Hold the second
        // real XDG configure unanswered, with the first motion already due.
        let next = session
            .gpu
            .as_ref()
            .unwrap()
            .heads
            .iter()
            .map(|h| h.next)
            .max()
            .unwrap();
        sleep_until(next).await;
        session.workspace_time(Duration::from_millis(100)).unwrap();
        session
            .workspace_layout(right.target.placement.workspace, Mode::Master)
            .unwrap();
        session.dispatch().unwrap();
        let cap = session
            .state
            .workspace_barrier_for(1)
            .expect("unanswered resize");
        assert!(session.state.head(0).queued.workspace.is_some());
        assert!(session.state.head(1).queued.workspace.is_none());
        assert_eq!(session.gpu.as_ref().unwrap().heads[1].deadline(), Some(cap));
        assert_eq!(fit(session), original);
        let target = wait(session, 0).await;
        assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        assert_ne!(fit(session), original);
        settle(session).await;
        assert!(session.reset_metrics());
        assert_eq!(session.deadline(), None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn passive_receipts_follow_only_visible_or_authority_changes() {
    exercise(async |session| {
        session.input(TestInput::Motion(170., 120., 1));
        session.input(TestInput::Key(125, true, 2));
        session.input(TestInput::Key(24, true, 3));
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
        // First remove the old cursor from the overview. A subsequent motion
        // wholly within the other head must not admit a new overview image.
        session.input(TestInput::Motion(750., 120., 4));
        settle(session).await;
        let overview = session.last_flip(0).unwrap().0;
        let other = session.last_flip(1).unwrap().0;
        session.input(TestInput::Motion(850., 120., 5));
        settle(session).await;
        assert_eq!(session.last_flip(0).unwrap().0, overview);
        assert_ne!(session.last_flip(1).unwrap().0, other);

        // A genuine selection change dirties the passive card stack without
        // conferring keyboard or hit authority on the thumbnail.
        session.workspace_input(Event::Axis {
            device: 5,
            frame: AxisFrame::new(6)
                .source(AxisSource::Finger)
                .value(Axis::Vertical, 48.),
        });
        let changed = wait(session, 0).await;
        assert_eq!(session.last_flip(0).unwrap().0, overview);
        assert!(session.flip(changed, session.state.started.elapsed(), changed.frame));
        assert_ne!(changed, overview);
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
    });
}
