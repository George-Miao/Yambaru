use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use wayland_client::protocol::{wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, Event, ZwlrLayerSurfaceV1,
};
use wayland_server::ListeningSocket;
use yambaru_color::Kind;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_render::effects::Program;

use super::{Client, Session, TestInput, attach, export, pixel, sync, wait, workspace};
use crate::keyboard::Profile;
use crate::session::Target;
use crate::session::tests::receive;
use crate::{GraphicsConfig, WorkspaceMode};

pub(super) type Shell = ZwlrLayerShellV1;

delegate_noop!(Client: ignore ZwlrLayerShellV1);

impl Dispatch<ZwlrLayerSurfaceV1, [u32; 2]> for Client {
    fn event(
        _: &mut Self,
        role: &ZwlrLayerSurfaceV1,
        event: Event,
        size: &[u32; 2],
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Event::Configure {
            serial,
            width,
            height,
        } = event
        else {
            panic!("unexpected shell closure");
        };
        assert_eq!([width, height], *size);
        role.ack_configure(serial);
    }
}

struct Peer {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
}

struct Panel {
    surface: wl_surface::WlSurface,
    role: ZwlrLayerSurfaceV1,
    size: [u32; 2],
}

impl Peer {
    fn new(session: &mut Session) -> Self {
        let (server, peer) = UnixStream::pair().unwrap();
        session.admit_shell(server).unwrap();
        let conn = Connection::from_socket(peer).unwrap();
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        let mut peer = Self {
            conn,
            queue,
            client: Client::default(),
        };
        peer.sync(session);
        peer
    }

    fn sync(&mut self, session: &mut Session) -> Vec<(u32, u32)> {
        sync(session, &self.conn, &mut self.queue, &mut self.client)
    }

    fn panel(&self, layer: Layer, size: [u32; 2]) -> Panel {
        let qh = self.queue.handle();
        let surface = self
            .client
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let role = self.client.shell.as_ref().unwrap().get_layer_surface(
            &surface,
            None,
            layer,
            "test-panel".into(),
            &qh,
            size,
        );
        role.set_anchor(Anchor::Top | Anchor::Left);
        role.set_size(size[0], size[1]);
        surface.commit();
        Panel {
            surface,
            role,
            size,
        }
    }

    fn map(&self, panel: &Panel, bgra: [u8; 4], id: u32) {
        self.paint(panel, bgra, Some(id));
    }

    fn paint(&self, panel: &Panel, bgra: [u8; 4], feedback: Option<u32>) {
        self.attach(&panel.surface, panel.size, bgra, feedback);
    }

    fn attach(
        &self,
        surface: &wl_surface::WlSurface,
        size: [u32; 2],
        bgra: [u8; 4],
        feedback: Option<u32>,
    ) {
        let qh = self.queue.handle();
        let [w, h] = size.map(|v| v as i32);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bgra.repeat((w * h) as usize)).unwrap();
        let pool = self
            .client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), w * h * 4, &qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, w, h);
        if let Some(id) = feedback {
            surface.frame(&qh, id);
            self.client
                .presentation
                .as_ref()
                .unwrap()
                .feedback(surface, &qh, id);
        }
        surface.commit();
        buffer.destroy();
        pool.destroy();
    }
}

async fn capture(session: &mut Session) -> Vec<u8> {
    session.fixture_export(0).unwrap();
    export::ready(session).await;
    session.take_export().unwrap().unwrap().bgra
}

const BLUE: [u8; 4] = [255, 0, 0, 255];
const RED: [u8; 4] = [0, 0, 255, 255];

pub(super) fn wallpaper(session: &mut Session) -> impl FnMut(&mut Session, u8) + use<> {
    let mut shell = Peer::new(session);
    let panel = shell.panel(Layer::Background, [640, 480]);
    shell.sync(session);
    move |session, gray| {
        shell.paint(&panel, [gray, gray, gray, 255], None);
        shell.sync(session);
    }
}

pub(super) fn exclusive_panel(session: &mut Session) -> impl FnMut(&mut Session, u8) + use<> {
    let mut shell = Peer::new(session);
    let panel = shell.panel(Layer::Top, [640, 32]);
    shell.sync(session);
    panel
        .role
        .set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
    panel.role.set_exclusive_zone(32);
    move |session, gray| {
        shell.paint(&panel, [gray, gray, gray, 255], None);
        shell.sync(session);
    }
}

