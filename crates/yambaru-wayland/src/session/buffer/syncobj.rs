//! Sync points are pending only until an actual wl_surface.commit. Neither
//! object destruction nor a later parent commit may change an admitted pair.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;

use smithay::wayland::compositor::{BufferAssignment, SurfaceData, with_states};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::{
    wp_linux_drm_syncobj_manager_v1::{self as manager, WpLinuxDrmSyncobjManagerV1 as Manager},
    wp_linux_drm_syncobj_surface_v1::{self as sync, Error, WpLinuxDrmSyncobjSurfaceV1 as Sync},
    wp_linux_drm_syncobj_timeline_v1::{
        self as timeline, WpLinuxDrmSyncobjTimelineV1 as ResourceTimeline,
    },
};
use wayland_server::backend::{ClientId, GlobalId, ObjectId};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use yambaru_render::lease::{Point, Timeline};

use super::{State, dmabuf::Dma};

#[derive(Default)]
pub(super) struct Timelines {
    device: Option<Rc<OwnedFd>>,
    global: Option<GlobalId>,
    objects: HashMap<ObjectId, Rc<Imported>>,
}

impl Timelines {
    pub fn set_device(&mut self, display: &DisplayHandle, device: Option<Rc<OwnedFd>>) {
        // Do not advertise an explicit-sync contract we cannot validate.
        let device = device.filter(|fd| same_file(fd, fd));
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

struct Fence {
    imported: Rc<Imported>,
    value: u64,
}

impl Fence {
    fn point(&self) -> Point {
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
fn same_file(left: &OwnedFd, right: &OwnedFd) -> bool {
    const F_DUPFD_QUERY: libc::c_int = 1027;
    // SAFETY: both borrowed descriptors are live for the entire call.
    unsafe { libc::fcntl(left.as_raw_fd(), F_DUPFD_QUERY, right.as_raw_fd()) == 1 }
}

struct Pending {
    extension: Sync,
    acquire: Option<Fence>,
    release: Option<Fence>,
}

type Extension = RefCell<Option<Pending>>;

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
                    if sync.borrow().is_some() {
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
                let imported = timelines
                    .device
                    .as_ref()
                    .and_then(|device| Timeline::import(device.clone(), fd.try_clone().ok()?).ok());
                if let Some(imported) = imported {
                    timelines.objects.insert(
                        timeline.id(),
                        Rc::new(Imported {
                            timeline: imported,
                            file: fd,
                        }),
                    );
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
        // Only request is destroy, handled for both request and disconnect below.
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
    pub release: Point,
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
        (Some(BufferAssignment::NewBuffer(buffer)), _, _)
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
                release: release.point(),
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
