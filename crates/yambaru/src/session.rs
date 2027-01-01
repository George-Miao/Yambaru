use std::future::pending;
use std::io;

use futures_lite::future::or;
use yambaru_ipc::Server;
use yambaru_wayland::{Session, TestInput};

use crate::export::Wake;
use crate::{Backend, Exports, next};

/// Serve both sockets on the current Compio thread until shutdown or host exit.
/// For an explicitly capture-enabled private display, block SIGUSR1 before
/// creating the runtime so every worker inherits the same mask.
pub async fn run(
    backend: Backend,
    socket: &str,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    serve(backend, socket, ready, shutdown, pending).await
}

/// Drive the same session from an isolated test process with an in-memory seat.
/// `ready` runs after both sockets are bound and the first dispatch succeeds.
/// This fixture does not own the process signal mask. Capture-enabled
/// private displays require the production entry point.
#[cfg(feature = "test-input")]
pub fn run_test(
    driver: crate::Driver,
    backend: Backend,
    socket: &str,
    inputs: async_channel::Receiver<TestInput>,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    if matches!(backend, Backend::Private(output) if output.capture_enabled()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    driver.runtime()?.block_on(serve(
        backend,
        socket,
        ready,
        async {
            shutdown.await;
            Ok(())
        },
        async || match inputs.recv().await {
            Ok(event) => event,
            Err(_) => pending().await,
        },
    ))
}

async fn serve(
    backend: Backend,
    socket: &str,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = io::Result<()>>,
    input: impl AsyncFn() -> TestInput,
) -> io::Result<()> {
    let server = Server::bind()?;
    let handle = server.handle();
    let mut session = Session::bind(socket, backend, move || handle.binding())?;
    enum Event {
        Input(TestInput),
        Export(Wake),
    }
    let display = async {
        if !session.dispatch()? {
            return Ok(());
        }
        // Arm only after the initial frame, before the operator can observe
        // readiness. Earlier signals cannot authorize later content.
        let mut exports = match backend {
            Backend::Private(output) if output.capture_enabled() => {
                Some(Exports::virtual_display(&session)?)
            }
            _ => None,
        };
        ready();
        loop {
            let wake = async {
                let Some(exports) = &mut exports else {
                    return pending().await;
                };
                exports.wait().await.map(Event::Export)
            };
            let events = or(wake, async { Ok(Event::Input(input().await)) });
            let event = next(session.ready(), session.deadline(), events)
                .await?
                .transpose()?;
            let completion = match event {
                Some(Event::Input(event)) => {
                    session.input(event);
                    None
                }
                Some(Event::Export(event)) => Some(event),
                None => None,
            };
            if !session.dispatch()? {
                return Ok(());
            }
            if let Some(exports) = &mut exports {
                exports.dispatch(&mut session, completion);
            }
        }
    };
    // The IPC server checks this future before every bounded batch. Never
    // cancel the server on a display error: first settle admitted requests.
    let mut result = Ok(());
    let settled = server
        .run(async { result = or(shutdown, display).await })
        .await;
    // Drain even on an initial dispatch error, preserving the first failure.
    let drained = session.drain().await;
    result.and(settled).and(drained)
}

#[cfg(all(test, feature = "test-input"))]
#[test]
fn fixture_rejects_signal_capture_before_binding_sockets() {
    let output = yambaru_wayland::VirtualDisplay::new(640, 480, 60_000).unwrap();
    let (_, inputs) = async_channel::bounded(1);
    let result = run_test(
        crate::Driver::Polling,
        Backend::Private(output.allow_capture()),
        "private",
        inputs,
        || panic!("fixture accepted capture"),
        async {},
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
}
