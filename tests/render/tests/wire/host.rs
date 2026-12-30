use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{env, io, thread};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use rustix::time::{ClockId, clock_gettime};
use yambaru::{Driver, next};
use yambaru_color::{Kind, Target as Display};
use yambaru_ipc::{Handle, Server, Stats};
use yambaru_render::effects::Program;
use yambaru_render::{Error, Target};
use yambaru_wayland::{FrameMetrics, GraphicsConfig, Session, TestInput};

use super::client::TIMEOUT;

const DISPLAY: &str = "render";
const IPC: &str = "yambaru.sock";

enum Fixture {
    Display(fn() -> Session),
    Mixed,
}

// No env mutation in the test runner and no renderer in the calling process.
pub(super) fn isolated(test: &str, run: impl FnOnce(&Path, &mut Host)) {
    let setup = || Session::bind_render(DISPLAY, || panic!("unexpected binding")).unwrap();
    launch(test, Fixture::Display(setup), run);
}

pub(super) fn isolated_color(test: &str, run: impl FnOnce(&Path, &mut Host)) {
    let setup = || Session::bind_color(DISPLAY, Display::hdr10(203, 2000).unwrap()).unwrap();
    launch(test, Fixture::Display(setup), run);
}

pub(super) fn isolated_scene(test: &str, run: impl FnOnce(&Path, &mut Host)) {
    let setup = || {
        let mut session =
            Session::bind_render_workspaces(DISPLAY, || panic!("unexpected binding")).unwrap();
        session.workspace_time(Duration::ZERO).unwrap();
        session
            .fixture_target(1, Display::hdr10(203, 2000).unwrap())
            .unwrap();
        session
    };
    launch(test, Fixture::Display(setup), run);
}

pub(super) fn isolated_mixed(test: &str, run: impl FnOnce(&Path, &mut Host)) {
    launch(test, Fixture::Mixed, run);
}

