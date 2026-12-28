use std::io;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use yambaru::{Driver, next};
use yambaru_wayland::{Session, Target, TestInput};

const LIMIT: Duration = Duration::from_secs(5);

pub(super) enum Command {
    Connect(u64, UnixStream),
    Input(TestInput),
}

struct Request {
    command: Command,
    done: mpsc::SyncSender<()>,
}

#[derive(Clone)]
pub(super) struct Control {
    tx: Sender<Request>,
    pub start: Instant,
}

impl Control {
    // WLCS callbacks are synchronous. Don't let the next client roundtrip race
    // an input or placement still queued on the session thread.
    pub fn apply(&self, command: Command) {
        let (done, ack) = mpsc::sync_channel(1);
        self.tx
            .try_send(Request { command, done })
            .expect("WLCS session must accept one request at a time");
        ack.recv_timeout(LIMIT).expect("WLCS command not completed");
    }
}

pub(super) struct Headless {
    pub control: Control,
    stopped: mpsc::Receiver<io::Result<()>>,
    worker: JoinHandle<()>,
}

impl Headless {
    pub fn start() -> Self {
        let (tx, rx) = async_channel::bounded(1);
        let (end, stopped) = mpsc::sync_channel(1);
        let control = Control {
            tx,
            start: Instant::now(),
        };
        let worker = thread::spawn(move || {
            let result = Driver::Auto
                .runtime()
                .and_then(|runtime| runtime.block_on(run(rx)));
            let _ = end.send(result);
        });
        Self {
            control,
            stopped,
            worker,
        }
    }

    pub fn stop(self) {
        // Close even when a WLCS pointer handle still owns a sender.
        self.control.tx.close();
        let result = self.stopped.recv_timeout(LIMIT);
        if matches!(result, Err(mpsc::RecvTimeoutError::Timeout)) {
            // The binding catches panics. Do not continue into another test
            // with a live thread running code from an unloadable module.
            eprintln!("Timed out stopping the WLCS session");
            std::process::abort();
        }
        self.worker.join().expect("WLCS session panicked");
        result
            .expect("missing session exit status")
            .expect("WLCS session failed");
    }
}

async fn run(rx: Receiver<Request>) -> io::Result<()> {
    // WLCS places a 400x500 popup parent at (500, 500). Start off the
    // initial client surfaces so tests can observe their first pointer entry.
    let target = Target::Virtual {
        width: 1280,
        height: 1024,
    };
    let mut session = Session::bind("yambaru-wlcs", target, || {
        unreachable!("WLCS does not inject keyboard shortcuts")
    })?;
    session.input(TestInput::Motion(1279.0, 1023.0, 0));
    let mut completed: Option<mpsc::SyncSender<()>> = None;
    while session.dispatch()? {
        if let Some(done) = completed.take() {
            let _ = done.send(());
        }
        let Some(request) = next(session.ready(), session.deadline(), rx.recv()).await? else {
            continue;
        };
        let Ok(Request { command, done }) = request else {
            return Ok(());
        };
        match command {
            Command::Connect(id, stream) => session.connect_test(id, stream)?,
            Command::Input(input) => session.input(input),
        }
        completed = Some(done);
    }
    Err(io::Error::other("headless display unexpectedly closed"))
}
