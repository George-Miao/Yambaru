use std::fs::File;
use std::future::pending;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{env, io};

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn_blocking};
use futures_lite::future::or;
use nix::sys::signal::{SIGUSR1, SigSet};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use rustix::fs::{AtFlags, CWD, Mode, OFlags, linkat, open, openat};
use yambaru_wayland::{Export, ExportPermit, Screenshot, Session};

type Encoder = JoinHandle<io::Result<Image>>;

/// Desktop input never arms the signal handler. Each destination owns at
/// most one worker, and only the session thread can link a finished file.
pub(super) struct Outputs {
    signal: Option<Sink>,
    screenshot: Option<(Screenshot, Encoder)>,
}

pub(super) enum Wake {
    Signal(Event),
    Screenshot(io::Result<Image>),
}

impl Outputs {
    pub(super) fn new(connector: Option<String>, session: &Session) -> io::Result<Self> {
        Ok(Self {
            signal: connector.map(|name| Sink::new(name, session)).transpose()?,
            screenshot: None,
        })
    }

    pub(super) async fn wait(&mut self) -> io::Result<Wake> {
        let signal = async { wait(&mut self.signal).await.map(Wake::Signal) };
        let image = async {
            let Some((_, task)) = &mut self.screenshot else {
                return pending().await;
            };
            Ok(Wake::Screenshot(encoded(task).await))
        };
        or(signal, image).await
    }

    pub(super) fn dispatch(&mut self, session: &mut Session, event: Option<Wake>) {
        let signal = match event {
            None => None,
            Some(Wake::Signal(event)) => Some(event),
            Some(Wake::Screenshot(image)) => {
                let (receipt, _) = self.screenshot.take().expect("completed PNG worker");
                if session.finish_screenshot(receipt) {
                    match image.and_then(|image| image.publish()) {
                        Ok(path) => eprintln!("yambaru: screenshot saved: {}", path.display()),
                        Err(error) => eprintln!("yambaru: screenshot failed: {error}"),
                    }
                }
                None
            }
        };
        if let Some(sink) = &mut self.signal {
            sink.dispatch(session, signal);
        }
        if self.screenshot.is_none()
            && let Some((receipt, frame)) = session.take_screenshot()
        {
            self.screenshot = Some((receipt, encode(frame)));
        }
    }
}

fn encode(frame: Export) -> Encoder {
    spawn_blocking(move || {
        let dir = env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::other("missing XDG_RUNTIME_DIR"))?;
        Image::encode(Path::new(&dir), frame)
    })
}

async fn encoded(task: &mut Encoder) -> io::Result<Image> {
    task.await
        .unwrap_or_else(|_| Err(io::Error::other("PNG worker failed")))
}

/// A single flight from signal receipt to publication. Never queue another
/// generation's request behind a busy renderer or a slow filesystem.
struct Sink {
    signal: PollFd<SignalFd>,
    connector: String,
    permission: Option<Permission>,
    permit: Option<ExportPermit>,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Permission {
    lock: u64,
    privacy: u64,
}

impl Permission {
    fn current(session: &Session) -> Option<Self> {
        (!session.locked()).then(|| Self {
            lock: session.lock_revision(),
            privacy: session.privacy_revision(),
        })
    }
}

#[derive(Clone, Copy)]
struct Lease {
    generation: u64,
    permission: Permission,
}

impl Lease {
    fn current(session: &Session, connector: &str) -> io::Result<Self> {
        Ok(Self {
            permission: Permission::current(session).ok_or(io::ErrorKind::PermissionDenied)?,
            generation: session.export_generation(connector)?,
        })
    }

