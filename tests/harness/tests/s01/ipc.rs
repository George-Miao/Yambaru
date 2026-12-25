use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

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
        } else {
            let mut receipt = if revision == 1 {
                request(&["test-action", "--expected-revision", "0"], "applied")
            } else {
                request(&["test-action"], "applied")
            };
            assert_eq!(receipt["source"]["kind"], "ipc");
            receipt["type"] = "delta".into();
            let event = subscription.next();
            assert_eq!(event, receipt);
            event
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

// Keep more requests in flight than fit in one turn. Each connection must
// successfully complete a full burst before we begin testing frame/input wakes.
pub(super) fn under_load(runtime: &Path, exercise: impl FnOnce()) {
    const CLIENTS: usize = 8;
    const BURST: usize = 8;
    const REQUEST: &[u8] = br#"{"version":1,"id":1,"command":"snapshot"}"#;
    let mut burst = Vec::new();
    for _ in 0..BURST {
        burst.extend((REQUEST.len() as u32).to_be_bytes());
        burst.extend(REQUEST);
    }
    let running = AtomicBool::new(true);
    let replies = AtomicUsize::new(0);
    let (ready, rx) = mpsc::channel();
    thread::scope(|scope| {
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Relaxed);
            }
        }
        let _stop = Stop(&running);
        for _ in 0..CLIENTS {
            scope.spawn(|| {
                let mut stream = UnixStream::connect(runtime.join(IPC)).unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                let mut frame = Vec::new();
                let mut first = true;
                while running.load(Ordering::Relaxed) {
                    stream.write_all(&burst).unwrap();
                    for _ in 0..BURST {
                        let mut header = [0; 4];
                        stream.read_exact(&mut header).unwrap();
                        let size = u32::from_be_bytes(header) as usize;
                        assert!((1..=1 << 20).contains(&size));
                        frame.resize(size, 0);
                        stream.read_exact(&mut frame).unwrap();
                        let snapshot: Value = serde_json::from_slice(&frame).unwrap();
                        assert_eq!(snapshot["type"], "snapshot");
                        assert_eq!(snapshot["revision"], 3);
                    }
                    replies.fetch_add(BURST, Ordering::Relaxed);
                    if first {
                        ready.send(()).unwrap();
                        first = false;
                    }
                }
            });
        }
        for _ in 0..CLIENTS {
            rx.recv_timeout(TIMEOUT).expect("IPC load did not start");
        }
        exercise();
    });
    eprintln!("{} IPC snapshots under load", replies.into_inner());
}
