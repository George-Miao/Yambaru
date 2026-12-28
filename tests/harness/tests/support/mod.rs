use std::path::Path;
use std::sync::mpsc;
use std::thread;

use yambaru::{Backend, Driver, TestInput};
use yambaru_harness::ClientEvent as Event;

mod common;
pub(super) use common::*;

pub(super) struct Input(async_channel::Sender<TestInput>);

impl Input {
    pub(super) fn send(&self, event: TestInput) {
        self.0.try_send(event).expect("session input stalled");
    }
}

pub(super) fn session<T>(
    runtime: &Path,
    driver: Driver,
    backend: Backend,
    run: impl FnOnce(&Input) -> T,
) -> T {
    let (tx, rx) = async_channel::bounded(16);
    let (shutdown, stop) = async_channel::bounded::<()>(1);
    let (ready, started) = mpsc::channel();
    let server = thread::spawn(move || {
        yambaru::run_test(
            driver,
            backend,
            DISPLAY,
            rx,
            || ready.send(()).unwrap(),
            async {
                let _ = stop.recv().await;
            },
        )
    });
    match started.recv_timeout(TIMEOUT) {
        Ok(()) => (),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("startup failed: {:?}", server.join()),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("session startup timed out"),
    }
    let input = Input(tx);
    let result = run(&input);
    shutdown.close();
    server.join().unwrap().unwrap();
    for name in [DISPLAY, "child.lock", IPC] {
        assert!(!runtime.join(name).exists(), "leaked {name} socket");
    }
    eprintln!("{driver:?}: session completed and sockets retired");
    result
}

impl Client {
    pub(super) fn new(runtime: &Path, name: &'static str) -> Self {
        Self::configured(runtime, name, 640, 480)
    }

    pub(super) fn close(mut self, input: &Input) {
        input.send(TestInput::Close);
        self.expect(Event::Close);
        self.pending.extend(self.client.close().unwrap());
        for id in 1..=self.last {
            let releases = self
                .pending
                .iter()
                .filter(|event| **event == Event::Released(id))
                .count();
            assert_eq!(releases, 1, "{} buffer {id} release count", self.name);
        }
        assert!(!self.pending.iter().any(|e| matches!(e, Event::Frame(_))));
    }
}
