//! linux-explicit-synchronization v1. The fence and release listener belong
//! to one explicit surface commit, not the next time its parent is flushed.

use std::cell::RefCell;

use smithay::wayland::compositor::{BufferAssignment, SurfaceData, with_states};
use wayland_protocols::wp::linux_explicit_synchronization::zv1::server::{
    zwp_linux_buffer_release_v1::{self as release, ZwpLinuxBufferReleaseV1 as Release},
    zwp_linux_explicit_synchronization_v1::{
        self as manager, ZwpLinuxExplicitSynchronizationV1 as Manager,
    },
    zwp_linux_surface_synchronization_v1::{
        Error, Request, ZwpLinuxSurfaceSynchronizationV1 as Sync,
    },
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
};
use yambaru_render::lease::SyncFile;

use super::{State, dmabuf::Dma, syncobj};

pub(super) fn register(display: &DisplayHandle) -> wayland_server::backend::GlobalId {
    display.create_global::<State, Manager, _>(1, ())
}

#[derive(Default)]
pub(super) struct Fences {
    pub acquire: Option<SyncFile>,
    pub release: Option<Release>,
}

#[derive(Default)]
struct Pending {
    extension: Option<Sync>,
    fences: Fences,
}

type Extension = RefCell<Pending>;

pub(super) fn active(data: &SurfaceData) -> bool {
    data.data_map
        .get::<Extension>()
        .is_some_and(|slot| slot.borrow().extension.is_some())
}

pub(super) fn take(
    data: &SurfaceData,
    assignment: Option<&BufferAssignment>,
) -> Result<Fences, ()> {
    let Some(slot) = data.data_map.get::<Extension>() else {
        return Ok(Fences::default());
    };
    let mut pending = slot.borrow_mut();
    let fences = std::mem::take(&mut pending.fences);
    if fences.acquire.is_none() && fences.release.is_none() {
        return Ok(fences);
    }
    let (error, message) = match assignment {
        Some(BufferAssignment::NewBuffer(buffer))
            if fences.acquire.is_some() && buffer.data::<Option<Dma>>().is_none() =>
        {
            (Error::UnsupportedBuffer, "acquire fence requires a DMA-BUF")
        }
        Some(BufferAssignment::NewBuffer(_)) => return Ok(fences),
        _ => (Error::NoBuffer, "expected an attached buffer"),
    };
    if let Some(sync) = &pending.extension {
        sync.post_error(error, message);
    } else if let Some(listener) = fences.release {
        // Destroying the extension discards only its acquire fence.
        listener.post_error(error, message);
    }
    Err(())
}

impl GlobalDispatch<Manager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        manager: &Manager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetSynchronization { id, surface } = request {
            let sync = init.init(id, surface.downgrade());
            with_states(&surface, |data| {
                let mut pending = data.data_map.get_or_insert(Extension::default).borrow_mut();
                if pending.extension.is_some() || syncobj::active(data) {
                    manager.post_error(
                        manager::Error::SynchronizationExists,
                        "surface already synchronized",
                    );
                } else {
                    pending.extension = Some(sync);
                }
            });
        }
    }
}

impl Dispatch<Sync, Weak<WlSurface>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        sync: &Sync,
        request: Request,
        surface: &Weak<WlSurface>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Ok(surface) = surface.upgrade() else {
            match request {
                Request::Destroy => return,
                Request::GetRelease { release } => {
                    init.init(release, ());
                }
                _ => {}
            }
            sync.post_error(Error::NoSurface, "wl_surface already destroyed");
            return;
        };
        with_states(&surface, |data| {
            let mut pending = data.data_map.get::<Extension>().unwrap().borrow_mut();
            match request {
                Request::SetAcquireFence { fd } => {
                    if pending.fences.acquire.is_some() {
                        sync.post_error(Error::DuplicateFence, "acquire fence already set");
                    } else {
                        match SyncFile::import(fd) {
                            Ok(fence) => pending.fences.acquire = Some(fence),
                            Err(_) => {
                                sync.post_error(Error::InvalidFence, "invalid acquire sync_file")
                            }
                        }
                    }
                }
                Request::GetRelease { release } => {
                    let release = init.init(release, ());
                    if pending.fences.release.is_some() {
                        sync.post_error(Error::DuplicateRelease, "release already requested");
                    } else {
                        pending.fences.release = Some(release);
                    }
                }
                Request::Destroy => {
                    pending.extension = None;
                    pending.fences.acquire = None;
                }
                _ => {}
            }
        });
    }
}

impl Dispatch<Release, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Release,
        _: release::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // This event-only object is destroyed by immediate_release.
    }
}
