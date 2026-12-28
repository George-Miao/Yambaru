use std::path::{Path, PathBuf};

use compio::runtime::Runtime;
use compio::time::timeout;
use yambaru::Driver;
use yambaru_ipc::{Change, Client, Command, Outcome, Request, Snapshot, Source};

use super::client::TIMEOUT;
use super::host::Host;
use super::mixed::ROUNDS;

// One dispatch fits in both the publisher's turn and the shared history.
// Leave the socket unread across many such turns, not one oversized batch.
const BURST: usize = 16;
const HISTORY: u64 = 64;

pub(super) struct Subscriber {
    client: Client,
    socket: PathBuf,
    runtime: Runtime,
    initial: Snapshot,
    report: Report,
    rounds: u32,
}

#[derive(Default)]
pub(super) struct Report {
    pub snapshots: usize,
    pub deltas: usize,
}

pub(super) fn subscribe(display: &Path) -> Subscriber {
    let socket = display.with_file_name("yambaru.sock");
    let runtime = Driver::Polling.runtime().unwrap();
    let mut report = Report::default();
    let (client, initial) = run(&runtime, async {
        let mut client = Client::send(&socket, Request::new(1, Command::Subscribe))
            .await
            .unwrap();
        let initial = report.read(&mut client, None).await;
        assert_eq!((initial.revision, initial.counter), (0, 0));
        (client, initial)
    });
    Subscriber {
        client,
        socket,
        runtime,
        initial,
        report,
        rounds: 0,
    }
}

impl Subscriber {
    pub fn pulse(&mut self, host: &Host) {
        assert!(self.rounds < ROUNDS);
        host.pulse(BURST);
        self.rounds += 1;
    }

    pub fn finish(mut self, host: &Host) -> Report {
        assert_eq!(self.rounds, ROUNDS);
        let changes = u64::from(self.rounds) * BURST as u64;
        let latest = advance(self.initial, changes);
        run(&self.runtime, async {
            // A separate request must complete before we relieve backpressure.
            let mut peer = Client::send(self.socket, Request::new(2, Command::Snapshot))
                .await
                .unwrap();
            assert_eq!(read(&mut peer).await, Outcome::Snapshot(latest));

            let mut state = self.initial;
            for _ in 0..changes {
                state = self.report.read(&mut self.client, Some(state)).await;
                if state == latest {
                    break;
                }
            }
            assert_eq!(state, latest);
            assert!(self.report.snapshots > 1, "subscriber never fell behind");
        });

        // A replacement alone does not prove that the same socket is live.
        host.pulse(1);
        let next = run(
            &self.runtime,
            self.report.read(&mut self.client, Some(latest)),
        );
        assert_eq!(next, advance(latest, 1));
        self.report
    }
}

impl Report {
    async fn read(&mut self, client: &mut Client, previous: Option<Snapshot>) -> Snapshot {
        match read(client).await {
            Outcome::Snapshot(state) => {
                if let Some(last) = previous {
                    let gap = state.revision.checked_sub(last.revision).unwrap();
                    assert!(gap > HISTORY, "replacement within retained history");
                    assert_eq!(state, advance(last, gap));
                }
                self.snapshots += 1;
                state
            }
            Outcome::Delta(Change {
                state,
                source: Source::Binding,
            }) => {
                assert_eq!(state, advance(previous.expect("missing baseline"), 1));
                self.deltas += 1;
                state
            }
            other => panic!("unexpected subscription reply: {other:?}"),
        }
    }
}

fn advance(state: Snapshot, n: u64) -> Snapshot {
    Snapshot {
        revision: state.revision + n,
        counter: state.counter + n,
        ..state
    }
}

async fn read(client: &mut Client) -> Outcome {
    client
        .next()
        .await
        .unwrap()
        .expect("IPC disconnected")
        .result
}

fn run<T>(runtime: &Runtime, task: impl Future<Output = T>) -> T {
    runtime.block_on(async { timeout(TIMEOUT, task).await.expect("IPC stalled") })
}
