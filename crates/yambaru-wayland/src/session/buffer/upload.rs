use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    os::fd::AsFd,
    pin::Pin,
    rc::{Rc, Weak},
    task::{Context, Poll, Waker},
    time::Instant,
};

use compio::runtime::{JoinHandle, spawn, spawn_blocking};
use smithay::wayland::shm::with_buffer_contents;
use wayland_protocols::wp::{
    linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_surface_v1,
    linux_explicit_synchronization::zv1::server::zwp_linux_buffer_release_v1::ZwpLinuxBufferReleaseV1,
};
use wayland_server::{
    Resource,
    backend::ObjectId,
    protocol::{wl_buffer::WlBuffer, wl_shm},
};
use yambaru_render::{
    Error, Format, Layout, Pixels, Renderer, Texture,
    lease::{Commit, Lease, Read},
};

use super::{
    Plane, REFRESH, Wake,
    dmabuf::{Dma, LINEAR},
    fence::Fences,
    syncobj::Points,
};

/// Multiple attachments of one wl_buffer share one implicit busy period.
/// Explicit release points, in contrast, belong to individual commits.
#[derive(Default)]
pub(super) struct Releases {
    busy: RefCell<HashMap<ObjectId, Busy>>,
    failure: Cell<Option<io::Error>>,
}

#[derive(Default)]
struct Busy {
    users: usize,
    implicit: bool,
}

struct Use {
    releases: Rc<Releases>,
    buffer: WlBuffer,
    listener: Option<ZwpLinuxBufferReleaseV1>,
}

impl Drop for Use {
    fn drop(&mut self) {
        // Final lease retirement is already a completion guarantee. A
        // commit listener survives both extension and wl_buffer destruction.
        if let Some(release) = &self.listener
            && release.is_alive()
        {
            release.immediate_release();
        }
        let id = self.buffer.id();
        let mut busy = self.releases.busy.borrow_mut();
        let entry = busy.get_mut(&id).unwrap();
        entry.users -= 1;
        if entry.users == 0 && busy.remove(&id).unwrap().implicit && self.buffer.is_alive() {
            self.buffer.release();
        }
    }
}

impl Releases {
    pub fn check(&self) -> io::Result<()> {
        self.failure.take().map_or(Ok(()), Err)
    }

    pub fn attach(
        self: &Rc<Self>,
        renderer: &Renderer,
        id: Commit,
        buffer: WlBuffer,
        points: Option<Points>,
        fences: Fences,
    ) -> Option<Rc<Content>> {
        let mut busy = self.busy.borrow_mut();
        let entry = busy.entry(buffer.id()).or_default();
        entry.users += 1;
        entry.implicit |= points.is_none();
        drop(busy);
        let mut usage = Use {
            releases: self.clone(),
            buffer: buffer.clone(),
            listener: fences.release,
        };
        let report = move |_: Commit, result: io::Result<()>| {
            if let Err(error) = result {
                // A withdrawn display may still be reading this allocation.
                // Neither an explicit listener nor the last implicit user
                // can authorize reuse of that buffer during teardown.
                usage.listener = None;
                usage
                    .releases
                    .busy
                    .borrow_mut()
                    .get_mut(&usage.buffer.id())
                    .unwrap()
                    .implicit = false;
                usage.releases.failure.set(Some(error));
            }
            drop(usage);
        };
        let (layout, lease, source) = if let Some(Some(dma)) = buffer.data::<Option<Dma>>() {
            let Ok(fd) = dma.as_fd().try_clone_to_owned() else {
                self.failure
                    .set(Some(io::Error::other("could not retain DMA-BUF plane")));
                return None;
            };
            let lease = if let Some(points) = points {
                let release = points.release.point();
                match Lease::timeline(id, fd, points.acquire, release, move |id, result| {
                    drop(points.release);
                    report(id, result);
                }) {
                    Ok(lease) => lease,
                    Err(error) => {
                        points.extension.post_error(
                            wp_linux_drm_syncobj_surface_v1::Error::ConflictingPoints,
                            error.to_string(),
                        );
                        return None;
                    }
                }
            } else if let Some(acquire) = fences.acquire {
                Lease::explicit(id, fd, acquire, report)
            } else {
                // A failed fence export is not permission to read, nor a
                // protocol violation by a previously admitted DMA-BUF.
                Lease::implicit(id, fd, report).ok()?
            };
            (dma.layout(), lease, Source::Dma(buffer))
        } else {
            let layout = with_buffer_contents(&buffer, |_, len, data| {
                let layout = Layout {
                    size: [data.width as u32, data.height as u32],
                    format: match data.format {
                        wl_shm::Format::Argb8888 => Format::Argb8888,
                        wl_shm::Format::Xrgb8888 => Format::Xrgb8888,
                        wl_shm::Format::Argb2101010 => Format::Argb2101010,
                        wl_shm::Format::Xrgb2101010 => Format::Xrgb2101010,
                        _ => return Err(Error::InvalidLayout),
                    },
                    offset: data.offset as u32,
                    stride: data.stride as u32,
                };
                layout.validate(len as u64)?;
                renderer.validate_size(layout.size)?;
                Ok(layout)
            })
            .ok()?;
            let Ok(layout) = layout else {
                buffer.post_error(wl_shm::Error::InvalidStride, "invalid SHM image extent");
                return None;
            };
            (layout, Lease::ready(id, report), Source::Shm(buffer))
        };
        Some(Rc::new(Content {
            id,
            layout,
            storage: RefCell::new(Storage::Client {
                lease,
                source,
                wait: None,
            }),
        }))
    }
}