    fn check(self, live: io::Result<Self>, sources: bool) -> io::Result<()> {
        let live = live?;
        if self.permission != live.permission {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.generation != live.generation {
            return Err(io::Error::other("connector replaced during export"));
        }
        if !sources {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }
}

enum State {
    Idle,
    Rendering(Lease),
    Encoding {
        lease: Lease,
        revoked: Option<io::Error>,
        task: Encoder,
    },
}

pub(super) enum Event {
    Request,
    Encoded(io::Result<Image>),
}

async fn wait(sink: &mut Option<Sink>) -> io::Result<Event> {
    let Some(sink) = sink else {
        return pending().await;
    };
    let encode = async {
        let State::Encoding { task, .. } = &mut sink.state else {
            return pending().await;
        };
        Ok(Event::Encoded(encoded(task).await))
    };
    let signal = async {
        loop {
            sink.signal.read_ready().await?;
            if sink.signal.read_signal()?.is_some() {
                return Ok(Event::Request);
            }
        }
    };
    or(encode, signal).await
}

impl Sink {
    fn new(connector: String, session: &Session) -> io::Result<Self> {
        Self::open(connector, Permission::current(session))
    }

    fn open(connector: String, permission: Option<Permission>) -> io::Result<Self> {
        let mut mask = SigSet::empty();
        mask.add(SIGUSR1);
        let fd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
        Ok(Self {
            signal: PollFd::new(fd)?,
            connector,
            permission,
            permit: None,
            state: State::Idle,
        })
    }

    fn ingress(&mut self, permission: Option<Permission>, event: Option<Event>) -> Option<Event> {
        if self.permission == permission {
            return event;
        }
        // Neither a pre-read USR1 nor a coalesced signal can authorize a
        // request across unlock or a privacy change, even a complete cycle.
        // Keep rejecting requests until draining succeeds, but always retire
        // an encoder completion against its original lease.
        match self.signal.read_signal() {
            Ok(_) => self.permission = permission,
            Err(error) => eprintln!("yambaru: SDR export failed: {error}"),
        }
        event.filter(|event| !matches!(event, Event::Request))
    }

    fn sources_current(&self, session: &Session) -> bool {
        self.permit
            .as_ref()
            .is_some_and(|permit| permit.current(session))
    }

    fn dispatch(&mut self, session: &mut Session, event: Option<Event>) {
        let event = self.ingress(Permission::current(session), event);
        let result = match self.state {
            State::Encoding { .. } => self.encoding(
                Lease::current(session, &self.connector),
                self.sources_current(session),
                event,
            ),
            State::Idle | State::Rendering(_) => self.advance(session, event),
        };
        if let Err(error) = result {
            eprintln!("yambaru: SDR export failed: {error}");
        }
    }

    fn advance(&mut self, session: &mut Session, event: Option<Event>) -> io::Result<()> {
        let busy = matches!(event, Some(Event::Request)) && !matches!(self.state, State::Idle);
        if let State::Rendering(lease) = self.state
            && let Some(result) = session.take_export()
        {
            let frame = match result.and_then(|frame| {
                lease.check(
                    Lease::current(session, &self.connector),
                    self.sources_current(session),
                )?;
                Ok(frame)
            }) {
                Ok(frame) => frame,
                Err(error) => {
                    self.release()?;
                    return Err(error);
                }
            };
            self.state = State::Encoding {
                lease,
                revoked: None,
                task: encode(frame),
            };
        }
        match event {
            None => (),
            Some(Event::Request) if busy => return Err(io::Error::other("export in progress")),
            Some(Event::Request) => {
                let lease = Lease::current(session, &self.connector)?;
                self.permit = Some(session.request_export(&self.connector)?);
                self.state = State::Rendering(lease);
            }
            Some(Event::Encoded(_)) => unreachable!("only an active encoder can finish"),
        }
        Ok(())
    }

    fn encoding(
        &mut self,
        live: io::Result<Lease>,
        sources: bool,
        event: Option<Event>,
    ) -> io::Result<()> {
        let State::Encoding { lease, revoked, .. } = &mut self.state else {
            unreachable!("no active encoder");
        };
        // Observe every dispatch, not just completion. A head can lose its
        // confirmed signal and recover without changing generation.
        if revoked.is_none() {
            *revoked = lease.check(live, sources).err();
        }
        let result = match event {
            None => return Ok(()),
            Some(Event::Request) => return Err(io::Error::other("export in progress")),
            Some(Event::Encoded(image)) => match revoked.take() {
                None => image.and_then(|image| image.publish()),
                Some(error) => Err(error),
            },
        };
        self.release()?;
        eprintln!("yambaru: SDR export saved: {}", result?.display());
        Ok(())
    }

    fn release(&mut self) -> io::Result<()> {
        // An encoder wake can win over a simultaneous signal. USR1 is a
        // standard signal: one nonblocking read drains any coalesced request.
        let pending = self.signal.read_signal();
        self.permit = None;
        self.state = State::Idle;
        if pending?.is_some() {
            eprintln!("yambaru: SDR export failed: export in progress");
        }
        Ok(())
    }
}

/// The worker can only produce an unnamed inode. A completed PNG is linked
/// exactly once by the session owner, after checking the live generation.
pub(super) struct Image {
    directory: File,
    file: File,
    path: PathBuf,
}

impl Image {
    fn encode(path: &Path, mut frame: Export) -> io::Result<Self> {
        let pixels = u64::from(frame.width) * u64::from(frame.height);
        if pixels == 0 || pixels > 8192 * 4320 || pixels * 4 != frame.bgra.len() as u64 {
            return Err(io::Error::other("unsupported SDR export extent"));
        }
        let directory = private_dir(path)?;
        let mut file = File::from(openat(
            &directory,
            ".",
            OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        for pixel in frame.bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            // XRGB's unused byte need not be opaque on a software target.
            pixel[3] = 255;
        }
        let mut encoder = png::Encoder::new(&mut file, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&frame.bgra)?;
        writer.finish()?;
        Ok(Self {
            directory,
            file,
            path: path.to_owned(),
        })
    }

    fn publish(&self) -> io::Result<PathBuf> {
        let current = private_dir(&self.path)?.metadata()?;
        let original = self.directory.metadata()?;
        if original.dev() != current.dev() || original.ino() != current.ino() {
            return Err(io::Error::other("runtime directory replaced"));
        }
        let name = format!("yambaru-sdr-{}.png", self.file.metadata()?.ino());
        linkat(
            CWD,
            format!("/proc/self/fd/{}", self.file.as_raw_fd()),
            &self.directory,
            name.as_str(),
            AtFlags::SYMLINK_FOLLOW,
        )?;
        Ok(self.path.join(name))
    }
}

fn private_dir(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::other("XDG_RUNTIME_DIR must be absolute"));
    }
    let directory = File::from(open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = directory.metadata()?;
    if meta.mode() & 0o777 != 0o700 || meta.uid() != rustix::process::getuid().as_raw() {
        return Err(io::Error::other(
            "expected an owner-only 0700 runtime directory",
        ));
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::io::BufReader;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn completed_png_needs_uninterrupted_live_presentation() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        let mask = SigSet::thread_get_mask().unwrap();
        let mut blocked = SigSet::empty();
        blocked.add(SIGUSR1);
        blocked.thread_block().unwrap();
        yambaru::Driver::Polling.runtime().unwrap().block_on(async {
            let initial = Permission {
                lock: 0,
                privacy: 0,
            };
            let unlocked = Permission { lock: 2, ..initial };
            let restored = Permission {
                privacy: 2,
                ..unlocked
            };
            let mut sink = Some(Sink::open("Virtual-1".into(), Some(initial)).unwrap());
            enum Loss {
                Presentation,
                Sources,
            }
            for (loss, permission, sources, failure) in [
                (
                    Some(Loss::Presentation),
                    initial,
                    true,
                    Some(io::ErrorKind::NotFound),
                ),
                // A lock cycle or privacy A -> B -> A between dispatches
                // invalidates the completed PNG on the same connector.
                (None, unlocked, true, Some(io::ErrorKind::PermissionDenied)),
                (None, restored, true, Some(io::ErrorKind::PermissionDenied)),
                // Source loss can precede completion or first be observed
                // on the dispatch that would link the file.
                (
                    Some(Loss::Sources),
                    restored,
                    true,
                    Some(io::ErrorKind::Interrupted),
                ),
                (None, restored, false, Some(io::ErrorKind::Interrupted)),
                (None, restored, true, None),
            ] {
                let lease = Lease {
                    generation: 7,
                    permission: sink.as_ref().unwrap().permission.unwrap(),
                };
                let path = dir.path().to_owned();
                let task = spawn_blocking(move || {
                    Image::encode(
                        &path,
                        Export {
                            width: 1,
                            height: 1,
                            bgra: vec![0, 70, 125, 255],
                        },
                    )
                });
                sink.as_mut().unwrap().state = State::Encoding {
                    lease,
                    revoked: None,
                    task,
                };
                let event = wait(&mut sink).await.unwrap();
                let sink = sink.as_mut().unwrap();
                if let Some(loss) = loss {
                    // The PNG is complete but unlinked. Recovery before
                    // processing the completion cannot restore permission.
                    let (live, sources) = match loss {
                        Loss::Presentation => (Err(io::ErrorKind::NotFound.into()), true),
                        Loss::Sources => (Ok(lease), false),
                    };
                    sink.encoding(live, sources, None).unwrap();
                }
                nix::sys::signal::raise(SIGUSR1).unwrap();
                let event = sink.ingress(Some(permission), Some(event));
                let result = sink.encoding(
                    Ok(Lease {
                        permission,
                        ..lease
                    }),
                    sources,
                    event,
                );
                assert!(matches!(sink.state, State::Idle));
                assert!(sink.signal.read_signal().unwrap().is_none());
                if let Some(failure) = failure {
                    assert_eq!(result.unwrap_err().kind(), failure);
                    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
                } else {
                    result.unwrap();
                    let path = fs::read_dir(dir.path())
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .path();
                    assert_eq!(path.extension().unwrap(), "png");
                    fs::remove_file(path).unwrap();
                }
            }

            // A request already read by the event loop and one still in
            // signalfd both predate this policy. Only a new signal may pass.
            let next = Some(Permission {
                privacy: 3,
                ..restored
            });
            nix::sys::signal::raise(SIGUSR1).unwrap();
            let request = wait(&mut sink).await.unwrap();
            nix::sys::signal::raise(SIGUSR1).unwrap();
            let active = sink.as_mut().unwrap();
            assert!(active.ingress(next, Some(request)).is_none());
            assert!(active.signal.read_signal().unwrap().is_none());
            nix::sys::signal::raise(SIGUSR1).unwrap();
            let request = wait(&mut sink).await.unwrap();
            assert!(matches!(
                sink.as_mut().unwrap().ingress(next, Some(request)),
                Some(Event::Request)
            ));
        });
        mask.thread_set_mask().unwrap();
    }

    #[test]
    fn image_is_private_complete_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let mode = |bits| fs::set_permissions(dir.path(), Permissions::from_mode(bits)).unwrap();
        let encode = || {
            Image::encode(
                dir.path(),
                Export {
                    width: 1,
                    height: 1,
                    bgra: vec![20, 42, 235, 0],
                },
            )
        };
        mode(0o700);
        let image = encode().unwrap();
        mode(0o755);
        assert!(encode().is_err());
        assert!(image.publish().is_err());
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
        mode(0o700);
        let path = image.publish().unwrap();
        assert_eq!(
            image.publish().unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let file = File::open(path).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        let mut decoder = png::Decoder::new(BufReader::new(file)).read_info().unwrap();
        assert!(decoder.info().srgb.is_some());
        let mut pixel = [0; 4];
        decoder.next_frame(&mut pixel).unwrap();
        assert_eq!(pixel, [235, 42, 20, 255]);
    }
}
