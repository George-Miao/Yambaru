use std::env;
use std::fs::File;
use std::future::pending;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn_blocking};
use futures_lite::future::or;
use nix::sys::signal::{SIGUSR1, SigSet};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use rustix::fs::{AtFlags, CWD, Mode, OFlags, linkat, open, openat};
use yambaru_wayland::{Export, Session};

/// A single flight from signal receipt to publication. Never queue another
/// generation's request behind a busy renderer or a slow filesystem.
pub(super) struct Sink {
    signal: PollFd<SignalFd>,
    connector: String,
    state: State,
}

enum State {
    Idle,
    Rendering(u64),
    Encoding {
        generation: u64,
        revoked: Option<io::Error>,
        task: JoinHandle<io::Result<Image>>,
    },
}

pub(super) enum Event {
    Request,
    Encoded(io::Result<Image>),
}

pub(super) async fn wait(sink: &mut Option<Sink>) -> io::Result<Event> {
    let Some(sink) = sink else {
        return pending().await;
    };
    let encode = async {
        let State::Encoding { task, .. } = &mut sink.state else {
            return pending().await;
        };
        let image = task
            .await
            .unwrap_or_else(|_| Err(io::Error::other("PNG worker failed")));
        Ok(Event::Encoded(image))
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
    pub(super) fn new(connector: String) -> io::Result<Self> {
        let mut mask = SigSet::empty();
        mask.add(SIGUSR1);
        let fd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
        Ok(Self {
            signal: PollFd::new(fd)?,
            connector,
            state: State::Idle,
        })
    }

    pub(super) fn dispatch(&mut self, session: &mut Session, event: Option<Event>) {
        let result = match self.state {
            State::Encoding { .. } => {
                self.encoding(session.export_generation(&self.connector), event)
            }
            State::Idle | State::Rendering(_) => self.advance(session, event),
        };
        if let Err(error) = result {
            eprintln!("yambaru: SDR export failed: {error}");
        }
    }

    fn advance(&mut self, session: &mut Session, event: Option<Event>) -> io::Result<()> {
        let busy = matches!(event, Some(Event::Request)) && !matches!(self.state, State::Idle);
        if let State::Rendering(generation) = self.state
            && let Some(result) = session.take_export()
        {
            let frame = match result.and_then(|frame| {
                check(generation, session.export_generation(&self.connector))?;
                Ok(frame)
            }) {
                Ok(frame) => frame,
                Err(error) => {
                    self.release()?;
                    return Err(error);
                }
            };
            self.state = State::Encoding {
                generation,
                revoked: None,
                task: spawn_blocking(move || {
                    let dir = env::var_os("XDG_RUNTIME_DIR")
                        .ok_or_else(|| io::Error::other("missing XDG_RUNTIME_DIR"))?;
                    Image::encode(Path::new(&dir), frame)
                }),
            };
        }
        match event {
            None => (),
            Some(Event::Request) if busy => return Err(io::Error::other("export in progress")),
            Some(Event::Request) => {
                let generation = session.export_generation(&self.connector)?;
                session.request_export(&self.connector)?;
                self.state = State::Rendering(generation);
            }
            Some(Event::Encoded(_)) => unreachable!("only an active encoder can finish"),
        }
        Ok(())
    }

    fn encoding(&mut self, live: io::Result<u64>, event: Option<Event>) -> io::Result<()> {
        let State::Encoding {
            generation,
            revoked,
            ..
        } = &mut self.state
        else {
            unreachable!("no active encoder");
        };
        // Observe every dispatch, not just completion. A head can lose its
        // confirmed signal and recover without changing generation.
        if revoked.is_none() {
            *revoked = check(*generation, live).err();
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
        self.state = State::Idle;
        if pending?.is_some() {
            eprintln!("yambaru: SDR export failed: export in progress");
        }
        Ok(())
    }
}

fn check(generation: u64, live: io::Result<u64>) -> io::Result<()> {
    if generation != live? {
        return Err(io::Error::other("connector replaced during export"));
    }
    Ok(())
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
            let mut sink = Some(Sink::new("Virtual-1".into()).unwrap());
            for revoked in [true, false] {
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
                    generation: 7,
                    revoked: None,
                    task,
                };
                let event = wait(&mut sink).await.unwrap();
                let sink = sink.as_mut().unwrap();
                if revoked {
                    // The PNG is complete but unlinked. A temporary loss of
                    // presentation must remain fatal even after recovery.
                    sink.encoding(Err(io::ErrorKind::NotFound.into()), None)
                        .unwrap();
                }
                nix::sys::signal::raise(SIGUSR1).unwrap();
                let result = sink.encoding(Ok(7), Some(event));
                assert!(sink.signal.read_signal().unwrap().is_none());
                if revoked {
                    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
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
                    bgra: vec![20, 42, 235, 255],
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
