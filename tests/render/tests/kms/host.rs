//! Guest only: the client may inspect the controller, never complete a flip.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, io, thread};

use yambaru::{Driver, next};
use yambaru_render::{Renderer, Target};
use yambaru_wayland::native::Config;
use yambaru_wayland::{
    Encoding, GraphicsConfig, OutputConfig, Session, SignalFailure, SignalPolicy,
};

const SOCKET: &str = "yambaru-0";

// The configfs device is named by nix/multihead.nix. The kernel assigns
// connector numbers, which need not start at 1 on this boot.
fn display_config() -> io::Result<GraphicsConfig> {
    let mut ids = Vec::new();
    for card in fs::read_dir("/sys/bus/faux/devices/dual/drm")? {
        let card = card?;
        let prefix = format!("{}-Virtual-", card.file_name().to_str().unwrap());
        for connector in fs::read_dir(card.path())? {
            let connector = connector?;
            if let Some(id) = connector
                .file_name()
                .to_str()
                .unwrap()
                .strip_prefix(&prefix)
            {
                assert_eq!(
                    fs::read_to_string(connector.path().join("status"))?.trim(),
                    "connected"
                );
                ids.push(id.parse::<u32>().unwrap());
            }
        }
    }
    assert_eq!(ids.len(), 2);
    ids.sort_unstable();
    let mut config = GraphicsConfig::default();
    for (id, mode) in ids.into_iter().zip([SignalPolicy::Auto, SignalPolicy::Hdr]) {
        config.outputs.insert(
            format!("Virtual-{id}"),
            OutputConfig {
                mode,
                white_nits: 203,
                ..Default::default()
            },
        );
    }
    Ok(config)
}

#[derive(Debug)]
pub(super) struct Output {
    pub id: u64,
    pub connector: String,
    pub policy: SignalPolicy,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Presented {
    pub target: Target,
    pub sent: [u8; 4],
    pub flags: u32,
}

enum Request {
    Outputs,
    Presented(u64, Duration, u64),
}

enum Reply {
    Ready,
    Outputs(Vec<Output>),
    Presented(Option<Presented>),
}

pub(super) struct Host {
    requests: async_channel::Sender<Request>,
    replies: mpsc::Receiver<Reply>,
}

impl Host {
    fn reply(&self) -> Reply {
        self.replies
            .recv_timeout(Duration::from_secs(15))
            .expect("VKMS session stalled")
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.requests.try_send(Request::Outputs).unwrap();
        let Reply::Outputs(outputs) = self.reply() else {
            unreachable!()
        };
        outputs
    }

    pub fn presented(&self, id: u64, time: Duration, sequence: u64) -> Presented {
        self.requests
            .try_send(Request::Presented(id, time, sequence))
            .unwrap();
        let Reply::Presented(flip) = self.reply() else {
            unreachable!()
        };
        flip.expect("client feedback has no matching observed KMS flip")
    }
}

pub(super) fn run(test: impl FnOnce(&Path, &Host)) {
    assert_eq!(env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
    assert_eq!(env::var("YAMBARU_RENDER_VKMS").as_deref(), Ok("1"));
    assert_eq!(env::var("LIBSEAT_BACKEND").as_deref(), Ok("logind"));
    let icd = env::var("YAMBARU_LAVAPIPE").unwrap();
    assert_eq!(env::var("VK_DRIVER_FILES").unwrap(), icd);
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    let runtime = env::var_os("XDG_RUNTIME_DIR").unwrap();
    let socket = Path::new(&runtime).join(SOCKET);
    let (requests, commands) = async_channel::bounded(1);
    let (results, replies) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let server = scope.spawn(move || {
            Driver::Polling.runtime().unwrap().block_on(async move {
                let renderer = Renderer::new(None).unwrap();
                eprintln!("VKMS software renderer: {}", renderer.device_name());
                let mut session =
                    Session::bind_vkms(SOCKET, Config::default(), renderer, || {}).unwrap();
                session
                    .configure_graphics(display_config().unwrap())
                    .unwrap();
                let served = serve(&mut session, commands, results).await;
                let drained = session.drain().await;
                served.and(drained).unwrap();
            });
        });
        let host = Host { requests, replies };
        assert!(matches!(host.reply(), Reply::Ready));
        test(&socket, &host);
        drop(host);
        server.join().unwrap();
    });
    assert!(!socket.exists());
}