pub(in crate::session) struct Content {
    pub id: Commit,
    pub layout: Layout,
    storage: RefCell<Storage>,
}

enum Source {
    Shm(WlBuffer),
    Dma(WlBuffer),
}

type Offer = (Read, wayland_server::Weak<WlBuffer>);

enum Storage {
    Client {
        lease: Lease,
        source: Source,
        wait: Option<Wait>,
    },
    Copying(Option<Offer>),
    Ready(Rc<Texture>),
    Failed,
}

enum Wait {
    Fence(Wake),
    Submission(Instant),
    Job(Option<Offer>),
    Fallback,
}

impl Content {
    pub fn texture(&self) -> Option<Rc<Texture>> {
        match &*self.storage.borrow() {
            Storage::Ready(texture) => Some(texture.clone()),
            _ => None,
        }
    }

    pub(super) fn failed(&self) -> bool {
        matches!(*self.storage.borrow(), Storage::Failed)
    }

    pub(super) fn pending(&self) -> bool {
        matches!(
            *self.storage.borrow(),
            Storage::Client { .. } | Storage::Copying(_)
        )
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        if let Storage::Client {
            wait: Some(Wait::Submission(time)),
            ..
        } = &*self.storage.borrow()
        {
            Some(*time)
        } else {
            None
        }
    }

    pub(super) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Storage::Client {
            wait: Some(Wait::Fence(wake)),
            ..
        } = &*self.storage.borrow()
        {
            wake.poll_ready(cx)
        } else {
            Poll::Pending
        }
    }

    pub(super) fn start(
        self: &Rc<Self>,
        renderer: &Renderer,
        jobs: &mut Vec<Job>,
        planes: bool,
    ) -> io::Result<()> {
        let mut storage = self.storage.borrow_mut();
        let Storage::Client {
            lease,
            source,
            wait,
        } = &mut *storage
        else {
            return Ok(());
        };
        if matches!(wait, Some(Wait::Job(_)))
            || matches!(wait, Some(Wait::Submission(time)) if *time > Instant::now())
        {
            return Ok(());
        }
        let read = match lease.read(self.id) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !matches!(wait, Some(Wait::Fence(_))) {
                    *wait = Some(match lease.acquire_fd() {
                        Some(fd) => Wait::Fence(Wake::new(fd)?),
                        None => Wait::Submission(Instant::now() + REFRESH),
                    });
                }
                return Ok(());
            }
            Err(_) => {
                *storage = Storage::Failed;
                return Ok(());
            }
        };
        let fallback = matches!(wait, Some(Wait::Fallback));
        if !fallback {
            *wait = None;
        }
        *storage = match source {
            Source::Shm(shm) => match upload_shm(renderer, shm, self.layout)? {
                Some(texture) => Storage::Ready(Rc::new(texture)),
                None => Storage::Failed,
            },
            Source::Dma(buffer) => {
                match Work::start(renderer, buffer, self.layout, &read, fallback) {
                    Ok(work) => {
                        let copy = matches!(work, Work::Copy(_));
                        let offer = (!matches!(work, Work::Probe(_))
                            && planes
                            && self.layout.format == Format::Xrgb8888)
                            .then(|| (read, buffer.downgrade()));
                        jobs.push(Job {
                            target: Rc::downgrade(self),
                            work: RefCell::new(work),
                        });
                        if !copy {
                            // Preserve the lease for a possible CPU fallback.
                            // Supersession drops it, not the renderer's read.
                            *wait = Some(Wait::Job(offer));
                            return Ok(());
                        }
                        Storage::Copying(offer)
                    }
                    Err(Error::Busy) => return Ok(()),
                    Err(Error::Io(_) | Error::InvalidDmaBuf | Error::InvalidLayout) => {
                        Storage::Failed
                    }
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
        };
        Ok(())
    }
}

#[cfg(all(test, feature = "test-input"))]
impl super::Buffers {
    // Remove one staged root's SHM source without faulting the client's
    // mapping. Its lease has no DMA-BUF plane, so the copy is rejected.
    pub(in crate::session) fn drop_root_upload_source(&mut self) {
        let mut removed = 0;
        for (&root, batch) in &self.gpu_mut().batches {
            batch.visit(root, |content| {
                if content.id.generation == root
                    && let Storage::Client { source, .. } = &mut *content.storage.borrow_mut()
                    && let Source::Shm(shm) = source
                {
                    *source = Source::Dma(shm.clone());
                    removed += 1;
                }
            });
        }
        assert_eq!(removed, 1);
    }
}

