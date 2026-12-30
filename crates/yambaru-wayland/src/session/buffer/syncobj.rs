//! Sync points are pending only until an actual wl_surface.commit. Neither
//! object destruction nor a later parent commit may change an admitted pair.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::rc::{self, Rc};

use smithay::wayland::compositor::{BufferAssignment, SurfaceData, with_states};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_manager_v1::{
    self as manager, WpLinuxDrmSyncobjManagerV1 as Manager,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_surface_v1::{
    self as sync, Error, WpLinuxDrmSyncobjSurfaceV1 as Sync,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_timeline_v1::{
    self as timeline, WpLinuxDrmSyncobjTimelineV1 as ResourceTimeline,
};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use yambaru_render::lease::{Point, Timeline};

use super::State;
use super::dmabuf::Dma;

#[derive(Default)]
pub(super) struct Timelines {
    device: Option<Rc<OwnedFd>>,
    global: Option<GlobalId>,
    objects: HashMap<ObjectId, Rc<Imported>>,
    imports: Vec<rc::Weak<Imported>>,
}

impl Timelines {
    // Keep duplicate imports in the same release order, including after
    // wl_resource destruction while scanout still holds an earlier point.
    fn import(&mut self, fd: OwnedFd) -> Option<Rc<Imported>> {
        let device = self.device.as_ref()?;
        self.imports.retain(|entry| entry.strong_count() != 0);
        if let Some(alias) = self
            .imports
            .iter()
            .filter_map(rc::Weak::upgrade)
            .find(|entry| same_file(&entry.file, &fd))
        {
            return Some(alias);
        }
        let imported = Rc::new(Imported {
            timeline: Timeline::import(device.clone(), fd.try_clone().ok()?).ok()?,
            file: fd,
        });
        self.imports.push(Rc::downgrade(&imported));
        Some(imported)
    }

    pub fn set_device(&mut self, display: &DisplayHandle, device: Option<Rc<OwnedFd>>) {
        self.install(
            display,
            device.filter(|fd| supports_identity(fd.as_fd()).unwrap_or(false)),
        );
    }

    pub(super) fn install(&mut self, display: &DisplayHandle, device: Option<Rc<OwnedFd>>) {
        if device.is_some() && self.global.is_none() {
            self.global = Some(display.create_global::<State, Manager, _>(1, ()));
        } else if device.is_none()
            && let Some(id) = self.global.take()
        {
            display.disable_global::<State>(id);
        }
        self.device = device;
    }
}

struct Imported {
    timeline: Timeline,
    file: OwnedFd,
}

pub(super) struct Fence {
    imported: Rc<Imported>,
    value: u64,
}

impl Fence {
    pub(super) fn point(&self) -> Point {
        self.imported.timeline.point(self.value)
    }

    fn conflicts(&self, release: &Self) -> bool {
        if self.value < release.value {
            return false;
        }
        Rc::ptr_eq(&self.imported, &release.imported)
            || same_file(&self.imported.file, &release.imported.file)
    }
}

// Linux creates a fresh DRM handle for each import, even for the same file
// description received through SCM_RIGHTS. All syncobj wrappers share an
// anonymous inode. F_DUPFD_QUERY compares open file descriptions; separate
// HANDLE_TO_FD exports are distinct files even for the same DRM handle.
pub(super) fn same_file(left: &OwnedFd, right: &OwnedFd) -> bool {
    const F_DUPFD_QUERY: libc::c_int = 1027;
    // SAFETY: both borrowed descriptors are live for the entire call.
    unsafe { libc::fcntl(left.as_raw_fd(), F_DUPFD_QUERY, right.as_raw_fd()) == 1 }
}

// A client may export a single timeline into *different* file descriptions.
// Stock Linux currently does this. Without an identity comparator, accepting
// equal acquire/release points risks signaling the very acquire we are waiting
// for, and rejecting all equal values would break distinct timelines.
fn supports_identity(device: BorrowedFd<'_>) -> io::Result<bool> {
    fn private<T>(
        device: BorrowedFd<'_>,
        export: impl FnOnce(u32) -> io::Result<T>,
    ) -> io::Result<T> {
        let handle = drm_ffi::syncobj::create(device, false)?.handle;
        let result = export(handle);
        drm_ffi::syncobj::destroy(device, handle)?;
        result
    }
    let export = |handle| -> io::Result<OwnedFd> {
        let fd = drm_ffi::syncobj::handle_to_fd(device, handle, false)?.fd;
        // SAFETY: successful HANDLE_TO_FD transferred a new descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let (first, again) = private(device, |handle| Ok((export(handle)?, export(handle)?)))?;
    let separate = private(device, export)?;
    Ok(same_file(&first, &again) && !same_file(&first, &separate))
}

struct Pending {
    extension: Sync,
    acquire: Option<Fence>,
    release: Option<Fence>,
}

type Extension = RefCell<Option<Pending>>;

pub(super) fn active(data: &SurfaceData) -> bool {
    data.data_map
        .get::<Extension>()
        .is_some_and(|slot| slot.borrow().is_some())
}

impl GlobalDispatch<Manager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetSurface { id, surface } => {
                let extension = init.init(id, surface.downgrade());
                with_states(&surface, |data| {
                    let sync = data.data_map.get_or_insert(Extension::default);
                    if sync.borrow().is_some() || super::fence::active(data) {
                        manager.post_error(
                            manager::Error::SurfaceExists,
                            "surface already synchronized",
                        );
                    } else {
                        sync.replace(Some(Pending {
                            extension,
                            acquire: None,
                            release: None,
                        }));
                    }
                });
            }
            manager::Request::ImportTimeline { id, fd } => {
                let timeline = init.init(id, ());
                let timelines = &mut state.buffers.gpu_mut().timelines;
                if let Some(imported) = timelines.import(fd) {
                    timelines.objects.insert(timeline.id(), imported);
                } else {
                    manager.post_error(manager::Error::InvalidTimeline, "invalid DRM syncobj");
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ResourceTimeline, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ResourceTimeline,
        _: timeline::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Only request is destroy, handled for both request and disconnect
        // below.
    }

    fn destroyed(state: &mut Self, _: ClientId, timeline: &ResourceTimeline, _: &()) {
        state
            .buffers
            .gpu_mut()
            .timelines
            .objects
            .remove(&timeline.id());
    }
}

impl Dispatch<Sync, Weak<WlSurface>> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &Sync,
        request: sync::Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Ok(surface) = surface.upgrade() else {
            if !matches!(request, sync::Request::Destroy) {
                resource.post_error(Error::NoSurface, "wl_surface already destroyed");
            }
            return;
        };
        with_states(&surface, |data| {
            let mut extension = data.data_map.get::<Extension>().unwrap().borrow_mut();
            let pending = extension.as_mut().unwrap();
            let (slot, timeline, hi, lo) = match request {
                sync::Request::SetAcquirePoint {
                    timeline,
                    point_hi,
                    point_lo,
                } => (&mut pending.acquire, timeline, point_hi, point_lo),
                sync::Request::SetReleasePoint {
                    timeline,
                    point_hi,
                    point_lo,
                } => (&mut pending.release, timeline, point_hi, point_lo),
                sync::Request::Destroy => {
                    extension.take();
                    return;
                }
                _ => return,
            };
            // Dropping a timeline resource does not invalidate a point that
            // has already been set. Point retains the imported DRM handle.
            if let Some(timeline) = state
                .buffers
                .gpu_mut()
                .timelines
                .objects
                .get(&timeline.id())
            {
                *slot = Some(Fence {
                    imported: timeline.clone(),
                    value: (u64::from(hi) << 32) | u64::from(lo),
                });
            }
        });
    }
}

pub(super) struct Points {
    pub acquire: Point,
    pub release: Fence,
    pub extension: Sync,
}

pub(super) fn take(
    data: &SurfaceData,
    assignment: Option<&BufferAssignment>,
) -> Result<Option<Points>, ()> {
    let Some(sync) = data.data_map.get::<Extension>() else {
        return Ok(None);
    };
    let mut extension = sync.borrow_mut();
    let Some(pending) = extension.as_mut() else {
        return Ok(None);
    };
    let error = match (assignment, pending.acquire.take(), pending.release.take()) {
        (Some(BufferAssignment::NewBuffer(buffer)), ..)
            if buffer.data::<Option<Dma>>().is_none() =>
        {
            Error::UnsupportedBuffer
        }
        (Some(BufferAssignment::NewBuffer(_)), None, _) => Error::NoAcquirePoint,
        (Some(BufferAssignment::NewBuffer(_)), _, None) => Error::NoReleasePoint,
        (Some(BufferAssignment::NewBuffer(_)), Some(acquire), Some(release))
            if acquire.conflicts(&release) =>
        {
            Error::ConflictingPoints
        }
        (Some(BufferAssignment::NewBuffer(_)), Some(acquire), Some(release)) => {
            return Ok(Some(Points {
                acquire: acquire.point(),
                release,
                extension: pending.extension.clone(),
            }));
        }
        (_, None, None) => return Ok(None),
        _ => Error::NoBuffer,
    };
    pending
        .extension
        .post_error(error, "invalid sync points for this commit");
    Err(())
}
