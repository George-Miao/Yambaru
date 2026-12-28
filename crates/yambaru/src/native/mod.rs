mod config;
mod export;
mod report;

use std::cell::{Cell, RefCell};
use std::future::{pending, poll_fn};
use std::io;
use std::pin::pin;
use std::task::Poll;

pub(super) use config::Source;
use futures_lite::future::or;
use yambaru::next;
use yambaru_ipc::Server;
use yambaru_wayland::Session;
use yambaru_wayland::native::Config;

pub(super) async fn run(
    socket: &str,
    driver: Option<&str>,
    source: Option<Source>,
    connector: Option<String>,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let mut shutdown = pin!(shutdown);
    let config = match &source {
        None => config::ProfileSet::default(),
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
    let mut session = bind(socket, driver, config.pads, move || handle.binding())?;
    let private_apps = config.graphics.private_apps.clone();
    session.configure_graphics(config.graphics)?;
    let mut export = connector.map(export::Sink::new).transpose()?;

    // The display, reload and explicit snapshot callback share one thread.
    // Never hold a borrow while another source can be polled.
    let session = RefCell::new(session);
    let reconfigured = Cell::new(false);
    let display = async {
        if !session.borrow_mut().dispatch()? {
            return Ok(());
        }
        ready();
        loop {
            let deadline = session.borrow().deadline();
            let ready = poll_fn(|cx| {
                if reconfigured.replace(false) {
                    return Poll::Ready(Ok(()));
                }
                session.borrow().poll_ready(cx)
            });
            let event = next(ready, deadline, export::wait(&mut export))
                .await?
                .transpose()?;
            let mut session = session.borrow_mut();
            if !session.dispatch()? {
                return Ok(());
            }
            if let Some(export) = &mut export {
                export.dispatch(&mut session, event);
            }
        }
    };
    let reload = async {
        let Some(source) = source else {
            return pending().await;
        };
        source
            .watch(|config| {
                if config.graphics.private_apps != private_apps {
                    return Err(io::Error::other(
                        "changing protected apps requires a restart",
                    ));
                }
                let mut session = session.borrow_mut();
                // Install graphics first: pad profiles have already passed
                // validation.
                session.configure_graphics(config.graphics)?;
                session.reload_native(config.pads)?;
                reconfigured.set(true);
                Ok(())
            })
            .await
    };
    let mut result = Ok(());
    // Poll reload first so the display sees any changed deadline in this turn.
    let stop = async { result = or(shutdown, or(reload, display)).await };
    let settled = server
        .run_native(stop, || report::sample(&session.borrow()))
        .await;
    // All snapshot and hot-reload callbacks are gone. Retire outstanding GPU
    // and scanout uses before dropping the display or releasing its seat.
    let drained = session.into_inner().drain().await;
    result.and(settled).and(drained)
}

fn bind(
    socket: &str,
    driver: Option<&str>,
    config: Config,
    binding: impl FnMut() + 'static,
) -> io::Result<Session> {
    #[cfg(feature = "test-input")]
    if driver == Some("vkms") && std::env::var("YAMBARU_RENDER_VKMS").as_deref() == Ok("1") {
        let renderer = yambaru_render::Renderer::new(None).map_err(io::Error::other)?;
        return Session::bind_vkms(socket, config, renderer, binding);
    }
    Session::bind_native(socket, driver, config, binding)
}
