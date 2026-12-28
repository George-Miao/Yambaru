use std::future::pending;
use std::path::Path;
use std::sync::mpsc;
use std::{io, thread};

use yambaru::{Driver, TestInput, next};
use yambaru_core::{OutputId, WorkspaceId};
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::Session;

use super::common::{Client, DISPLAY, TIMEOUT};

pub(super) fn attach(client: &mut Client, width: i32, color: [u8; 3]) {
    let id = client.client.commit_acked(width, 480, color).unwrap();
    client.expect(Event::Frame(id));
}

pub(super) fn head(session: &Session, id: usize) -> (OutputId, WorkspaceId) {
    let output = session.workspace_output(id).unwrap();
    let desktop = session.workspace_scene().unwrap().desktop();
    (output, desktop.active(output).unwrap())
}

pub(super) fn pixel(session: &Session, output: usize, x: usize, y: usize) -> [u8; 3] {
    session.workspace_pixel(output, x, y).unwrap()
}

type Action = Box<dyn FnOnce(&mut Session) + Send>;

struct Call {
    run: Action,
    after: After,
}

enum After {
    Dispatch,
    Frame(Box<dyn FnMut(&Session) -> bool + Send>),
    Deadline(Action),
}

pub(super) struct Server(async_channel::Sender<Call>);

impl Server {
    // Execute on the display thread. Every call is separated from the next by
    // dispatch, just like queued fixture input in yambaru::run_test.
    pub(super) fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> T {
        let (send, reply) = mpsc::channel();
        self.0
            .try_send(Call {
                run: Box::new(move |session| send.send(f(session)).unwrap()),
                after: After::Dispatch,
            })
            .expect("session command queue stalled");
        reply.recv_timeout(TIMEOUT).expect("session did not reply")
    }

    pub(super) fn refresh(&self, change: impl FnOnce(&mut Session) + Send + 'static) {
        self.frames(change, |_| true);
    }

    // Inspect consecutive real presentations without injecting any further
    // input or allowing scheduling of the test thread to skip a frame.
    pub(super) fn frames(
        &self,
        change: impl FnOnce(&mut Session) + Send + 'static,
        mut done: impl FnMut(&Session) -> bool + Send + 'static,
    ) {
        let (send, reply) = mpsc::channel();
        self.0
            .try_send(Call {
                run: Box::new(change),
                after: After::Frame(Box::new(move |session| {
                    if !done(session) {
                        return false;
                    }
                    send.send(()).unwrap();
                    true
                })),
            })
            .expect("session command queue stalled");
        reply
            .recv_timeout(TIMEOUT)
            .expect("session did not refresh");
    }

    // Arm and handle a real deadline in one command: neither client scheduling
    // nor an intervening wake can dispatch the due frame before the second
    // edit.
    pub(super) fn at_deadline<T: Send + 'static>(
        &self,
        start: impl FnOnce(&mut Session) + Send + 'static,
        due: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> T {
        let (send, reply) = mpsc::channel();
        self.0
            .try_send(Call {
                run: Box::new(start),
                after: After::Deadline(Box::new(move |session| send.send(due(session)).unwrap())),
            })
            .expect("session command queue stalled");
        reply
            .recv_timeout(TIMEOUT)
            .expect("session missed deadline")
    }

    pub(super) fn input(&self, event: TestInput) {
        self.call(move |session| session.input(event));
    }
}

type Bind = fn(&str, fn()) -> io::Result<Session>;

async fn serve(
    queue: async_channel::Receiver<Call>,
    bound: mpsc::Sender<()>,
    bind: Bind,
) -> io::Result<()> {
    let mut session = bind(DISPLAY, || panic!("unexpected binding"))?;
    bound.send(()).unwrap();
    let result = async {
        while session.dispatch()? {
            if let Some(call) = next(session.ready(), session.deadline(), queue.recv()).await? {
                match call {
                    Ok(call) => {
                        let mut before = session.workspace_frame();
                        (call.run)(&mut session);
                        match call.after {
                            After::Dispatch => {}
                            After::Frame(mut done) => loop {
                                if !session.dispatch()? {
                                    return Err(io::Error::other("session exited before refresh"));
                                }
                                if session.workspace_frame() != before {
                                    if done(&session) {
                                        break;
                                    }
                                    before = session.workspace_frame();
                                }
                                next(session.ready(), session.deadline(), pending::<()>()).await?;
                            },
                            After::Deadline(due) => {
                                assert!(session.dispatch()?);
                                let at = session.deadline().expect("outstanding layout wait");
                                next(pending::<io::Result<()>>(), Some(at), pending::<()>())
                                    .await?;
                                due(&mut session);
                            }
                        }
                    }
                    Err(_) => return Ok(()),
                }
            }
        }
        Err(io::Error::other("headless session exited early"))
    }
    .await;
    result.and(session.drain().await)
}

pub(super) fn run(runtime: &Path, exercise: impl FnOnce(&Server)) {
    run_with(runtime, Session::bind_workspaces, exercise);
}

pub(super) fn run_with(runtime: &Path, bind: Bind, exercise: impl FnOnce(&Server)) {
    let (tx, rx) = async_channel::bounded(1);
    let (bound, ready) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(|| Driver::Polling.runtime()?.block_on(serve(rx, bound, bind)));
        let server = Server(tx);
        // A client may connect before issuing any command to the display
        // thread.
        ready.recv_timeout(TIMEOUT).expect("display did not bind");
        exercise(&server);
        drop(server);
        worker.join().unwrap().unwrap();
    });
    for name in [DISPLAY, "child.lock"] {
        assert!(!runtime.join(name).exists(), "leaked {name}");
    }
}