fn upload_shm(
    renderer: &Renderer,
    buffer: &WlBuffer,
    layout: Layout,
) -> io::Result<Option<Texture>> {
    renderer
        .upload_with(layout, |upload| {
            with_buffer_contents(buffer, |ptr, len, _| {
                // SAFETY: The read lease and Smithay guard cover this pool
                // for the synchronous copy. No client reference escapes.
                unsafe { upload.copy_from(ptr, len) }
            })
            .is_ok()
        })
        .map_err(io::Error::other)
}

pub(super) struct Job {
    target: Weak<Content>,
    work: RefCell<Work>,
}

enum Work {
    Probe(JoinHandle<()>),
    Copy(JoinHandle<Result<Pixels, Error>>),
    Transfer(JoinHandle<io::Result<Completed>>),
    Ready(io::Result<Completed>),
}

enum Completed {
    Probe,
    Copy(Result<Pixels, Error>),
    Transfer(Commit, Option<Texture>),
}

impl Work {
    fn start(
        renderer: &Renderer,
        buffer: &WlBuffer,
        layout: Layout,
        read: &Read,
        fallback: bool,
    ) -> Result<Self, Error> {
        if !fallback && let Some(Some(plane)) = buffer.data::<Option<Dma>>() {
            if let Some(probe) = renderer.probe_dmabuf(plane, read)? {
                return Ok(Self::Probe(spawn_blocking(probe)));
            }
            if let Some((transfer, run)) = renderer.transfer_dmabuf(plane, read)? {
                let worker = spawn_blocking(run);
                return Ok(Self::Transfer(spawn(async move {
                    let id = transfer.commit();
                    let texture = transfer
                        .wait(async { worker.await.map_err(io::Error::from)? })
                        .await
                        .map_err(io::Error::other)?;
                    Ok(Completed::Transfer(id, texture))
                })));
            }
        }
        let copy = renderer.copy_dmabuf(layout, LINEAR, read)?;
        Ok(Self::Copy(spawn_blocking(move || copy.run())))
    }
}

impl Job {
    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut work = self.work.borrow_mut();
        let result = match &mut *work {
            Work::Probe(handle) => std::task::ready!(Pin::new(handle).poll(cx))
                .map(|_| Completed::Probe)
                .map_err(io::Error::from),
            Work::Copy(handle) => std::task::ready!(Pin::new(handle).poll(cx))
                .map(Completed::Copy)
                .map_err(io::Error::from),
            Work::Transfer(handle) => std::task::ready!(Pin::new(handle).poll(cx))
                .map_err(io::Error::from)
                .and_then(|result| result),
            Work::Ready(_) => return Poll::Ready(()),
        };
        *work = Work::Ready(result);
        Poll::Ready(())
    }

    pub fn finished(&self) -> bool {
        let finished = match &*self.work.borrow() {
            Work::Probe(task) => task.is_finished(),
            Work::Copy(task) => task.is_finished(),
            Work::Transfer(task) => task.is_finished(),
            Work::Ready(_) => return true,
        };
        finished
            && self
                .poll_ready(&mut Context::from_waker(Waker::noop()))
                .is_ready()
    }

    pub fn finish(self, renderer: &Renderer, planes: Option<&mut Vec<Plane>>) -> io::Result<()> {
        let Work::Ready(result) = self.work.into_inner() else {
            unreachable!("job is complete")
        };
        let completed = result?;
        let Some(content) = self.target.upgrade() else {
            return Ok(());
        };
        let retry = match &completed {
            Completed::Probe => Some(None),
            Completed::Transfer(commit, None) if *commit == content.id => {
                Some(Some(Wait::Fallback))
            }
            _ => None,
        };
        if let Some(retry) = retry {
            if let Storage::Client { wait, .. } = &mut *content.storage.borrow_mut() {
                *wait = retry;
            }
            return Ok(());
        }
        let copying = content.storage.replace(Storage::Failed);
        let texture = match completed {
            Completed::Transfer(commit, Some(texture)) if commit == content.id => texture,
            Completed::Copy(Ok(pixels)) if pixels.commit() == content.id => renderer
                .upload(pixels.layout(), pixels.bytes())
                .map_err(io::Error::other)?,
            _ => return Ok(()),
        };
        content.storage.replace(Storage::Ready(Rc::new(texture)));
        if let Storage::Copying(Some((read, buffer)))
        | Storage::Client {
            wait: Some(Wait::Job(Some((read, buffer)))),
            ..
        } = copying
            && let Some(planes) = planes
            && buffer.upgrade().is_ok()
        {
            planes.push(Plane {
                read,
                layout: content.layout,
            });
        }
        Ok(())
    }
}