fn launch(test: &str, fixture: Fixture, run: impl FnOnce(&Path, &mut Host)) {
    if let Some(dir) = env::var_os("YAMBARU_WIRE_RUNTIME") {
        assert_eq!(env::var_os("XDG_RUNTIME_DIR"), Some(dir.clone()));
        let runtime = Path::new(&dir);
        // Drop the command sender before joining, even when a failed server
        // makes the client unwind. Never detach a thread unloading Vulkan.
        thread::scope(|scope| {
            let (requests, commands) = async_channel::bounded(1);
            let (results, replies) = mpsc::channel();
            let sequence = matches!(fixture, Fixture::Display(_)).then_some(1 << 32);
            let server = scope.spawn(move || {
                Driver::Polling
                    .runtime()
                    .unwrap()
                    .block_on(serve(commands, results, runtime, fixture))
            });
            let mut host = Host {
                requests,
                replies,
                sequence,
            };
            assert!(matches!(host.reply(), Reply::Ready));
            run(&runtime.join(DISPLAY), &mut host);
            drop(host);
            if let Some(stats) = server.join().unwrap() {
                assert_eq!(
                    stats,
                    Stats {
                        admitted: 2, // One subscription and one concurrent snapshot.
                        settled: 2,
                        cancelled: 0,
                        active: 0,
                    }
                );
            }
        });
        assert!(!runtime.join(DISPLAY).exists());
        assert!(!runtime.join(IPC).exists());
        fs::write(runtime.join("complete"), b"ok").unwrap();
        return;
    }
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let runtime = directory.path();
    let icd = env::var_os("YAMBARU_LAVAPIPE").expect("requires the pinned Lavapipe manifest");
    let layers = env::var_os("YAMBARU_VALIDATION").expect("requires Vulkan validation");
    assert!(Path::new(&icd).is_file());
    assert!(
        Path::new(&layers)
            .join("VkLayer_khronos_validation.json")
            .is_file()
    );
    let log = runtime.join("validation.log");
    let output = fs::File::create(&log).unwrap();
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env("YAMBARU_WIRE_RUNTIME", runtime)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_CACHE_HOME", runtime)
        .env("XDG_CONFIG_HOME", runtime)
        .env("HOME", runtime)
        .env_remove("YAMBARU_SOCKET")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("VK_ADD_DRIVER_FILES")
        .env_remove("VK_ICD_FILENAMES")
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .env("VK_DRIVER_FILES", icd)
        .env("VK_LAYER_PATH", layers)
        .env("VK_LAYER_VALIDATE_SYNC", "1")
        .env("VK_LOADER_DEBUG", "layer")
        .env("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation")
        .spawn()
        .unwrap();
    let result = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).and_then(|fd| {
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec {
                tv_sec: 60,
                tv_nsec: 0,
            }),
        )
    });
    if !matches!(result, Ok(1)) {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    let diagnostics = fs::read_to_string(log).unwrap();
    eprint!("{diagnostics}");
    for error in ["Validation Error", "VUID-", "SYNC-HAZARD", "ERROR: [Loader"] {
        assert!(!diagnostics.contains(error), "Vulkan {error}");
    }
    assert_eq!(result.unwrap(), 1, "render test exceeded deadline");
    assert!(status.success(), "wire session: {status}");
    assert!(
        diagnostics.contains("Inserted device layer \"VK_LAYER_KHRONOS_validation\""),
        "validation was not active"
    );
    assert_eq!(fs::read(runtime.join("complete")).unwrap(), b"ok");
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stamp {
    pub time: Duration,
    pub sequence: u64,
}

enum Boundary {
    Reset,
    Finish,
}

enum Request {
    Session(Box<dyn FnOnce(&mut Session) + Send>),
    Drain,
    Cancel(Target),
    Input(TestInput),
    Sample { output: usize, x: u32, y: u32 },
    Flip(Target, Stamp),
    Fail(Target),
    Fallback(Target),
    Mirror(usize, Display),
    Resolve(usize, Kind),
    Protect(&'static str),
    Capture(usize),
    Metrics(usize),
    Automatic,
    Boundary(Boundary),
    Pulse(usize),
    Timer,
}

#[derive(Debug)]
enum Reply {
    Ready,
    Pending(Target),
    Frame(Target, [u8; 4]),
    Resolved(Target, Vec<u8>),
    Captured(io::Result<Vec<u8>>),
    Applied(bool),
    Metrics(FrameMetrics),
    Finished([FrameMetrics; 2]),
}

pub(super) struct Host {
    requests: async_channel::Sender<Request>,
    replies: mpsc::Receiver<Reply>,
    sequence: Option<u64>,
}

impl Host {
    fn reply(&self) -> Reply {
        self.replies.recv_timeout(TIMEOUT).expect("stalled session")
    }

    fn request(&self, request: Request) -> Reply {
        self.requests.try_send(request).unwrap();
        self.reply()
    }

    pub fn session<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> T {
        let (send, receive) = mpsc::sync_channel(1);
        let command = Request::Session(Box::new(move |session| send.send(f(session)).unwrap()));
        assert!(matches!(self.request(command), Reply::Ready));
        receive.try_recv().unwrap()
    }

    // Retire all actual submissions at this manual clock tick, including
    // independent cursor/HUD damage, before starting the next observation.
    pub fn drain(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.request(Request::Drain) {
                Reply::Pending(target) => {
                    assert!(
                        Instant::now() < deadline,
                        "rendering never settled at a frozen tick"
                    );
                    self.flip(target);
                }
                Reply::Ready => return,
                other => panic!("unexpected drain response: {other:?}"),
            }
        }
    }

    pub fn cancel(&self, pending: Target) {
        self.requests.try_send(Request::Cancel(pending)).unwrap();
        assert!(matches!(
            self.replies.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    pub fn input(&self, event: TestInput) {
        assert!(matches!(self.request(Request::Input(event)), Reply::Ready));
    }

    pub fn automatic(&self) {
        assert!(matches!(self.request(Request::Automatic), Reply::Ready));
    }

    pub fn reset(&self) {
        assert!(matches!(
            self.request(Request::Boundary(Boundary::Reset)),
            Reply::Ready
        ));
    }

    pub fn finish(&self) -> [FrameMetrics; 2] {
        let Reply::Finished(metrics) = self.request(Request::Boundary(Boundary::Finish)) else {
            unreachable!()
        };
        metrics
    }

    pub fn pulse(&self, count: usize) {
        assert!((1..=16).contains(&count));
        assert!(matches!(self.request(Request::Pulse(count)), Reply::Ready));
    }

    pub fn timer(&self) {
        assert!(matches!(self.request(Request::Timer), Reply::Ready));
    }

    pub fn metrics(&self, output: usize) -> FrameMetrics {
        let Reply::Metrics(metrics) = self.request(Request::Metrics(output)) else {
            unreachable!()
        };
        metrics
    }

    pub fn sample(&self, output: usize, x: u32, y: u32) -> (Target, [u8; 4]) {
        let Reply::Frame(target, pixel) = self.request(Request::Sample { output, x, y }) else {
            unreachable!()
        };
        (target, pixel)
    }

    pub fn resolve(&self, id: usize, kind: Kind) -> (Target, Vec<u8>) {
        let Reply::Resolved(target, pixels) = self.request(Request::Resolve(id, kind)) else {
            unreachable!()
        };
        assert_eq!(target.output, id as u64);
        (target, pixels)
    }

    pub fn mirror(&self, id: usize, display: Display) {
        assert!(matches!(
            self.request(Request::Mirror(id, display)),
            Reply::Ready
        ));
    }

    pub fn protect(&self, app: &'static str) {
        assert!(matches!(self.request(Request::Protect(app)), Reply::Ready));
    }

    pub fn capture(&self) -> Vec<u8> {
        self.capture_on(0)
    }

    pub fn capture_on(&self, output: usize) -> Vec<u8> {
        let Reply::Captured(pixels) = self.request(Request::Capture(output)) else {
            unreachable!()
        };
        pixels.unwrap()
    }

    pub fn expect_capture_interrupted(&self) {
        let Reply::Captured(Err(error)) = self.request(Request::Capture(0)) else {
            panic!("capture reused an invalidated receipt");
        };
        assert!(
            matches!(
                error.get_ref().and_then(|e| e.downcast_ref::<Error>()),
                Some(Error::Io(e)) if e.kind() == io::ErrorKind::Interrupted
            ),
            "{error:?}"
        );
    }

    pub fn fallback(&self, target: Target) {
        assert!(matches!(
            self.request(Request::Fallback(target)),
            Reply::Ready
        ));
        self.stale(target);
    }

    pub fn fail(&self, target: Target) {
        assert!(matches!(
            self.request(Request::Fail(target)),
            Reply::Applied(true)
        ));
        self.stale(target);
    }

    pub fn stale(&self, target: Target) {
        let stamp = Stamp {
            time: Duration::ZERO,
            sequence: 0,
        };
        assert!(matches!(
            self.request(Request::Flip(target, stamp)),
            Reply::Applied(false)
        ));
    }

    pub fn flip(&mut self, target: Target) -> Stamp {
        let stamp = if let Some(sequence) = &mut self.sequence {
            // Exercise both halves of the wire fields and non-millisecond
            // precision in the protocol fixtures.
            *sequence += 1;
            let time = Duration::new(1 << 32, 123_457)
                + Duration::from_nanos(16_666_666 * (*sequence as u32 as u64));
            Stamp {
                time,
                sequence: *sequence,
            }
        } else {
            // Keep calibration receipts on the same clock as the hot path.
            stamp(target)
        };
        assert!(matches!(
            self.request(Request::Flip(target, stamp)),
            Reply::Applied(true)
        ));
        self.stale(target);
        stamp
    }
}

async fn serve(
    commands: async_channel::Receiver<Request>,
    results: mpsc::Sender<Reply>,
    runtime: &Path,
    fixture: Fixture,
) -> Option<Stats> {
    match fixture {
        Fixture::Display(setup) => {
            dispatch(commands, results, setup(), None).await;
            None
        }
        Fixture::Mixed => {
            let server = Server::bind_at(runtime.join(IPC)).unwrap();
            let handle = server.handle();
            let binding = handle.clone();
            let session = Session::bind_render_mixed(DISPLAY, move || binding.binding()).unwrap();
            // As in the installed runtime, poll display work before each
            // bounded IPC batch and settle all admitted jobs on shutdown.
            server
                .run(dispatch(commands, results, session, Some(&handle)))
                .await
                .unwrap();
            Some(handle.stats())
        }
    }
}

// The same session and readiness race as the installed runtime. Waiting for a
// GPU submission never occupies a turn: the next fence or deadline wakes it.
async fn dispatch(
    commands: async_channel::Receiver<Request>,
    results: mpsc::Sender<Reply>,
    mut session: Session,
    ipc: Option<&Handle>,
) {
    let mut resolve = None;
    let mut capture = false;
    let mut sample = None;
    let mut timer = None;
    let mut automatic = None;
    let mut boundary = None;
    let mut drain = false;
    let mut reply = Some(Reply::Ready);
    loop {
        assert!(session.dispatch().unwrap());
        if let Some(counts) = &mut automatic {
            if present_ready(&mut session, counts) {
                // Flush callbacks even if both clients are now waiting on us.
                continue;
            }
            match boundary {
                Some(Boundary::Reset) if session.reset_metrics() => {
                    *counts = [0; 2];
                    boundary = None;
                    reply = Some(Reply::Ready);
                }
                Some(Boundary::Finish) if session.metrics_ready() => {
                    boundary = None;
                    reply = Some(Reply::Finished(std::array::from_fn(|id| {
                        metrics(&session, id, Some(counts[id]))
                    })));
                }
                _ => (),
            }
        }
        if drain {
            if let Some(target) = (0..2).find_map(|id| session.pending_target(id)) {
                drain = false;
                reply = Some(Reply::Pending(target));
            } else if session.reset_metrics() {
                drain = false;
                reply = Some(Reply::Ready);
            }
        }
        if let Some((id, x, y)) = sample
            && let Some((target, pixel)) = session.submission(id, x, y)
        {
            sample = None;
            reply = Some(Reply::Frame(target, pixel));
        }
        if let Some((id, kind)) = resolve
            && let Some((target, pixels)) = session.resolved(id, kind)
        {
            resolve = None;
            reply = Some(Reply::Resolved(target, pixels.to_vec()));
        }
        if capture && let Some(result) = session.take_export() {
            capture = false;
            reply = Some(Reply::Captured(result.map(|export| {
                assert_eq!((export.width, export.height), (640, 480));
                assert_eq!(export.bgra.len(), 640 * 480 * 4);
                export.bgra
            })));
        }
        if timer.is_some_and(|at| Instant::now() >= at) {
            timer = None;
            reply = Some(Reply::Ready);
        }
        if let Some(response) = reply.take()
            && results.send(response).is_err()
        {
            break;
        }
        let deadline = session.deadline().into_iter().chain(timer).min();
        let Some(request) = next(session.ready(), deadline, commands.recv())
            .await
            .unwrap()
        else {
            continue;
        };
        let Ok(request) = request else { break };
        reply = match request {
            Request::Session(run) => {
                run(&mut session);
                Some(Reply::Ready)
            }
            Request::Drain => {
                drain = true;
                None
            }
            Request::Cancel(target) => {
                assert_eq!(session.pending_target(0), Some(target));
                // Exercise Session drop with a real outstanding receipt,
                // bypassing the normal final drain.
                return;
            }
            Request::Sample { output, x, y } => {
                sample = Some((output, x, y));
                None
            }
            Request::Resolve(id, kind) => {
                resolve = Some((id, kind));
                None
            }
            Request::Capture(id) => {
                session.capture_display(id).unwrap();
                assert!(!session.metrics_ready(), "pending export treated as idle");
                capture = true;
                None
            }
            Request::Protect(app) => {
                session
                    .configure_graphics(GraphicsConfig {
                        private_apps: vec![app.to_owned()],
                        effect: Some(Program::bundled().unwrap()),
                        ..Default::default()
                    })
                    .unwrap();
                Some(Reply::Ready)
            }
            Request::Mirror(id, display) => {
                session.mirror(id, display).unwrap();
                Some(Reply::Ready)
            }
            Request::Fallback(target) => {
                session.fallback(target).unwrap();
                Some(Reply::Ready)
            }
            Request::Timer => {
                timer = Some(Instant::now() + Duration::from_millis(5));
                None
            }
            Request::Input(event) => {
                session.input(event);
                Some(Reply::Ready)
            }
            Request::Flip(target, stamp) => Some(Reply::Applied(session.flip(
                target,
                stamp.time,
                stamp.sequence,
            ))),
            Request::Fail(target) => Some(Reply::Applied(session.fail(target))),
            Request::Automatic => {
                automatic = Some([0; 2]);
                Some(Reply::Ready)
            }
            Request::Boundary(next) => {
                assert!(automatic.is_some());
                boundary = Some(next);
                None
            }
            Request::Pulse(count) => {
                let handle = ipc.expect("no IPC server");
                for _ in 0..count {
                    handle.binding();
                }
                Some(Reply::Ready)
            }
            Request::Metrics(id) => Some(Reply::Metrics(metrics(
                &session,
                id,
                automatic.map(|c| c[id]),
            ))),
        };
    }
    session.drain().await.unwrap();
}

fn metrics(session: &Session, id: usize, flips: Option<u64>) -> FrameMetrics {
    let metrics = session.metrics(id).expect("output metrics");
    if let Some(flips) = flips {
        assert_eq!(flips, metrics.samples, "submitted without flip");
    } else {
        eprintln!("output {id}: {metrics:?}");
    }
    assert!(metrics.missed <= metrics.samples);
    for [median, tail] in [
        metrics.input_delay_us,
        metrics.prepare_us,
        metrics.record_us,
        metrics.submit_us,
        metrics.gpu_us.expect("Lavapipe GPU timestamps"),
    ] {
        assert!(median <= tail);
    }
    metrics
}

fn stamp(target: Target) -> Stamp {
    Stamp {
        time: Duration::try_from(clock_gettime(ClockId::Monotonic)).unwrap(),
        sequence: target.frame,
    }
}

// The steady controller confirms each head as soon as its GPU work completes.
// No pixel readback, sibling barrier or extra frame clock in the measured path.
fn present_ready(session: &mut Session, counts: &mut [u64; 2]) -> bool {
    let mut presented = false;
    for (id, count) in counts.iter_mut().enumerate() {
        if let Some(target) = session.pending_target(id) {
            let stamp = stamp(target);
            assert!(session.flip(target, stamp.time, stamp.sequence));
            *count += 1;
            presented = true;
        }
    }
    presented
}
