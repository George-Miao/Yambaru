use std::future::pending;
use std::io;

use futures_lite::future::or;
use yambaru_ipc::Server;
use yambaru_wayland::{Session, TestInput};

use crate::{Backend, next};

/// Serve both sockets on the current Compio thread until shutdown or host exit.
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
#[cfg(feature = "test-input")]
pub fn run_test(
    driver: crate::Driver,
    backend: Backend,
    socket: &str,
    inputs: async_channel::Receiver<TestInput>,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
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
    let display = async {
        if !session.dispatch()? {
            return Ok(());
        }
        ready();
        loop {
            if let Some(event) = next(session.ready(), session.deadline(), input()).await? {
                session.input(event);
            }
            if !session.dispatch()? {
                return Ok(());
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
