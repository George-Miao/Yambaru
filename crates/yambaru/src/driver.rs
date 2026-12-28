use std::future::pending;
use std::io;
use std::pin::pin;
use std::time::Instant;

use compio::driver::{DriverType, ProactorBuilder};
use compio::runtime::Runtime;
use compio::time::sleep_until;
use futures_lite::future::{or, poll_once, yield_now};

/// Select the local completion driver. Only automatic selection permits
/// fallback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Driver {
    #[default]
    Auto,

    #[value(name = "io-uring")]
    IoUring,

    Polling,
}

impl Driver {
    /// Build on the thread that will own the session.
    pub fn runtime(self) -> io::Result<Runtime> {
        let mut proactor = ProactorBuilder::new();
        match self {
            Self::Auto => (),
            Self::IoUring => {
                proactor.driver_type(DriverType::IoUring);
            }
            Self::Polling => {
                proactor.driver_type(DriverType::Poll);
            }
        }
        Runtime::builder()
            .with_proactor(proactor)
            .event_interval(16)
            .build()
    }
}

/// Wait for queued input, descriptor readiness or the next session deadline.
///
/// Run a full dispatch after each wake, including when queued input wins.
/// Recompute the deadline after dispatch. Both futures must be
/// cancellation-safe.
pub async fn next<T>(
    ready: impl Future<Output = io::Result<()>>,
    deadline: Option<Instant>,
    input: impl Future<Output = T>,
) -> io::Result<Option<T>> {
    let timer = async {
        match deadline {
            Some(at) => sleep_until(at).await,
            None => pending().await,
        }
        Ok(())
    };
    let wake = async { or(ready, timer).await.map(|()| None) };
    let mut wait = pin!(or(async { Ok(Some(input.await)) }, wake));
    if let Some(event) = poll_once(wait.as_mut()).await {
        // Immediate work, including nested idles, must not starve local tasks.
        yield_now().await;
        event
    } else {
        wait.await
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use compio::runtime::fd::PollFd;
    use compio::time::{sleep, timeout};
    use futures_lite::future::zip;

    use super::*;

    #[test]
    fn polling() {
        let runtime = Driver::Polling.runtime().unwrap();
        assert!(runtime.driver_type().is_polling());
        exercise(runtime);
    }

    #[test]
    fn io_uring() {
        let runtime = match Driver::IoUring.runtime() {
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EPERM | libc::EACCES | libc::ENOSYS)
                ) =>
            {
                eprintln!("io_uring unavailable: {e}");
                return;
            }
            result => result.unwrap(),
        };
        assert!(runtime.driver_type().is_iouring());
        exercise(runtime);
    }

    fn exercise(runtime: Runtime) {
        runtime.block_on(async {
            timeout(Duration::from_secs(2), async {
                earlier_deadline().await;
                nested_idles().await;
                remove_source().await;
            })
            .await
            .expect("driver failed to wake");
        });
    }

    async fn earlier_deadline() {
        let (fd, _peer) = UnixStream::pair().unwrap();
        let fd = PollFd::new(fd).unwrap();
        let (tx, rx) = async_channel::bounded(1);
        let late = Instant::now() + Duration::from_secs(10);
        let update = async {
            sleep(Duration::from_millis(5)).await;
            tx.send(Instant::now() + Duration::from_millis(20))
                .await
                .unwrap();
        };
        let (_, wake) = zip(update, next(fd.read_ready(), Some(late), rx.recv())).await;
        let early = wake.unwrap().unwrap().unwrap();
        let mut polls = 0;
        let quiet = poll_fn(|cx| {
            polls += 1;
            fd.poll_read_ready(cx)
        });
        assert_eq!(
            next(quiet, Some(early), pending::<()>()).await.unwrap(),
            None
        );
        assert!(Instant::now() >= early);
        assert!(polls < 16, "spinning while idle: {polls} polls");
    }

    async fn nested_idles() {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(7).unwrap();
        let queued = next(pending(), None, rx.recv()).await.unwrap();
        assert_eq!(queued, Some(Ok(7)));

        // An idle schedules another idle on every turn. A concurrent task
        // must still be able to wake the session independently of this queue.
        let (stop, shutdown) = async_channel::bounded(1);
        let task = compio::runtime::spawn(async move { stop.send(()).await.unwrap() });
        for _ in 0..16 {
            let event = next(pending(), Some(Instant::now()), shutdown.recv())
                .await
                .unwrap();
            if event == Some(Ok(())) {
                task.await.unwrap();
                return;
            }
        }
        panic!("immediate work starved a local task");
    }

    async fn remove_source() {
        let (fd, mut peer) = UnixStream::pair().unwrap();
        let fd = PollFd::new(fd).unwrap();
        peer.write_all(b"w").unwrap();
        next(fd.read_ready(), None, pending::<()>()).await.unwrap();
        let mut byte = [0];
        (&*fd).read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"w");
        // Cancel a live readiness registration, not just a dormant descriptor.
        assert!(poll_once(fd.read_ready()).await.is_none());
        drop(fd);
        let peer = PollFd::new(peer).unwrap();
        peer.read_ready().await.unwrap();
        assert_eq!((&*peer).read(&mut byte).unwrap(), 0);
    }
}