pub(super) fn keyboard_panel(session: &mut Session) -> impl FnOnce(&mut Session) + use<> {
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;
    let mut shell = Peer::new(session);
    let panel = shell.panel(Layer::Top, [100, 64]);
    shell.sync(session);
    panel.role.set_margin(208, 0, 0, 350);
    panel
        .role
        .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    shell.paint(&panel, RED, None);
    shell.sync(session);
    move |session| {
        panel.role.destroy();
        panel.surface.destroy();
        shell.sync(session);
    }
}

pub(super) fn overlay(
    session: &mut Session,
    [left, top]: [i32; 2],
    size: [u32; 2],
) -> impl FnOnce(&mut Session) + use<> {
    let mut shell = Peer::new(session);
    let panel = shell.panel(Layer::Overlay, size);
    shell.sync(session);
    panel.role.set_margin(top, 0, 0, left);
    shell.map(&panel, RED, 1);
    shell.sync(session);
    move |session| {
        panel.role.destroy();
        panel.surface.destroy();
        shell.sync(session);
    }
}
const GREEN: [u8; 4] = [0, 255, 0, 255];

fn assert_primary(pixel: [u8; 4], expected: [u8; 4]) {
    // The ideal opaque SDR primary round-trips to its source codes. As in
    // the color oracle, allow one code per color channel for binary16
    // gamut conversion and Bayer rounding, including near black.
    assert_eq!(pixel[3], 255);
    assert!(
        pixel[..3]
            .iter()
            .zip(expected)
            .all(|(&a, b)| a.abs_diff(b) <= 1),
        "{pixel:?} vs {expected:?}"
    );
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn failed_panel_upload_keeps_its_origin_but_publishes_a_synchronized_grandchild() {
    workspace::render(1, async |session| {
        session.input(TestInput::Motion(580., 410., 1));
        let mut shell = Peer::new(session);
        let panel = shell.panel(Layer::Top, [100, 64]);
        shell.sync(session);
        workspace::settle(session).await;
        let qh = shell.queue.handle();
        let child_of = |parent| {
            let surface = shell
                .client
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&qh, ());
            let role = shell
                .client
                .sub
                .as_ref()
                .unwrap()
                .get_subsurface(&surface, parent, &qh, ());
            role.set_position(32, 0);
            (surface, role)
        };
        let (child, _child_role) = child_of(&panel.surface);
        shell.attach(&child, [64, 64], GREEN, None);
        shell.paint(&panel, RED, None);
        shell.conn.flush().unwrap();
        let initial = wait(session, 0).await;
        assert_primary(pixel(session, 0, 80, 24), GREEN);
        assert!(session.flip(initial, Duration::from_millis(20), initial.frame));

        // The parent's own upload fails. Its direct child still publishes
        // its new stack, which now includes the blue grandchild.
        let (leaf, _role) = child_of(&child);
        shell.attach(&leaf, [32, 64], BLUE, None);
        child.commit();
        panel.role.set_margin(0, 0, 0, 144);
        shell.paint(&panel, GREEN, None);
        shell.conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        session.state.buffers.drop_root_upload_source();
        session.input(TestInput::Motion(500., 410., 2));
        let retained = wait(session, 0).await;
        for (x, expected) in [(16, RED), (48, GREEN), (80, BLUE)] {
            assert_primary(pixel(session, 0, x, 24), expected);
        }
        assert!(session.flip(retained, Duration::from_millis(40), retained.frame));

        // Only a successful commit can move the tree and recolor its root.
        shell.paint(&panel, GREEN, None);
        shell.conn.flush().unwrap();
        let moved = wait(session, 0).await;
        assert_primary(pixel(session, 0, 160, 24), GREEN);
        assert_primary(pixel(session, 0, 224, 24), BLUE);
        assert!(session.flip(moved, Duration::from_millis(60), moved.frame));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn shell_bands_occlude_in_display_order_but_never_reach_capture_or_its_blur() {
    workspace::render(1, async |session| {
        session
            .configure_graphics(GraphicsConfig {
                effect: Some(Program::bundled().unwrap()),
                ..GraphicsConfig::default()
            })
            .unwrap();
        session.fixture_time(500);
        session.input(TestInput::Motion(580., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let _window = attach(session, &file);
        workspace::settle(session).await;
        // Place real output from the ordinary peer outside the glass effect
        // so the pixel comparisons don't depend on a particular shader.
        let output = session.workspace_output(0).unwrap();
        let target = session
            .workspace_scene()
            .unwrap()
            .views(output)
            .next()
            .unwrap()
            .target;
        session
            .workspace_float(
                target.placement,
                Some(Rect {
                    origin: Point { x: 16, y: 16 },
                    size: Size::new(64, 64).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        let before = capture(session).await;
        let mut shell = Peer::new(session);
        let wallpaper = shell.panel(Layer::Background, [640, 480]);
        let panel = shell.panel(Layer::Top, [640, 480]);
        let notice = shell.panel(Layer::Overlay, [640, 480]);
        shell.sync(session);
        shell.map(&wallpaper, BLUE, 1);
        shell.conn.flush().unwrap();
        let target = wait(session, 0).await;
        // The opaque XDG window must survive a later wallpaper commit.
        assert_eq!(pixel(session, 0, 48, 48), [173, 173, 173, 255]);
        assert_eq!(pixel(session, 0, 530, 50), BLUE);
        assert!(session.flip(target, Duration::from_millis(20), 2));
        assert_eq!(shell.sync(session), [(1, 20)]);
        shell.map(&panel, RED, 2);
        shell.map(&notice, GREEN, 3);
        shell.conn.flush().unwrap();
        let target = wait(session, 0).await;
        assert_primary(pixel(session, 0, 300, 200), GREEN);
        assert_primary(pixel(session, 0, 48, 48), GREEN);
        assert!(shell.sync(session).is_empty());
        assert!(session.flip(target, Duration::from_millis(40), 3));
        let mut done = shell.sync(session);
        done.sort_unstable();
        assert_eq!(done, [(2, 40), (3, 40)]);
        assert!(shell.client.feedback.contains(&(3, Some(3))));
        assert!(!shell.client.feedback.iter().any(|&(id, _)| id == 2));
        assert!(capture(session).await == before);

        notice.role.destroy();
        shell.conn.flush().unwrap();
        let reveal = wait(session, 0).await;
        assert_primary(pixel(session, 0, 300, 200), RED);
        assert_primary(pixel(session, 0, 48, 48), RED);
        assert!(session.flip(reveal, Duration::from_millis(60), 4));
        shell.sync(session);
        assert!(shell.client.feedback.contains(&(2, Some(4))));
        assert!(capture(session).await == before);
    });
}

#[test]
fn entirely_clipped_fullscreen_tree_leaves_the_panel_visible_on_pixman() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("panel")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 640,
            height: 480,
        },
        || {},
    )
    .unwrap();
    session.state.enable_desktop().unwrap();
    session
        .state
        .connect_workspace(0, &session.outputs[0].head, "Virtual-1")
        .unwrap();
    session.workspace_time(Duration::ZERO).unwrap();
    session.install_keyboard(Profile::desktop().prepare().unwrap());
    session.input(TestInput::Motion(580., 410., 1));
    let mut white = tempfile::tempfile().unwrap();
    white.write_all(&[255; 16384]).unwrap();
    let _pin = attach(&mut session, &white);
    session.present_workspaces().unwrap();
    let pinned = session.state.focused_target().unwrap().placement;
    for (i, key) in [125, 20, 20, 125].into_iter().enumerate() {
        session.input(TestInput::Key(key, i < 2, 10 + i as u32));
    }
    session.present_workspaces().unwrap();

    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[173; 16384]).unwrap();
    let (conn, queue, app, root) = attach(&mut session, &file);
    session.present_workspaces().unwrap();
    let mut shell = Peer::new(&mut session);
    let panel = shell.panel(Layer::Top, [640, 40]);
    shell.sync(&mut session);
    shell.paint(&panel, RED, None);
    shell.sync(&mut session);
    app.toplevel.as_ref().unwrap().set_fullscreen(None);
    conn.flush().unwrap();
    session.dispatch().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(session.workspace_pixel(0, 96, 15), Some([173; 3]));
    assert_eq!(session.workspace_pixel(0, 320, 240), Some([255; 3]));
    assert!(session.state.fullscreen_presented(0));
    // The small pin leaves the root visible. Filling the output does not,
    // even though this is still the same fullscreen placement and owner.
    for (origin, size, visible) in [((0, 0), (640, 480), false), ((288, 208), (64, 64), true)] {
        session
            .workspace_float(
                pinned,
                Some(Rect {
                    origin: Point {
                        x: origin.0,
                        y: origin.1,
                    },
                    size: Size::new(size.0, size.1).unwrap(),
                }),
            )
            .unwrap();
        session.state.update_workspaces().unwrap();
        session.present_workspaces().unwrap();
        assert_eq!(
            session.workspace_pixel(0, 96, 15),
            Some(if visible { [173; 3] } else { [255; 3] })
        );
        assert_eq!(session.state.fullscreen_presented(0), visible);
    }
    app.crop_tree(&queue.handle(), &root, &file, 96);
    conn.flush().unwrap();
    session.dispatch().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(session.workspace_pixel(0, 96, 15), Some([255, 0, 0]));
    assert_eq!(session.workspace_pixel(0, 320, 240), Some([255; 3]));
    assert!(!session.state.fullscreen_presented(0));

    let notice = shell.panel(Layer::Overlay, [640, 480]);
    shell.sync(&mut session);
    shell.paint(&notice, GREEN, None);
    shell.sync(&mut session);
    session.present_workspaces().unwrap();
    assert_eq!(session.workspace_pixel(0, 320, 240), Some([0, 255, 0]));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_departed_pin_cannot_reveal_fullscreen_before_the_replacement_flips() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(580., 410., 1));
        let mut white = tempfile::tempfile().unwrap();
        white.write_all(&[255; 16384]).unwrap();
        let (pin, _, _, surface) = attach(session, &white);
        workspace::settle(session).await;
        let placement = session.state.focused_target().unwrap().placement;
        for (i, key) in [125, 20, 20, 125].into_iter().enumerate() {
            session.input(TestInput::Key(key, i < 2, 10 + i as u32));
        }
        session
            .workspace_float(
                placement,
                Some(Rect {
                    origin: Point { x: 0, y: 0 },
                    size: Size::new(640, 480).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, _, app, _root) = attach(session, &file);
        workspace::settle(session).await;
        app.toplevel.as_ref().unwrap().set_fullscreen(None);
        conn.flush().unwrap();
        let covered = wait(session, 0).await;
        assert_primary(pixel(session, 0, 320, 240), [255; 4]);
        assert!(session.flip(covered, Duration::from_millis(30), 1));
        assert!(!session.state.fullscreen_presented(0));
        surface.attach(None, 0, 0);
        surface.commit();
        pin.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        assert!(!session.state.fullscreen_presented(0));
        let revealed = wait(session, 0).await;
        assert_primary(pixel(session, 0, 320, 240), [173, 173, 173, 255]);
        assert!(!session.state.fullscreen_presented(0));
        assert!(session.flip(revealed, Duration::from_millis(50), 2));
        assert!(session.state.fullscreen_presented(0));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fullscreen_refresh_rechecks_occlusion_clipping_and_stale_overlays() {
    workspace::render_desktop(async |session| {
        session.input(TestInput::Motion(580., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, queue, app, root) = attach(session, &file);
        workspace::settle(session).await;
        app.toplevel.as_ref().unwrap().set_fullscreen(None);
        conn.flush().unwrap();
        let full = wait(session, 0).await;
        assert!(!session.state.fullscreen_presented(0));
        assert!(session.flip(full, Duration::from_millis(20), 1));
        assert!(session.state.fullscreen_presented(0));

        let mut shell = Peer::new(session);
        let panel = shell.panel(Layer::Overlay, [640, 480]);
        shell.sync(session);
        shell.map(&panel, GREEN, 1);
        shell.conn.flush().unwrap();
        let covered = wait(session, 0).await;
        assert_primary(pixel(session, 0, 300, 200), GREEN);
        assert!(!session.state.fullscreen_presented(0));
        assert!(session.flip(covered, Duration::from_millis(40), 2));
        assert!(!session.state.fullscreen_presented(0));
        shell.map(&panel, BLUE, 2);
        shell.conn.flush().unwrap();
        let stale = wait(session, 0).await;
        panel.role.destroy();
        panel.surface.destroy();
        shell.sync(session);
        assert!(!session.flip(stale, Duration::from_millis(60), 3));
        session.state.withdraw_scanout(0);
        assert!(!session.state.fullscreen_presented(0));
        assert!(session.workspace_status(0).is_none());
        let clear = wait(session, 0).await;
        assert!(!session.state.fullscreen_presented(0));
        assert!(session.flip(clear, Duration::from_millis(80), 4));
        assert!(session.state.fullscreen_presented(0));

        app.crop_tree(&queue.handle(), &root, &file, 96);
        conn.flush().unwrap();
        let clipped = wait(session, 0).await;
        assert!(!session.state.fullscreen_presented(0));
        assert!(session.flip(clipped, Duration::from_millis(100), 5));
        assert!(!session.state.fullscreen_presented(0));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fullscreen_restores_the_latest_panel_only_on_a_confirmed_flip() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(580., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, mut queue, mut app, root) = attach(session, &file);
        workspace::settle(session).await;
        let top = app.toplevel.as_ref().unwrap();
        let mut shell = Peer::new(session);
        let panel = shell.panel(Layer::Top, [640, 40]);
        let notice = shell.panel(Layer::Overlay, [40, 40]);
        shell.sync(session);
        notice.role.set_margin(0, 0, 0, 200);
        session.state.set_presenting(true);
        shell.map(&panel, RED, 1);
        shell.map(&notice, GREEN, 2);
        shell.conn.flush().unwrap();
        let normal = wait(session, 0).await;
        assert_primary(pixel(session, 0, 96, 15), RED);
        let lower_left = pixel(session, 0, 8, 448);
        assert!(session.flip(normal, Duration::from_millis(20), 1));
        shell.sync(session);

        // Leave the resize unanswered. The retained square buffer fits
        // x=80..560. The panel must be gone but the overlay stays visible.
        top.set_fullscreen(None);
        conn.flush().unwrap();
        let full = wait(session, 0).await;
        for x in [96, 546] {
            assert_primary(pixel(session, 0, x, 15), [173, 173, 173, 255]);
        }
        assert_primary(pixel(session, 0, 220, 15), GREEN);
        assert_primary(pixel(session, 0, 8, 448), [0, 0, 0, 255]);
        assert!(session.presenting());
        assert!(session.flip(full, Duration::from_millis(100), 2));

        // Changing a hidden panel does not present it. Force a fresh
        // visible frame via the overlay, then reject the first restore.
        shell.map(&panel, BLUE, 3);
        shell.map(&notice, RED, 4);
        shell.conn.flush().unwrap();
        let update = wait(session, 0).await;
        assert_primary(pixel(session, 0, 220, 15), RED);
        assert_primary(pixel(session, 0, 96, 15), [173, 173, 173, 255]);
        assert!(session.flip(update, Duration::from_millis(120), 3));
        assert_eq!(shell.sync(session), [(4, 120)]);
        top.unset_fullscreen();
        conn.flush().unwrap();
        let failed = wait(session, 0).await;
        assert_primary(pixel(session, 0, 96, 15), BLUE);
        assert!(session.fail(failed));
        assert!(shell.sync(session).is_empty());
        assert!(!shell.client.feedback.iter().any(|&(id, _)| id == 3));
        let restored = wait(session, 0).await;
        assert_primary(pixel(session, 0, 96, 15), BLUE);
        assert_eq!(pixel(session, 0, 8, 448), lower_left);
        assert!(session.presenting());
        assert!(session.flip(restored, Duration::from_millis(220), 4));
        assert_eq!(shell.sync(session), [(3, 220)]);
        assert!(shell.client.feedback.contains(&(3, Some(4))));

        // The restored receipt must authorize a fresh desktop shortcut,
        // not just another request from the toplevel.
        app.seat.as_ref().unwrap().get_keyboard(&queue.handle(), ());
        conn.flush().unwrap();
        session.dispatch().unwrap();
        receive(&mut queue, &mut app);
        assert_eq!(app.focused.as_ref(), Some(&root));
        assert_eq!(app.fullscreen, Some(false));
        for (i, (code, pressed)) in [(125, true), (33, true), (33, false), (125, false)]
            .into_iter()
            .enumerate()
        {
            session.input(TestInput::Key(code, pressed, 230 + i as u32));
        }
        let full = wait(session, 0).await;
        receive(&mut queue, &mut app);
        assert_eq!(app.fullscreen, Some(true));
        assert_primary(pixel(session, 0, 96, 15), [173, 173, 173, 255]);
        assert!(session.flip(full, Duration::from_millis(260), 5));

        app.crop_tree(&queue.handle(), &root, &file, 96);
        conn.flush().unwrap();
        let clipped = wait(session, 0).await;
        assert_primary(pixel(session, 0, 96, 15), BLUE);
        assert!(session.flip(clipped, Duration::from_millis(280), 6));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_card_paces_hidden_layer_but_only_presents_visible_pixels() {
    workspace::render(1, async |session| {
        session.input(TestInput::Motion(580., 410., 1));
        workspace::settle(session).await;
        session.input(TestInput::Key(125, true, 2));
        session.input(TestInput::Key(24, true, 3));
        let overview = wait(session, 0).await;
        // The selected card's left border starts at x=220 on this head.
        // Record both the border and the empty interior before mapping.
        let border = pixel(session, 0, 220, 200);
        let interior = pixel(session, 0, 260, 200);
        assert_ne!(border, interior);
        assert!(session.flip(overview, Duration::from_millis(20), 1));
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
        workspace::settle(session).await;

        let mut shell = Peer::new(session);
        let hidden = shell.panel(Layer::Bottom, [8, 8]);
        let edge = shell.panel(Layer::Bottom, [8, 8]);
        shell.sync(session);
        hidden.role.set_margin(200, 0, 0, 260);
        edge.role.set_margin(200, 0, 0, 219);
        shell.map(&hidden, RED, 1);
        shell.map(&edge, GREEN, 2);
        shell.conn.flush().unwrap();
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        let covered = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 260, 200), interior);
        assert_eq!(pixel(session, 0, 220, 200), border);
        assert_primary(pixel(session, 0, 219, 200), GREEN);
        assert!(shell.sync(session).is_empty());
        assert!(shell.client.feedback.is_empty());
        assert!(session.flip(covered, Duration::from_millis(40), 2));
        let mut done = shell.sync(session);
        done.sort_unstable();
        assert_eq!(done, [(1, 40), (2, 40)]);
        assert_eq!(shell.client.feedback, [(2, Some(2))]);

        // Escape uncovers the same live commit; no fresh buffer or ticket.
        session.input(TestInput::Key(1, true, 4));
        let revealed = wait(session, 0).await;
        assert_primary(pixel(session, 0, 260, 200), RED);
        assert!(session.flip(revealed, Duration::from_millis(60), 3));
        assert!(shell.sync(session).is_empty());
        assert_eq!(shell.client.feedback, [(2, Some(2)), (1, Some(3))]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn covered_or_revoked_overview_cannot_redeem_a_previous_number() {
    workspace::render(1, async |session| {
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        let _window = attach(session, &file);
        session.input(TestInput::Motion(580., 410., 1));
        workspace::settle(session).await;
        let origin = session.workspace_status(0).unwrap();
        let tap = |s: &mut Session, key, time| {
            s.input(TestInput::Key(key, true, time));
            s.input(TestInput::Key(key, false, time + 1));
        };
        session.input(TestInput::Key(125, true, 2));
        tap(session, 24, 3);
        session.input(TestInput::Key(125, false, 5));
        workspace::settle(session).await;
        let visible = session.workspace_status(0).unwrap();
        assert_eq!(visible.overview_number, Some(1));
        let mut shell = Peer::new(session);
        let panel = shell.panel(Layer::Overlay, [32, 28]);
        shell.sync(session);
        panel.role.set_margin(386, 0, 0, 428);
        shell.map(&panel, RED, 1);
        shell.conn.flush().unwrap();
        let obscured = wait(session, 0).await;
        assert_primary(pixel(session, 0, 444, 400), RED);
        assert!(session.flip(obscured, Duration::from_millis(40), 2));
        workspace::settle(session).await;
        let covered = session.workspace_status(0).unwrap();
        assert_eq!(covered.mode, WorkspaceMode::Overview);
        assert_eq!(covered.overview_number, None);
        tap(session, 3, 6);
        panel.role.set_margin(12, 0, 0, 10);
        panel.surface.commit();
        shell.conn.flush().unwrap();
        workspace::settle(session).await;
        assert_eq!(session.workspace_status(0).unwrap(), visible);

        tap(session, 108, 8);
        let stale = wait(session, 0).await;
        tap(session, 103, 10);
        panel.role.destroy();
        panel.surface.destroy();
        shell.sync(session);
        assert!(!session.flip(stale, Duration::from_millis(60), 3));
        assert_eq!(session.workspace_status(0).unwrap(), covered);
        tap(session, 3, 12);
        tap(session, 28, 14);
        workspace::settle(session).await;
        assert_eq!(session.workspace_status(0).unwrap(), visible);
        tap(session, 3, 16);
        workspace::settle(session).await;
        let switched = session.workspace_status(0).unwrap();
        assert_eq!(switched.switches, origin.switches + 1);
        assert_ne!(switched.slot, origin.slot);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn confirmed_damage_replaces_both_positions_and_retires_revoked_shell_flips() {
    workspace::render(1, async |session| {
        session.input(TestInput::Motion(580., 410., 1));
        // Record the backdrop at both panel positions before mapping it.
        let desktop = wait(session, 0).await;
        let original = pixel(session, 0, 15, 15);
        let destination = pixel(session, 0, 105, 25);
        assert_primary(original, [0, 0, 0, 255]);
        assert_primary(destination, [0, 0, 0, 255]);
        assert!(session.flip(desktop, Duration::ZERO, 0));
        workspace::settle(session).await;
        let mut shell = Peer::new(session);
        let panel = shell.panel(Layer::Top, [56, 40]);
        shell.sync(session);
        shell.map(&panel, RED, 1);
        shell.conn.flush().unwrap();
        let first = wait(session, 0).await;
        assert_primary(pixel(session, 0, 15, 15), RED);
        assert!(session.flip(first, Duration::from_millis(20), 1));
        assert_eq!(shell.sync(session), [(1, 20)]);

        panel.role.set_margin(20, 0, 0, 100);
        panel.surface.commit();
        shell.conn.flush().unwrap();
        let failed = wait(session, 0).await;
        assert!(session.fail(failed));
        let moved = wait(session, 0).await;
        assert_ne!(moved, failed);
        assert_eq!(pixel(session, 0, 15, 15), original);
        assert_primary(pixel(session, 0, 105, 25), RED);
        assert!(session.flip(moved, Duration::from_millis(40), 2));
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 156, 60]));

        shell.map(&panel, GREEN, 2);
        shell.conn.flush().unwrap();
        let stale = wait(session, 0).await;
        assert_primary(pixel(session, 0, 105, 25), GREEN);
        panel.role.destroy();
        panel.surface.destroy();
        assert!(shell.sync(session).is_empty());
        assert!(!session.flip(stale, Duration::from_millis(60), 3));
        assert_eq!(session.last_flip(0).unwrap().0, moved);
        let clear = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 105, 25), destination);
        assert!(session.flip(clear, Duration::from_millis(80), 4));
        assert!(shell.sync(session).is_empty());
        assert!(!shell.client.feedback.contains(&(2, Some(3))));

        let notification = shell.panel(Layer::Overlay, [56, 40]);
        shell.sync(session);
        shell.map(&notification, BLUE, 3);
        shell.conn.flush().unwrap();
        let accepted = wait(session, 0).await;
        assert_primary(pixel(session, 0, 15, 15), BLUE);
        assert!(session.request_lock());
        assert!(!session.flip(accepted, Duration::from_millis(100), 5));
        let cover = wait(session, 0).await;
        let (_, display) = session.resolved(0, Kind::Sdr).unwrap();
        let (pixels, tail) = display.as_chunks::<4>();
        assert!(tail.is_empty());
        assert_eq!(pixels.len(), 640 * 480);
        assert!(pixels.iter().all(|p| *p == [0, 0, 0, 255]));
        assert!(session.flip(cover, Duration::from_millis(120), 6));
        assert!(shell.sync(session).is_empty());
        assert!(!shell.client.feedback.contains(&(3, Some(5))));
        assert!(session.fixture_export(0).is_err());
    });
}
