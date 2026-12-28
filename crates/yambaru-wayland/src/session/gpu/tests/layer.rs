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
use yambaru_color::Kind;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_render::effects::Program;

use super::{Client, Session, TestInput, attach, export, pixel, sync, wait, workspace};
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
        let qh = self.queue.handle();
        let [w, h] = panel.size.map(|v| v as i32);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bgra.repeat((w * h) as usize)).unwrap();
        let pool = self
            .client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), w * h * 4, &qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        let surface = &panel.surface;
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, w, h);
        surface.frame(&qh, id);
        self.client
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, &qh, id);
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
fn confirmed_damage_replaces_both_positions_and_retires_revoked_shell_flips() {
    workspace::render(1, async |session| {
        session.input(TestInput::Motion(580., 410., 1));
        // Both probes lie on the workspace badge. Record the displayed
        // backdrop before admitting the shell; an export omits the badge.
        let desktop = wait(session, 0).await;
        let original = pixel(session, 0, 15, 15);
        let destination = pixel(session, 0, 105, 25);
        assert_eq!([original[3], destination[3]], [255, 255]);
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