#[derive(Default)]
struct Observations {
    pending: BTreeMap<u64, (Target, [u8; 4])>,
    flips: VecDeque<(Duration, u64, Presented)>,
}

impl Observations {
    fn observe(&mut self, session: &Session) -> bool {
        let status = session.native_status().unwrap();
        self.pending
            .retain(|id, _| status.outputs().any(|out| out.generation == *id));
        let mut active = 0;
        for out in status.outputs() {
            assert_eq!(out.driver, "vkms");
            let signal = out.signal;
            assert_eq!(out.white_nits, 203);
            assert_eq!(signal.target, Encoding::Sdr);
            assert_eq!(signal.failure, Some(SignalFailure::Edid));
            assert_eq!(signal.peak_nits, None);
            assert_eq!(signal.link_bpc, None);
            assert_eq!(signal.errno, None);
            assert_eq!(signal.presented, out.presented_frame.map(|_| Encoding::Sdr));
            let id = out.generation;
            if let Some((target, time, msc, flags)) = session.last_flip(id as usize) {
                active += 1;
                assert_eq!(out.presented_frame, Some(target.frame));
                assert_eq!(target.output, id);
                assert_eq!(flags, 0);
                if self
                    .pending
                    .get(&id)
                    .is_some_and(|(held, _)| *held == target)
                {
                    let (_, sent) = self.pending.remove(&id).unwrap();
                    if self.flips.len() == 32 {
                        self.flips.pop_front();
                    }
                    self.flips.push_back((
                        time,
                        msc,
                        Presented {
                            target,
                            sent,
                            flags,
                        },
                    ));
                    eprintln!(
                        "vkms presented generation={id} connector={} frame={} revision={} \
                         time_ns={} msc={msc} sent_bgra_88_100={:08x} signal={signal:?}",
                        out.connector,
                        target.frame,
                        target.revision,
                        time.as_nanos(),
                        u32::from_be_bytes(sent)
                    );
                }
            }
            // This is a sample of the completed SDR resolve copied to the
            // submitted dumb buffer, not panel readback or evidence of a flip.
            if let Some(sample) = session.submission(id as usize, 88, 100) {
                self.pending.insert(id, sample);
            }
        }
        active == 2
    }
}

async fn serve(
    session: &mut Session,
    commands: async_channel::Receiver<Request>,
    replies: mpsc::SyncSender<Reply>,
) -> io::Result<()> {
    let mut observations = Observations::default();
    let mut ready = false;
    let mut command = None;
    while session.dispatch()? {
        let active = observations.observe(session);
        let reply = match command.take() {
            None if active && !ready => {
                ready = true;
                Some(Reply::Ready)
            }
            Some(Request::Outputs) => Some(Reply::Outputs(
                session
                    .native_status()
                    .unwrap()
                    .outputs()
                    .map(|out| Output {
                        id: out.generation,
                        connector: out.connector.to_owned(),
                        policy: out.signal.policy,
                        width: out.width,
                        height: out.height,
                        refresh_mhz: out.refresh_mhz,
                    })
                    .collect(),
            )),
            Some(Request::Presented(id, time, sequence)) => Some(Reply::Presented(
                observations.flips.iter().find_map(|&(stamp, msc, frame)| {
                    (stamp == time && msc == sequence && frame.target.output == id).then_some(frame)
                }),
            )),
            None => None,
        };
        if let Some(reply) = reply
            && replies.try_send(reply).is_err()
        {
            break;
        }
        if let Some(request) = next(session.ready(), session.deadline(), commands.recv()).await? {
            let Ok(request) = request else { break };
            command = Some(request);
        }
    }
    Ok(())
}
