use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use compio::runtime::{JoinHandle, spawn_blocking};
use smithay::wayland::shm::with_buffer_contents;
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_surface_v1;
use wayland_protocols::wp::linux_explicit_synchronization::zv1::server::zwp_linux_buffer_release_v1::ZwpLinuxBufferReleaseV1;
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm};
use yambaru_render::lease::{Commit, Lease};
use yambaru_render::{Error, Format, Layout, Pixels, Renderer, Texture};

use super::dmabuf::{Dma, LINEAR};
use super::fence::Fences;
use super::syncobj::Points;
use super::{REFRESH, Wake};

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
        let usage = Use {
            releases: self.clone(),
            buffer: buffer.clone(),
            listener: fences.release,
        };
        let report = move |_: Commit, result: io::Result<()>| {
            if let Err(error) = result {
                usage.releases.failure.set(Some(error));
            }
            drop(usage);
        };
        let (layout, lease, shm) = if let Some(Some(dma)) = buffer.data::<Option<Dma>>() {
            let Ok(fd) = dma.fd.try_clone() else {
                self.failure
                    .set(Some(io::Error::other("could not retain DMA-BUF plane")));
                return None;
            };
            let lease = if let Some(points) = points {
                match Lease::timeline(id, fd, points.acquire, points.release, report) {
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
            (dma.layout, lease, None)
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
            (layout, Lease::ready(id, report), Some(buffer))
        };
        Some(Rc::new(Content {
            id,
            layout,
            storage: RefCell::new(Storage::Client {
                lease,
                shm,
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

enum Storage {
    Client {
        lease: Lease,
        shm: Option<WlBuffer>,
        wait: Option<Wait>,
    },
    Copying,
    Ready(Rc<Texture>),
    Failed,
}

enum Wait {
    Fence(Wake),
    Submission(Instant),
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
            Storage::Client { .. } | Storage::Copying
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
    ) -> io::Result<()> {
        let mut storage = self.storage.borrow_mut();
        let Storage::Client { lease, shm, wait } = &mut *storage else {
            return Ok(());
        };
        if matches!(wait, Some(Wait::Submission(time)) if *time > Instant::now()) {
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
        *wait = None;
        *storage = if let Some(shm) = shm {
            match upload_shm(renderer, shm, self.layout)? {
                Some(texture) => Storage::Ready(Rc::new(texture)),
                None => Storage::Failed,
            }
        } else {
            // The renderer pins this exact Read until run() actually ends,
            // even if the surface disappears before its worker completes.
            match renderer.copy_dmabuf(self.layout, LINEAR, &read) {
                Ok(copy) => {
                    jobs.push(Job {
                        target: Rc::downgrade(self),
                        handle: RefCell::new(spawn_blocking(move || copy.run())),
                        result: RefCell::new(None),
                    });
                    Storage::Copying
                }
                Err(Error::Busy) => return Ok(()),
                Err(Error::Io(_) | Error::InvalidDmaBuf | Error::InvalidLayout) => Storage::Failed,
                Err(error) => return Err(io::Error::other(error)),
            }
        };
        Ok(())
    }
}

fn upload_shm(
    renderer: &Renderer,
    buffer: &WlBuffer,
    layout: Layout,
) -> io::Result<Option<Texture>> {
    let [width, height] = layout.size.map(|v| v as usize);
    let row = width * 4;
    let mut bytes = Vec::<u8>::with_capacity(row * height);
    let copied = with_buffer_contents(buffer, |ptr, len, _| {
        layout.validate(len as u64)?;
        // SAFETY: validate covers every source row. The destination is a
        // distinct, tightly packed allocation of checked size. No reference
        // to client-writable memory is formed. Smithay catches pool SIGBUS.
        unsafe {
            for y in 0..height {
                ptr.add(layout.offset as usize + y * layout.stride as usize)
                    .copy_to_nonoverlapping(bytes.as_mut_ptr().add(y * row), row);
            }
            bytes.set_len(row * height);
        }
        Ok::<_, Error>(())
    });
    if !matches!(copied, Ok(Ok(()))) {
        return Ok(None);
    }
    let tight = Layout {
        offset: 0,
        stride: row as u32,
        ..layout
    };
    renderer
        .upload(tight, &bytes)
        .map(Some)
        .map_err(io::Error::other)
}

pub(super) struct Job {
    target: Weak<Content>,
    handle: RefCell<JoinHandle<Result<Pixels, Error>>>,
    result: RefCell<Option<io::Result<Result<Pixels, Error>>>>,
}

impl Job {
    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut handle = self.handle.borrow_mut();
        if self.result.borrow().is_none() {
            let result = std::task::ready!(Pin::new(&mut *handle).poll(cx));
            self.result
                .replace(Some(result.map_err(|e| io::Error::other(e.to_string()))));
        }
        Poll::Ready(())
    }

    pub fn finished(&self) -> bool {
        let finished = self.handle.borrow().is_finished();
        finished
            && self
                .poll_ready(&mut Context::from_waker(Waker::noop()))
                .is_ready()
    }

    pub fn finish(self, renderer: &Renderer) -> io::Result<()> {
        renderer.retire_copies();
        let pixels = self.result.into_inner().unwrap()?;
        let Some(content) = self.target.upgrade() else {
            return Ok(());
        };
        let result = match pixels {
            Ok(pixels) if pixels.commit() == content.id => {
                let texture = renderer
                    .upload(pixels.layout(), pixels.bytes())
                    .map_err(io::Error::other)?;
                Storage::Ready(Rc::new(texture))
            }
            _ => Storage::Failed,
        };
        content.storage.replace(result);
        Ok(())
    }
}
