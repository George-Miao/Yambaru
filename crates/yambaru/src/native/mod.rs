mod config;
mod report;

use std::cell::RefCell;
use std::future::{pending, poll_fn};
use std::io;
use std::pin::pin;

use futures_lite::future::or;
use yambaru::next;
use yambaru_ipc::Server;
use yambaru_wayland::Session;
use yambaru_wayland::native::Config;

pub(super) use config::Source;

pub(super) async fn run(
    socket: &str,
    driver: Option<&str>,
    source: Option<Source>,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let mut shutdown = pin!(shutdown);
    let config = match &source {
        None => Config::default(),
        Some(file) => {
            let stop = async { shutdown.as_mut().await.map(|()| None) };
            let Some(config) = or(stop, async { file.load().await.map(Some) }).await? else {
                return Ok(());
            };
            config
        }
    };
    let server = Server::bind()?;
    let handle = server.handle();
    let session = Session::bind_native(socket, driver, config, move || handle.binding())?;

    // The display, reload and explicit snapshot callback share one thread.
    // Never hold a borrow while another source can be polled.
    let session = RefCell::new(session);
    let display = async {
        if !session.borrow_mut().dispatch()? {
            return Ok(());
        }
        ready();
        loop {
            let deadline = session.borrow().deadline();
            let ready = poll_fn(|cx| session.borrow().poll_ready(cx));
            next(ready, deadline, pending::<()>()).await?;
            if !session.borrow_mut().dispatch()? {
                return Ok(());
            }
        }
    };
    let reload = async {
        let Some(source) = source else {
            return pending().await;
        };
        source
            .watch(|config| session.borrow_mut().reload_native(config))
            .await
    };
    let mut result = Ok(());
    let stop = async { result = or(shutdown, or(display, reload)).await };
    let settled = server
        .run_native(stop, || report::sample(&session.borrow()))
        .await;
    // All snapshot and hot-reload callbacks are gone. Retire outstanding GPU
    // and scanout uses before dropping the display or releasing its seat.
    let drained = session.into_inner().drain().await;
    result.and(settled).and(drained)
}
