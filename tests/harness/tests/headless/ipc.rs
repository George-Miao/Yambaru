use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::{env, thread};

use serde_json::Value;
use yambaru::TestInput;

use super::{IPC, Input, Process, TIMEOUT};

const KEY_F12: u32 = 88;

fn yam() -> Command {
    Command::new(env::var_os("YAM_BIN").expect("set YAM_BIN to the built yam executable"))
}

fn request(args: &[&str], kind: &str) -> Value {
    let child = yam().args(args).stdout(Stdio::piped()).spawn().unwrap();
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.success(), kind != "error", "yam {args:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["version"], 1);
    assert_eq!(result["type"], kind, "{result}");
    if kind == "applied" {
        assert_eq!(result["source"]["pid"], pid);
        assert_eq!(result["source"]["request_id"], result["id"]);
    }
    result
}

pub(super) struct Subscription {
    process: Process,
    events: mpsc::Receiver<String>,
    reader: thread::JoinHandle<()>,
}

impl Subscription {
    fn start() -> Self {
        let mut process = Process(
            yam()
                .arg("subscribe")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = process.0.stdout.take().unwrap();
        let (tx, events) = mpsc::sync_channel(16);
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                tx.send(line.unwrap()).unwrap();
            }
        });
        Self {
            process,
            events,
            reader,
        }
    }

    fn next(&self) -> Value {
        let line = self
            .events
            .recv_timeout(TIMEOUT)
            .expect("missing yam subscription event");
        serde_json::from_str(&line).unwrap()
    }

    fn action(&self, args: &[&str]) -> Value {
        let mut receipt = request(args, "applied");
        assert_eq!(receipt["source"]["kind"], "ipc");
        receipt["type"] = "delta".into();
        let event = self.next();
        assert_eq!(event, receipt);
        event
    }

    pub(super) fn finish(mut self) {
        assert_eq!(
            self.events.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "expected EOF with no extra revisions on shutdown"
        );
        self.reader.join().unwrap();
        assert!(self.process.0.wait().unwrap().success());
    }
}

pub(super) fn exercise(input: &Input) -> Subscription {
    request(&["version"], "version");
    let subscription = Subscription::start();
    let initial = subscription.next();
    assert_eq!(initial, request(&["snapshot"], "snapshot"));
    let epoch = initial["epoch"].as_u64().unwrap();
    for revision in 1..=3 {
        let event = if revision == 2 {
            // Repeat and release must not run the same binding twice.
            for (down, time) in [(true, 1), (true, 2), (false, 3)] {
                input.send(TestInput::Key(KEY_F12, down, time));
            }
            let event = subscription.next();
            assert_eq!(event["source"]["kind"], "binding");
            event
        } else if revision == 1 {
            subscription.action(&["test-action", "--expected-revision", "0"])
        } else {
            subscription.action(&["test-action"])
        };
        assert_eq!(event["type"], "delta");
        assert_eq!(event["epoch"], epoch);
        assert_eq!(event["revision"], revision);
        assert_eq!(event["counter"], revision);
        if revision == 1 {
            let stale = request(&["test-action", "--expected-revision", "0"], "error");
            assert_eq!(stale["error"], "stale-revision");
        }
    }
    let current = request(&["snapshot"], "snapshot");
    assert_eq!(current["revision"], 3);
    assert_eq!(current["counter"], 3);
    subscription
}

// The server admits only one request per connection and reduces 16 per turn.
// Keep two bursts outstanding on each of 24 independent connections; replace
// one burst at a time so no connection needs a fresh request to make progress.
pub(super) fn under_load(runtime: &Path, subscription: &Subscription, exercise: impl FnOnce()) {
    const CLIENTS: usize = 24;
    const BURST: usize = 8;
    const REQUEST: &[u8] = br#"{"version":1,"id":1,"command":"snapshot"}"#;
    let mut burst = Vec::with_capacity((REQUEST.len() + 4) * BURST);
    for _ in 0..BURST {
        burst.extend((REQUEST.len() as u32).to_be_bytes());
        burst.extend(REQUEST);
    }
    thread::scope(|scope| {
        let (ready, started) = mpsc::channel();
        let (stop, running) = mpsc::channel::<()>();
        let load = scope.spawn(move || {
            let mut clients = Vec::with_capacity(CLIENTS);
            for _ in 0..CLIENTS {
                let stream = UnixStream::connect(runtime.join(IPC)).unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                clients.push((stream, 3));
            }
            for (stream, _) in &mut clients {
                stream.write_all(&burst).unwrap();
                stream.write_all(&burst).unwrap();
            }
            let mut frame = Vec::new();
            let mut replies = 0;
            let mut round = |refill: bool| {
                for (stream, revision) in &mut clients {
                    for _ in 0..BURST {
                        let mut header = [0; 4];
                        stream.read_exact(&mut header).unwrap();
                        let size = u32::from_be_bytes(header) as usize;
                        assert!((1..=1 << 20).contains(&size));
                        frame.resize(size, 0);
                        stream.read_exact(&mut frame).unwrap();
                        let snapshot: Value = serde_json::from_slice(&frame).unwrap();
                        assert_eq!(snapshot["type"], "snapshot");
                        let next = snapshot["revision"].as_u64().unwrap();
                        assert!((*revision..=4).contains(&next));
                        assert_eq!(snapshot["counter"], next);
                        *revision = next;
                    }
                    replies += BURST;
                    if refill {
                        stream.write_all(&burst).unwrap();
                    }
                }
            };
            round(true);
            ready.send(()).unwrap();
            while running.try_recv() == Err(mpsc::TryRecvError::Empty) {
                round(true);
            }
            // One final refill after the receipt, then drain both queued
            // bursts.
            round(true);
            round(false);
            round(false);
            assert!(clients.iter().all(|(_, revision)| *revision == 4));
            replies
        });
        started
            .recv_timeout(TIMEOUT)
            .expect("IPC load did not start");
        let event = subscription.action(&["test-action", "--expected-revision", "3"]);
        assert_eq!(event["revision"], 4);
        assert_eq!(event["counter"], 4);
        exercise();
        stop.send(()).unwrap();
        let replies = load.join().unwrap();
        eprintln!("{replies} snapshots across {CLIENTS} clients; revision 4 delivered under load");
    });
}
