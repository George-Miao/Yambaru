use std::future::poll_fn;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::task::Poll;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::{timeout, timeout_at};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_output, wl_region, wl_registry, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_feedback_v1 as preferred, wp_color_manager_v1 as manager,
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_server::ListeningSocket;
use yambaru_render::{Renderer, Target};

use super::super::presentation::Wake;
use super::super::tests::attach;
use super::super::{Session, TestInput, any_ready};

mod cast;
mod export;
mod layer;
mod lock;
mod workspace;

#[test]
fn continuous_input_and_retirement_do_not_starve_later_fences() {
    Runtime::new().unwrap().block_on(async {
        let (a, mut retiring) = UnixStream::pair().unwrap();
        let (b, mut active) = UnixStream::pair().unwrap();
        let watches = [Wake::new(a.as_fd()).unwrap(), Wake::new(b.as_fd()).unwrap()];
        retiring.write_all(&[1]).unwrap();
        let mut armed = false;
        let mut ready = [false; 2];
        let progress = poll_fn(|cx| {
            let seat = std::iter::once(Poll::Ready(Ok(())));
            let outputs = std::iter::once_with(|| {
                any_ready(watches.iter().enumerate().map(|(id, wake)| {
                    let poll = wake.poll_ready(cx);
                    ready[id] = matches!(poll, Poll::Ready(Ok(())));
                    poll
                }))
            });
            assert!(matches!(
                any_ready(seat.chain(outputs)),
                Poll::Ready(Ok(()))
            ));
            if ready[0] && !armed {
                assert!(!ready[1]);
                active.write_all(&[2]).unwrap();
                armed = true;
            }
            if ready[1] {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });
        timeout(Duration::from_secs(2), progress).await.unwrap();
        assert_eq!(ready, [true, true]);
    });
}

#[derive(Default)]
struct Client {
    locker: Option<lock::Locker>,
    shell: Option<layer::Shell>,
    colors: Option<manager::WpColorManagerV1>,
    color_changes: Vec<u32>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    sub: Option<wl_subcompositor::WlSubcompositor>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    presentation: Option<wp_presentation::WpPresentation>,
    feedback: Vec<(u32, Option<u32>)>,
    done: Vec<(u32, u32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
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
                "wp_color_manager_v1" => state.colors = Some(reg.bind(name, 1, qh, ())),
                "wl_compositor" => state.compositor = Some(reg.bind(name, 4, qh, ())),
                "wl_shm" => state.shm = Some(reg.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.sub = Some(reg.bind(name, 1, qh, ())),
                "wp_viewporter" => state.viewporter = Some(reg.bind(name, 1, qh, ())),
                "wp_presentation" => state.presentation = Some(reg.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => state.shell = Some(reg.bind(name, 4, qh, ())),
                _ => {
                    if let Some(locker) = &mut state.locker {
                        locker.bind(reg, name, &interface, qh);
                    }
                }
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u32> for Client {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.done.push((*id, callback_data));
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u32> for Client {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_presentation_feedback::Event;
        match event {
            Event::Presented { seq_lo, .. } => state.feedback.push((*id, Some(seq_lo))),
            Event::Discarded => state.feedback.push((*id, None)),
            _ => (),
        }
    }
}

delegate_noop!(Client: ignore wp_presentation::WpPresentation);
delegate_noop!(Client: ignore wl_region::WlRegion);
impl Dispatch<preferred::WpColorManagementSurfaceFeedbackV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &preferred::WpColorManagementSurfaceFeedbackV1,
        event: preferred::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let preferred::Event::PreferredChanged { identity } = event {
            client.color_changes.push(identity);
        }
    }
}

delegate_noop!(Client: ignore manager::WpColorManagerV1);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Client: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wp_viewporter::WpViewporter);
delegate_noop!(Client: ignore wp_viewport::WpViewport);

fn sync(
    session: &mut Session,
    conn: &Connection,
    queue: &mut EventQueue<Client>,
    client: &mut Client,
) -> Vec<(u32, u32)> {
    conn.display().sync(&queue.handle(), 0);
    conn.flush().unwrap();
    session.dispatch().unwrap();
    queue.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(client).unwrap();
    assert_eq!(client.done.pop().unwrap().0, 0);
    std::mem::take(&mut client.done)
}

async fn wait(session: &mut Session, id: usize) -> Target {
    loop {
        session.dispatch().unwrap();
        if let Some(frame) = session.gpu_frame(id) {
            return frame.target;
        }
        if let Some(deadline) = session.deadline() {
            if let Ok(result) = timeout_at(deadline, session.ready()).await {
                result.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
    }
}

fn pixel(session: &Session, id: usize, x: u32, y: u32) -> [u8; 4] {
    session.submission(id, x, y).unwrap().1
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn preferred_color_observes_only_final_flip_membership() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(4), color_membership())
            .await
            .unwrap();
    });
}

async fn color_membership() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("color-wire")).unwrap();
    let mut session = Session::create(listener, "seat0", || {}).unwrap();
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    session.enable_gpu(renderer, None).unwrap();
    for id in 0..2 {
        let output = session
            .state
            .output(id, (64 * id as i32, 0).into(), 1., (64, 64));
        session.add_gpu_output(id, output).unwrap();
    }
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[0x80; 16384]).unwrap();
    let (conn, _, _, surface) = attach(&mut session, &file);
    let mut client = Client::default();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    sync(&mut session, &conn, &mut queue, &mut client);
    let _feedback = client
        .colors
        .as_ref()
        .unwrap()
        .get_surface_feedback(&surface, &qh, ());
    sync(&mut session, &conn, &mut queue, &mut client);
    for id in 0..2 {
        let frame = wait(&mut session, id).await;
        assert!(session.flip(frame, Duration::ZERO, 1));
    }
    let place = |x| TestInput::Position {
        client: 1,
        surface: surface.id().protocol_id(),
        x,
        y: 0,
    };
    session.input(place(0));
    let left = wait(&mut session, 0).await;
    assert_eq!(pixel(&session, 0, 2, 2)[0], 128);
    assert!(session.flip(left, Duration::from_millis(20), 2));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert!(client.color_changes.is_empty());

    // Move to B before A's HDR flip. No part of this window ever appears
    // in A's HDR image, despite A's previous primary association.
    let pq = yambaru_color::Target::hdr10(203, 1000).unwrap();
    session.input(place(64));
    session.fixture_target(0, pq).unwrap();
    let left = wait(&mut session, 0).await;
    let right = wait(&mut session, 1).await;
    assert_eq!(pixel(&session, 1, 2, 2)[0], 128);
    assert!(session.state.window_at((2., 2.).into()).is_some());
    assert!(session.flip(right, Duration::from_millis(40), 2));
    let stale = Target {
        generation: left.generation + 1,
        ..left
    };
    assert!(!session.flip(stale, Duration::from_millis(45), 3));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert!(client.color_changes.is_empty());
    assert!(session.flip(left, Duration::from_millis(50), 3));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert!(session.state.window_at((2., 2.).into()).is_none());
    assert!(session.state.window_at((66., 2.).into()).is_some());
    assert!(client.color_changes.is_empty());

    // Reveal across both heads while A switches back to SDR. Arrival must
    // not observe A's obsolete HDR signal either.
    session.input(place(32));
    session
        .fixture_target(0, yambaru_color::Target::SDR)
        .unwrap();
    let left = wait(&mut session, 0).await;
    let right = wait(&mut session, 1).await;
    assert!(session.flip(left, Duration::from_millis(70), 4));
    assert!(session.flip(right, Duration::from_millis(70), 3));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert!(client.color_changes.is_empty());

    // A continuous primary association gets exactly one notification on
    // the next confirmed switch. Unplug transfers it back to B once.
    session.fixture_target(0, pq).unwrap();
    let left = wait(&mut session, 0).await;
    assert!(session.fail(left));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert!(client.color_changes.is_empty());
    let retry = wait(&mut session, 0).await;
    assert!(session.flip(retry, Duration::from_millis(110), 5));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.color_changes.len(), 1);
    session.input(TestInput::RemoveOutput(0));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.color_changes.len(), 2);
    assert_ne!(client.color_changes[0], client.color_changes[1]);
    assert!(session.state.window_at((66., 2.).into()).is_some());
    session.drain().await.unwrap();
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn only_an_accepted_flip_changes_the_output_description() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(4), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("switch")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            let output = session.state.output(0, (0, 0).into(), 1., (64, 64));
            session.add_gpu_output(0, output).unwrap();
            session.input(TestInput::Motion(32., 32., 1));
            let initial = wait(&mut session, 0).await;
            assert!(session.flip(initial, Duration::ZERO, 1));
            let sdr = yambaru_color::Target::SDR;
            let pq = yambaru_color::Target::hdr10(203, 1000).unwrap();
            session.fixture_target(0, pq).unwrap();
            let candidate = wait(&mut session, 0).await;
            let frame = session.gpu_frame(0).unwrap();
            let index = (32 * 64 + 32) * 4;
            let codes = &frame.xrgb2101010().unwrap().unwrap()[index..index + 4];
            let white = u32::from_le_bytes(codes.try_into().unwrap());
            for shift in [0, 10, 20] {
                assert!((593..=595).contains(&((white >> shift) & 1023)));
            }
            assert_eq!(
                session.fixture_target(0, sdr).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert!(session.fail(candidate));
            assert_eq!(session.gpu.as_ref().unwrap().heads[0].presented, Some(sdr));
            let retry = wait(&mut session, 0).await;
            assert!(session.flip(retry, Duration::from_millis(40), 2));
            assert_eq!(session.gpu.as_ref().unwrap().heads[0].presented, Some(pq));
            session.fixture_target(0, sdr).unwrap();
            let fallback = wait(&mut session, 0).await;
            assert!(pixel(&session, 0, 32, 32)[0] >= 253);
            assert!(session.flip(fallback, Duration::from_millis(60), 3));
            assert_eq!(session.gpu.as_ref().unwrap().heads[0].presented, Some(sdr));
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn failed_signal_restores_from_a_fresh_frame_or_stops_only_its_head() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(4), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("restore")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            for id in 0..2 {
                let head = session
                    .state
                    .output(id, (64 * id as i32, 0).into(), 1., (64, 64));
                session.add_gpu_output(id, head).unwrap();
            }
            for id in 0..2 {
                let initial = wait(&mut session, id).await;
                assert!(session.flip(initial, Duration::ZERO, 1));
            }
            let pq = yambaru_color::Target::hdr10(203, 1000).unwrap();
            session.fixture_target(0, pq).unwrap();
            let rejected = wait(&mut session, 0).await;
            let gpu = session.gpu.as_mut().unwrap();
            assert!(!gpu.discarded(&mut session.state, 0, rejected.frame - 1));
            assert!(gpu.discarded(&mut session.state, 0, rejected.frame));
            gpu.retarget(&mut session.state, 0, Some(yambaru_color::Target::SDR));
            assert!(session.deadline().is_some());
            assert!(!session.flip(rejected, Duration::from_millis(20), 2));
            session.input(TestInput::Motion(16., 16., 2));
            let restored = wait(&mut session, 0).await;
            assert!(pixel(&session, 0, 16, 16)[1] >= 253);
            assert!(session.flip(restored, Duration::from_millis(40), 3));

            session.fixture_target(0, pq).unwrap();
            let broken = wait(&mut session, 0).await;
            let gpu = session.gpu.as_mut().unwrap();
            assert!(gpu.discarded(&mut session.state, 0, broken.frame));
            gpu.retarget(&mut session.state, 0, None);
            session.input(TestInput::Motion(80., 20., 3));
            let right = wait(&mut session, 1).await;
            assert!(pixel(&session, 1, 16, 20)[1] >= 253);
            assert!(session.flip(right, Duration::from_millis(80), 4));
            session.dispatch().unwrap();
            assert!(session.gpu_frame(0).is_none());
            assert!(session.deadline().is_none());
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn native_flip_releases_only_its_coalesced_plan_and_keeps_the_configure_barrier() {
    use smithay::output::Mode;
    use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;

    use super::Stamp;

    workspace::render(0, async |session| {
        for (id, refresh) in [120_000, 60_000].into_iter().enumerate() {
            let mode = Mode {
                size: (64, 64).into(),
                refresh,
            };
            let state = &mut session.state;
            let output = state.output_mode(id, (64 * id as i32, 0).into(), 1., mode);
            state
                .connect_workspace(id, &output, &output.name())
                .unwrap();
            session.add_gpu_output(id, output).unwrap();
        }
        let fast = wait(session, 0).await;
        let slow = wait(session, 1).await;
        let gpu = session.gpu.as_mut().unwrap();
        let ms = Duration::from_millis;
        let software_due = gpu.heads[0].next;
        let start = software_due - gpu.heads[0].refresh;
        let flip = start + ms(2);
        let cap = flip + ms(50);
        for _ in 0..2 {
            gpu.revision += 1;
            for head in &mut gpu.heads {
                let at = head.next - head.refresh + ms(1);
                head.schedule(gpu.epoch, gpu.revision, at).unwrap();
                assert_eq!(head.deadline(), None);
            }
        }
        gpu.heads[0].workspace.as_mut().unwrap().request(Some(cap));
        let stamp = Stamp {
            time: ms(8),
            sequence: 1,
            flags: Kind::empty(),
            variable: true,
        };
        let stale = Target {
            generation: fast.generation + 1,
            ..fast
        };
        assert!(!gpu.confirm(&mut session.state, stale, stamp, Some((flip, true))));
        assert_eq!(gpu.heads[0].deadline(), None);
        assert!(gpu.confirm(&mut session.state, fast, stamp, Some((flip, true))));
        let head = &mut gpu.heads[0];
        let (latest, due) = head.queue.due(flip).unwrap();
        assert_eq!(latest.frame, gpu.revision);
        assert_eq!(due, flip);
        assert_eq!(head.deadline(), Some(cap));
        head.workspace.as_mut().unwrap().request(None);
        assert_eq!(head.deadline(), Some(flip));

        // Three milliseconds of preparation fits only if we start before
        // the previous sample's refresh interval expires.
        let next_vblank = flip + head.refresh;
        assert!(software_due + ms(3) > next_vblank);
        assert!(due + ms(3) < next_vblank);
        assert_eq!(software_due - due, head.refresh - ms(2));
        assert!(head.queue.failed(latest));
        gpu.revision += 1;
        head.schedule(gpu.epoch, gpu.revision, flip + ms(1))
            .unwrap();
        assert!(head.queue.due(flip + ms(1)).is_some());

        // The other head stays busy, and a virtual flip cannot shorten
        // its own software pacing interval.
        assert_eq!(gpu.heads[1].deadline(), None);
        let slow_due = gpu.heads[1].next;
        assert!(session.flip(slow, ms(16), 1));
        let other = &session.gpu.as_ref().unwrap().heads[1];
        assert_eq!(other.deadline(), Some(slow_due));
        assert!(other.queue.due(slow_due - ms(1)).is_none());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn measurement_requires_all_heads_to_finish_warmup() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(4), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("timing")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            for id in 0..2 {
                let head = session
                    .state
                    .output(id, (64 * id as i32, 0).into(), 1., (64, 64));
                session.add_gpu_output(id, head).unwrap();
            }
            let a = wait(&mut session, 0).await;
            let b = wait(&mut session, 1).await;
            assert!(session.flip(a, Duration::from_millis(10), 1));
            assert!(!session.reset_metrics());
            assert_eq!(session.metrics(0).unwrap().gpu_samples, 1);
            assert_eq!(session.pending_target(1), Some(b));
            assert!(session.flip(b, Duration::from_millis(11), 2));
            assert!(session.reset_metrics());
            assert_eq!(session.last_flip(1).unwrap().0, b);
            for id in 0..2 {
                let metrics = session.metrics(id).unwrap();
                assert_eq!(
                    (metrics.samples, metrics.gpu_samples, metrics.gpu_us),
                    (0, 0, None)
                );
                assert!(session.pending_target(id).is_none());
            }
            let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
            let ms = (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32;
            session.input(TestInput::Motion(42., 12., ms));
            let target = wait(&mut session, 0).await;
            assert!(session.flip(target, Duration::from_millis(28), 3));
            let metrics = session.metrics(0).unwrap();
            assert_eq!(
                (metrics.samples, metrics.gpu_samples, metrics.input_samples),
                (1, 1, 1)
            );
            assert!(metrics.gpu_us.is_some());
            assert_eq!(session.metrics(1).unwrap().input_samples, 0);
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn hidden_feedback_waits_for_reveal_or_supersession_without_stalling_callbacks() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(4), overlap()).await.unwrap();
    });
}

async fn overlap() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("overlap")).unwrap();
    let mut session = Session::create(socket, "seat0", || {}).unwrap();
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    session.enable_gpu(renderer, None).unwrap();
    let output = session.state.output(0, (0, 0).into(), 1.5, (96, 96));
    session.add_gpu_output(0, output).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[0x40; 16384]).unwrap();
    let (conn, _, _, root) = attach(&mut session, &file);
    let mut client = Client::default();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    sync(&mut session, &conn, &mut queue, &mut client);
    let initial = wait(&mut session, 0).await;
    session.input(TestInput::Position {
        client: 1,
        surface: root.id().protocol_id(),
        x: 32,
        y: 0,
    });
    let compositor = client.compositor.clone().unwrap();
    let front = compositor.create_surface(&qh, ());
    let sub = client
        .sub
        .as_ref()
        .unwrap()
        .get_subsurface(&front, &root, &qh, ());
    let viewport = client
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&front, &qh, ());
    let requests = client.presentation.clone().unwrap();
    let mut pixels = tempfile::tempfile().unwrap();
    pixels.write_all(&[0xff; 8192]).unwrap();
    pixels.write_all(&[0; 8192]).unwrap();
    // The last row of transparent pixels becomes the first of a 32-row
    // ARGB buffer, exposing the rightmost column after the rotation.
    pixels.write_all(&[0xff; 31 * 256]).unwrap();
    let pool = client
        .shm
        .as_ref()
        .unwrap()
        .create_pool(pixels.as_fd(), 16384 + 31 * 256, &qh, ());
    let make = |offset, format| pool.create_buffer(offset, 64, 32, 256, format, &qh, ());
    let xrgb = make(0, wl_shm::Format::Xrgb8888);
    let alpha = make(0, wl_shm::Format::Argb8888);
    let transparent = make(8192, wl_shm::Format::Argb8888);
    let strip = make(16384 - 256, wl_shm::Format::Argb8888);

    // Only the left half of the rear surface intersects this output. A
    // rotated child covers precisely that part, including the last column.
    front.set_buffer_transform(wl_output::Transform::_90);
    viewport.set_destination(32, 64);
    front.attach(Some(&xrgb), 0, 0);
    requests.feedback(&front, &qh, 1);
    front.commit();
    root.frame(&qh, 2);
    requests.feedback(&root, &qh, 2);
    root.commit();
    conn.flush().unwrap();
    assert!(session.flip(initial, Duration::ZERO, 0));
    let target = wait(&mut session, 0).await;
    assert_eq!(pixel(&session, 0, 95, 20), [255; 4]);
    assert!(session.flip(target, Duration::from_millis(100), 1));
    assert_eq!(
        sync(&mut session, &conn, &mut queue, &mut client),
        [(2, 100)]
    );
    assert_eq!(client.feedback, [(1, Some(1))]);

    requests.feedback(&root, &qh, 3);
    root.commit();
    conn.flush().unwrap();
    let target = wait(&mut session, 0).await;
    assert!(session.flip(target, Duration::from_millis(120), 2));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.feedback, [(1, Some(1)), (2, None)]);

    // Only the covering child changes; the unchanged rear commit is
    // presented on the first flip that exposes even a narrow strip.
    sub.set_desync();
    viewport.set_destination(31, 64);
    front.commit();
    conn.flush().unwrap();
    let target = wait(&mut session, 0).await;
    assert_eq!(pixel(&session, 0, 95, 20), [64, 64, 64, 255]);
    assert!(session.flip(target, Duration::from_millis(140), 3));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.feedback, [(1, Some(1)), (2, None), (3, Some(3))]);
    client.feedback.clear();

    // ARGB alone makes no promise of coverage.
    sub.set_sync();
    viewport.set_destination(32, 64);
    front.attach(Some(&transparent), 0, 0);
    front.commit();
    requests.feedback(&root, &qh, 4);
    root.commit();
    conn.flush().unwrap();
    let target = wait(&mut session, 0).await;
    assert_eq!(pixel(&session, 0, 95, 20), [64, 64, 64, 255]);
    assert!(session.flip(target, Duration::from_millis(160), 4));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.feedback, [(4, Some(4))]);

    // A committed opacity guarantee does cover ARGB. Opening a hole in
    // that region on a later child-only commit restores eligibility.
    let region = compositor.create_region(&qh, ());
    region.add(0, 0, 16, 64);
    region.add(16, 0, 16, 64);
    front.set_opaque_region(Some(&region));
    front.attach(Some(&alpha), 0, 0);
    front.commit();
    requests.feedback(&root, &qh, 5);
    root.commit();
    conn.flush().unwrap();
    let target = wait(&mut session, 0).await;
    assert!(session.flip(target, Duration::from_millis(180), 5));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.feedback, [(4, Some(4))]);

    sub.set_desync();
    region.subtract(31, 0, 1, 64);
    front.attach(Some(&strip), 0, 0);
    front.set_opaque_region(Some(&region));
    front.commit();
    conn.flush().unwrap();
    let target = wait(&mut session, 0).await;
    assert_eq!(pixel(&session, 0, 95, 20), [64, 64, 64, 255]);
    assert!(session.flip(target, Duration::from_millis(200), 6));
    sync(&mut session, &conn, &mut queue, &mut client);
    assert_eq!(client.feedback, [(4, Some(4)), (5, Some(6))]);
    session.drain().await.unwrap();
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn straddling_commits_keep_per_head_pixels_hits_and_callback_watermarks() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(4), exercise()).await.unwrap();
    });
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("gpu")).unwrap();
    let mut session = Session::create(listener, "seat0", || {}).unwrap();
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    session.enable_gpu(renderer, None).unwrap();
    for (id, x, scale, size) in [(0, 0, 1.0, 64), (1, 64, 1.5, 96)] {
        let output = session.state.output(id, (x, 0).into(), scale, (size, size));
        session.add_gpu_output(id, output).unwrap();
    }
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, _, _, root) = attach(&mut session, &file);
    let mut client = Client::default();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    assert!(sync(&mut session, &conn, &mut queue, &mut client).is_empty());
    // The two initial blank frames are still held. Map a child crossing the
    // seam with a non-square crop in *transformed* surface coordinates.
    let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let sub = client
        .sub
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &root, &qh, ());
    sub.set_position(24, 4);
    let viewport = client
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&child, &qh, ());
    viewport.set_source(1.0, 0.0, 1.0, 2.0);
    viewport.set_destination(16, 16);
    let mut pixels = tempfile::tempfile().unwrap();
    let red = [0, 0, 255, 255];
    let green = [0, 255, 0, 255];
    let blue = [255, 0, 0, 255];
    pixels
        .write_all(&[red, green, blue, blue, blue, blue].concat())
        .unwrap();
    let pool = client
        .shm
        .as_ref()
        .unwrap()
        .create_pool(pixels.as_fd(), 24, &qh, ());
    let buffer = pool.create_buffer(0, 3, 2, 12, wl_shm::Format::Xrgb8888, &qh, ());
    child.set_buffer_transform(wl_output::Transform::_90);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    root.frame(&qh, 1);
    root.commit();
    conn.flush().unwrap();
    session.input(TestInput::Position {
        client: 1,
        surface: root.id().protocol_id(),
        x: 32,
        y: 0,
    });
    for id in [0, 1] {
        let initial = wait(&mut session, id).await;
        assert!(session.flip(initial, Duration::ZERO, 0));
    }
    let left = wait(&mut session, 0).await;
    let right = wait(&mut session, 1).await;
    assert_eq!(pixel(&session, 0, 60, 6), red);
    assert_eq!(pixel(&session, 1, 6, 24), green);
    // SDR's soft knee and the first Bayer threshold map diffuse white to 254
    // here.
    assert_eq!(pixel(&session, 0, 32, 32), [254, 254, 254, 255]);
    assert!(session.state.layer_at((60.0, 6.0).into()).is_none());
    assert!(session.flip(left, Duration::from_millis(100), 1));
    assert!(session.state.layer_at((60.0, 6.0).into()).is_some());
    assert!(session.state.layer_at((68.0, 6.0).into()).is_none());
    assert_eq!(
        sync(&mut session, &conn, &mut queue, &mut client),
        [(1, 100)]
    );

    // A late flip of the same commit must not consume callback 2 merely
    // because its old prefix length was also one.
    sub.set_position(0, 4);
    root.frame(&qh, 2);
    root.commit();
    assert!(sync(&mut session, &conn, &mut queue, &mut client).is_empty());
    assert!(session.flip(right, Duration::from_millis(120), 2));
    let hit = session.state.layer_at((68.0, 6.0).into()).unwrap();
    assert_eq!(
        wayland_server::Resource::id(&hit.surface).protocol_id(),
        child.id().protocol_id()
    );
    assert!(sync(&mut session, &conn, &mut queue, &mut client).is_empty());
    let next = wait(&mut session, 0).await;
    assert_eq!(pixel(&session, 0, 36, 6), red);
    assert!(session.flip(next, Duration::from_millis(130), 3));
    assert_eq!(
        sync(&mut session, &conn, &mut queue, &mut client),
        [(2, 130)]
    );

    let old = wait(&mut session, 1).await;
    session.input(TestInput::RemoveOutput(1));
    let output = session.state.output(1, (64, 0).into(), 1.0, (64, 64));
    session.add_gpu_output(1, output).unwrap();
    let new = wait(&mut session, 1).await;
    assert_ne!(old.generation, new.generation);
    assert!(!session.flip(old, Duration::from_millis(140), 4));
    assert!(session.state.layer_at((68.0, 6.0).into()).is_none());
    assert!(session.flip(new, Duration::from_millis(160), 5));
    assert!(session.state.layer_at((68.0, 6.0).into()).is_some());
    session.input(TestInput::Motion(80.0, 20.0, 1));
    session.dispatch().unwrap();
    session.input(TestInput::RemoveOutput(0));
    session.input(TestInput::RemoveOutput(1));
    session.drain().await.unwrap();
    assert_eq!(session.deadline(), None);
    assert!(session.gpu.as_ref().unwrap().retiring.is_empty());
}
