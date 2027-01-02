mod metadata;
mod tearing;

use std::{
    ffi::c_void,
    fs::File,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
    time::Duration,
};

use compio::{runtime::Runtime, time::timeout};
use rustix::{
    fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create},
    ioctl::{Ioctl, IoctlOutput, Opcode, ioctl, opcode},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor,
        wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        linux_dmabuf::zv1::client::{
            zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as dma,
        },
        linux_drm_syncobj::v1::client::{
            wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1 as Manager,
            wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1 as SyncSurface,
            wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1 as ClientTimeline,
        },
        linux_explicit_synchronization::zv1::client::{
            zwp_linux_buffer_release_v1::{self as release, ZwpLinuxBufferReleaseV1 as Listener},
            zwp_linux_explicit_synchronization_v1::{
                self as fences, ZwpLinuxExplicitSynchronizationV1 as Fences,
            },
            zwp_linux_surface_synchronization_v1::{
                Error as FenceError, ZwpLinuxSurfaceSynchronizationV1 as FenceSurface,
            },
        },
        presentation_time::client::{wp_presentation, wp_presentation_feedback},
        tearing_control::v1::client::wp_tearing_control_manager_v1::WpTearingControlManagerV1 as Tearing,
    },
    xdg::shell::client::{xdg_surface, xdg_wm_base},
};
use wayland_server::ListeningSocket;

use super::*;
use crate::session::{Session, Target, server};

const XR24: u32 = u32::from_le_bytes(*b"XR24");

#[derive(Default)]
struct Client {
    colors: metadata::Wire,
    compositor: Option<wl_compositor::WlCompositor>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    sub: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    dma: Option<dma::ZwpLinuxDmabufV1>,
    presentation: Option<wp_presentation::WpPresentation>,
    tearing: Option<Tearing>,
    discarded: Vec<u32>,
    explicit: Option<Manager>,
    sync_global: Option<u32>,
    fences: Option<Fences>,
    immediate: Vec<u32>,
    formats: Vec<(u32, u32, u32)>,
    released: Vec<u32>,
    failed: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event
            && state.sync_global == Some(name)
        {
            state.explicit = None;
            state.sync_global = None;
        }
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 4, qh, ())),
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.sub = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "zwp_linux_dmabuf_v1" => state.dma = Some(registry.bind(name, 3, qh, ())),
                "zwp_linux_explicit_synchronization_v1" => {
                    state.fences = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_linux_drm_syncobj_manager_v1" => {
                    state.sync_global = Some(name);
                    state.explicit = Some(registry.bind(name, 1, qh, ()))
                }
                "wp_presentation" => state.presentation = Some(registry.bind(name, 1, qh, ())),
                "wp_tearing_control_manager_v1" => {
                    state.tearing = Some(registry.bind(name, 1, qh, ()))
                }
                _ => state.colors.bind(registry, name, &interface, qh),
            }
        }
    }
}

delegate_noop!(Client: ignore xdg_wm_base::XdgWmBase);
delegate_noop!(Client: ignore xdg_surface::XdgSurface);
delegate_noop!(Client: ignore Fences);
delegate_noop!(Client: ignore FenceSurface);

impl Dispatch<Listener, u32> for Client {
    fn event(
        state: &mut Self,
        _: &Listener,
        event: release::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, release::Event::ImmediateRelease));
        state.immediate.push(*id);
    }
}

delegate_noop!(Client: ignore Manager);
delegate_noop!(Client: ignore SyncSurface);
delegate_noop!(Client: ignore ClientTimeline);
delegate_noop!(Client: ignore wp_presentation::WpPresentation);

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u32> for Client {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, wp_presentation_feedback::Event::Discarded));
        state.discarded.push(*id);
    }
}

impl Dispatch<dma::ZwpLinuxDmabufV1, ()> for Client {
    fn event(
        state: &mut Self,
        _: &dma::ZwpLinuxDmabufV1,
        event: dma::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let dma::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
        {
            state.formats.push((format, modifier_hi, modifier_lo));
        }
    }
}

impl Dispatch<params::ZwpLinuxBufferParamsV1, ()> for Client {
    fn event(
        state: &mut Self,
        _: &params::ZwpLinuxBufferParamsV1,
        event: params::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, params::Event::Failed));
        state.failed += 1;
    }
}

impl Dispatch<wl_buffer::WlBuffer, u32> for Client {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.released.push(*id);
        }
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Client: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wayland_client::protocol::wl_region::WlRegion);
delegate_noop!(Client: ignore wl_callback::WlCallback);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);

struct Peer {
    session: Session,
    peer: wayland_server::Client,
    conn: Connection,
    events: EventQueue<Client>,
    client: Client,
    dir: tempfile::TempDir,
}

impl Peer {
    fn new(gpu: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = ListeningSocket::bind_absolute(dir.path().join("test")).unwrap();
        let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
        let mut display = session.server.display.handle();
        if gpu {
            let driver = std::env::var("VK_DRIVER_FILES").unwrap();
            assert!(driver.contains("lvp_icd") && !driver.contains(':'));
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.state.shm.update_formats(shm_formats(&renderer));
            session.state.buffers = Buffers::new(&display, 17, renderer, None);
            crate::session::presentation::install(&display);
        }
        let (remote, local) = UnixStream::pair().unwrap();
        let peer = display
            .insert_client(local, Arc::new(server::Client::default()))
            .unwrap();
        let conn = Connection::from_socket(remote).unwrap();
        let events = conn.new_event_queue();
        conn.display().get_registry(&events.handle(), ());
        let mut peer = Self {
            session,
            peer,
            conn,
            events,
            client: Client::default(),
            dir,
        };
        peer.turn();
        peer.turn();
        peer
    }

    fn submit(&mut self) {
        self.conn.display().sync(&self.events.handle(), ());
        self.conn.flush().unwrap();
        self.session
            .server
            .dispatch(&mut self.session.state)
            .unwrap();
    }

    fn protocol_error(&mut self) -> Option<wayland_client::backend::protocol::ProtocolError> {
        self.submit();
        self.session.server.display.flush_clients().unwrap();
        let _ = self.events.prepare_read().unwrap().read();
        self.conn.protocol_error()
    }

    fn server_surface(&self, surface: &wl_surface::WlSurface) -> WlSurface {
        self.peer
            .object_from_protocol_id(
                &self.session.server.display.handle(),
                surface.id().protocol_id(),
            )
            .unwrap()
    }

    fn stacking(&self, root: &wl_surface::WlSurface) -> Vec<u32> {
        let root = self.server_surface(root);
        let mut order = Vec::new();
        with_tree(
            &root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, _, _| order.push(surface.id().protocol_id()),
            |_, _, _| true,
        );
        order
    }

    async fn wait_for_change(&mut self, surface: &wl_surface::WlSurface, old: Commit) {
        timeout(Duration::from_secs(2), async {
            while self.current(surface).unwrap().commit == old {
                poll_fn(|cx| self.session.state.buffers.poll_ready(cx))
                    .await
                    .unwrap();
                self.turn();
            }
        })
        .await
        .unwrap();
    }

    fn surface(&self) -> wl_surface::WlSurface {
        self.client
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&self.events.handle(), ())
    }

    fn current(&self, surface: &wl_surface::WlSurface) -> Option<Sample> {
        with_states(&self.server_surface(surface), sample)
    }

    async fn wait_for_upload(
        &mut self,
        surface: &wl_surface::WlSurface,
        planes: &mut Vec<Plane>,
    ) -> Sample {
        timeout(Duration::from_secs(2), async {
            loop {
                if let Some(sample) = self.current(surface) {
                    return sample;
                }
                poll_fn(|cx| self.session.state.buffers.poll_ready(cx))
                    .await
                    .unwrap();
                self.dispatch(Some(planes));
            }
        })
        .await
        .unwrap()
    }

    fn turn(&mut self) {
        self.dispatch(None);
    }

    fn dispatch(&mut self, planes: Option<&mut Vec<Plane>>) {
        self.submit();
        self.session.state.buffers.dispatch(planes).unwrap();
        self.session.server.display.flush_clients().unwrap();
        self.events.prepare_read().unwrap().read().unwrap();
        self.events.dispatch_pending(&mut self.client).unwrap();
    }

    fn shm(&self, id: u32, width: i32) -> wl_buffer::WlBuffer {
        self.shm_format(id, width, wl_shm::Format::Xrgb8888)
    }

    fn shm_format(&self, id: u32, width: i32, format: wl_shm::Format) -> wl_buffer::WlBuffer {
        let qh = self.events.handle();
        let file = tempfile::tempfile_in(self.dir.path()).unwrap();
        file.set_len(4096).unwrap();
        let pool = self
            .client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), 4096, &qh, ());
        let buffer = pool.create_buffer(8, width, 2, 256, format, &qh, id);
        pool.destroy();
        buffer
    }

    fn dma(&self, id: u32) -> wl_buffer::WlBuffer {
        self.client.dma(&self.events.handle(), id)
    }
}

impl Client {
    fn dma(&self, qh: &QueueHandle<Self>, id: u32) -> wl_buffer::WlBuffer {
        let params = self.dma.as_ref().unwrap().create_params(qh, ());
        let plane = plane();
        params.add(plane.as_fd(), 0, 4, 128, 0, 0);
        let buffer = params.create_immed(24, 16, XR24, params::Flags::empty(), qh, id);
        params.destroy();
        buffer
    }
}

fn attach(surface: &wl_surface::WlSurface, buffer: &wl_buffer::WlBuffer) {
    surface.attach(Some(buffer), 0, 0);
    surface.commit();
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn xdg_assignment_sees_committed_attach_and_detach_before_any_upload() {
    for detach in [false, true] {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        attach(&surface, &peer.shm(1, 16));
        if detach {
            surface.attach(None, 0, 0);
            surface.commit();
        }
        peer.client
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &peer.events.handle(), ());
        let error = peer.protocol_error();
        if detach {
            assert!(error.is_none());
        } else {
            assert_eq!(
                error.unwrap().code,
                xdg_wm_base::Error::InvalidSurfaceState as u32
            );
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn opaque_region_follows_drawable_transaction_without_reattaching() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let parent = peer.surface();
        let child = peer.surface();
        let qh = peer.events.handle();
        let sub = peer
            .client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &parent, &qh, ());
        sub.set_position(5, 3);
        attach(&child, &peer.shm_format(1, 12, wl_shm::Format::Argb8888));
        attach(&parent, &peer.shm(2, 16));
        peer.turn();
        let original = peer.current(&child).unwrap();
        assert!(original.opaque.is_none());
        let region = peer
            .client
            .compositor
            .as_ref()
            .unwrap()
            .create_region(&qh, ());
        region.add(1, 0, 9, 2);
        region.subtract(3, 0, 4, 2);
        region.add(4, 1, 1, 1);
        child.set_opaque_region(Some(&region));
        region.add(0, 0, 12, 2);
        region.destroy();
        parent.commit();
        peer.turn();
        assert!(peer.current(&child).unwrap().opaque.is_none());
        child.commit();
        peer.turn();
        assert!(peer.current(&child).unwrap().opaque.is_none());

        let old = peer.current(&parent).unwrap().commit;
        attach(&parent, &peer.dma(3));
        peer.turn();
        assert_eq!(peer.current(&parent).unwrap().commit, old);
        let waiting = peer.current(&child).unwrap();
        assert_eq!(waiting.commit, original.commit);
        assert!(waiting.opaque.is_none());
        peer.wait_for_change(&parent, old).await;
        let published = peer.current(&child).unwrap();
        assert!(Rc::ptr_eq(&published.content, &original.content));
        assert_eq!(published.view.offset, (5, 3).into());
        let opaque = published.opaque.as_ref().unwrap();
        assert!(opaque.contains((1, 0)) && opaque.contains((9, 1)));
        assert!(!opaque.contains((0, 0)) && !opaque.contains((10, 1)));
        assert!(!opaque.contains((3, 1)) && !opaque.contains((4, 0)));
        assert!(opaque.contains((4, 1)));

        child.set_opaque_region(None);
        child.commit();
        parent.commit();
        peer.turn();
        let transparent = peer.current(&child).unwrap();
        assert!(transparent.opaque.is_none());
        assert!(Rc::ptr_eq(&transparent.content, &original.content));
        assert!(published.opaque.unwrap().contains((4, 1)));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn drawable_parent_owns_child_positions_order_and_membership() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let root = peer.surface();
        let child = peer.surface();
        let qh = peer.events.handle();
        let sub = peer.client.sub.clone().unwrap();
        let role = sub.get_subsurface(&child, &root, &qh, ());
        attach(&child, &peer.shm(1, 8));
        attach(&root, &peer.shm(2, 12));
        role.set_desync();
        peer.turn();
        let first = peer.current(&child).unwrap();
        let before = peer.current(&root).unwrap();
        attach(&child, &peer.dma(3));
        role.set_position(8, 6);
        root.commit();
        peer.turn();
        let moved = peer.current(&child).unwrap();
        assert_ne!(peer.current(&root).unwrap().commit, before.commit);
        assert_eq!(moved.commit, first.commit);
        assert_eq!(moved.view.offset, (8, 6).into());
        peer.wait_for_change(&child, first.commit).await;
        assert_eq!(peer.current(&child).unwrap().view.offset, (8, 6).into());

        let top = peer.surface();
        let new_role = sub.get_subsurface(&top, &root, &qh, ());
        new_role.set_desync();
        attach(&top, &peer.shm(4, 16));
        let parent = peer.current(&root).unwrap();
        let previous = peer.stacking(&root);
        role.place_below(&root);
        role.set_position(20, 12);
        attach(&root, &peer.dma(5));
        peer.turn();
        assert_eq!(peer.stacking(&root), previous);
        assert_eq!(peer.current(&child).unwrap().view.offset, (8, 6).into());
        peer.wait_for_change(&root, parent.commit).await;
        assert_eq!(
            peer.stacking(&root),
            [
                top.id().protocol_id(),
                root.id().protocol_id(),
                child.id().protocol_id()
            ]
        );
        assert_eq!(peer.current(&child).unwrap().view.offset, (20, 12).into());
        new_role.destroy();
        peer.turn();
        assert_eq!(
            peer.stacking(&root),
            [root.id().protocol_id(), child.id().protocol_id()]
        );
    });
}

#[test]
fn early_configures_do_not_bind_software_but_synchronized_attachments_do() {
    let mut peer = Peer::new(false);
    let root = peer.surface();
    let child = peer.surface();
    let _role =
        peer.client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &root, &peer.events.handle(), ());
    root.commit();
    child.commit();
    peer.turn();
    assert!(!peer.session.state.buffers.software_bound());
    child.attach(Some(&peer.shm(1, 16)), 0, 0);
    peer.turn();
    assert!(!peer.session.state.buffers.software_bound());
    child.commit();
    peer.turn();
    assert!(peer.session.state.buffers.software_bound());
    assert!(peer.client.released.is_empty());
    child.attach(None, 0, 0);
    child.commit();
    root.commit();
    peer.turn();
    assert!(peer.session.state.buffers.software_bound());
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn preferred_render_timeline_accepts_imports_across_display_loss() {
    use drm_ffi::syncobj;
    use yambaru_kms::RenderNode;

    use crate::session::native::route::Route;

    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let client = open_timeline_device();
        let path =
            std::fs::canonicalize(std::env::var_os("YAMBARU_RENDER_TIMELINE").unwrap()).unwrap();
        let node: RenderNode = path.to_str().unwrap().parse().unwrap();
        let file = node.open().unwrap();
        let display = peer.session.server.display.handle();
        // As in timeline_device, use independent points, without claiming this
        // kernel can identify two different exports of the same timeline.
        let owner = file.timeline().unwrap().unwrap();
        peer.session
            .state
            .buffers
            .gpu_mut()
            .timelines
            .install(&display, Some(owner));
        peer.turn();
        let route = Route::Preferred {
            file,
            cross_device: true,
        };
        let manager = peer.client.explicit.clone().unwrap();
        let qh = peer.events.handle();
        for id in [1, 2] {
            let (handle, export) = timeline(&client);
            syncobj::timeline_signal(client.as_fd(), &[handle], &[1]).unwrap();
            let points = manager.import_timeline(export.as_fd(), &qh, ());
            if id == 1 {
                // This request is already in flight when the last head goes
                // away.
                peer.conn.flush().unwrap();
                route.disconnected(&mut peer.session.state);
            }
            let surface = peer.surface();
            let ext = manager.get_surface(&surface, &qh, ());
            ext.set_acquire_point(&points, 0, 1);
            ext.set_release_point(&points, 0, 2);
            attach(&surface, &peer.dma(id));
            points.destroy();
            let mut planes = Vec::new();
            peer.dispatch(Some(&mut planes));
            peer.wait_for_upload(&surface, &mut planes).await;
            drop(planes);
            let mut signaled = [0];
            syncobj::query(client.as_fd(), &[handle], &mut signaled, false).unwrap();
            assert_eq!(signaled, [2]);
            assert_eq!(peer.client.explicit.as_ref(), Some(&manager));
            syncobj::destroy(client.as_fd(), handle).unwrap();
        }
    });
}

#[test]
fn pixman_has_no_dma_or_explicit_sync_global() {
    let peer = Peer::new(false);
    assert!(peer.client.shm.is_some());
    assert!(peer.client.dma.is_none() && peer.client.explicit.is_none());
    assert!(peer.client.fences.is_none());
    assert!(peer.client.colors.manager.is_none());
    assert!(peer.client.colors.representation.is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn synchronized_children_keep_committed_content_and_release_only_displaced_attachments() {
    let mut peer = Peer::new(true);
    let root = peer.surface();
    let child = peer.surface();
    let role =
        peer.client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &root, &peer.events.handle(), ());
    let first = peer.shm(1, 16);
    let second = peer.shm(2, 32);
    attach(&child, &first);
    peer.turn();
    assert!(peer.current(&child).is_none());
    assert!(peer.client.released.is_empty());
    attach(&child, &second);
    child.attach(Some(&first), 0, 0);
    peer.turn();
    assert_eq!(peer.client.released, [1]);
    root.commit();
    peer.turn();
    let previous = peer.current(&child).unwrap();
    assert_eq!(previous.content.texture().unwrap().size(), [32, 2]);
    assert_eq!(peer.client.released, [1, 2]);
    role.set_position(12, 6);
    root.commit();
    peer.turn();
    let moved = peer.current(&child).unwrap();
    assert_eq!(moved.commit, previous.commit);
    assert_eq!(moved.view.offset, (12, 6).into());
    child.commit();
    role.set_desync();
    peer.turn();
    let next = peer.current(&child).unwrap();
    assert_ne!(previous.commit, next.commit);
    assert_eq!(next.content.texture().unwrap().size(), [16, 2]);
    assert_eq!(previous.content.texture().unwrap().size(), [32, 2]);
    child.commit();
    peer.turn();
    let reused = peer.current(&child).unwrap();
    assert_ne!(next.commit, reused.commit);
    assert!(Rc::ptr_eq(&next.content, &reused.content));
    child.attach(None, 0, 0);
    child.commit();
    peer.turn();
    assert!(peer.current(&child).is_none());
    assert_eq!(peer.client.released, [1, 2, 1]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn child_feedback_belongs_to_explicit_commits_not_parent_flushes() {
    let mut peer = Peer::new(true);
    let root = peer.surface();
    let child = peer.surface();
    let qh = peer.events.handle();
    let role = peer
        .client
        .sub
        .as_ref()
        .unwrap()
        .get_subsurface(&child, &root, &qh, ());
    let presentation = peer.client.presentation.clone().unwrap();
    presentation.feedback(&child, &qh, 1);
    attach(&child, &peer.shm(1, 8));
    presentation.feedback(&child, &qh, 2);
    root.commit();
    peer.turn();
    let first = peer.current(&child).unwrap();
    assert!(first.feedback.is_some());
    drop(first);
    assert!(peer.client.discarded.is_empty());
    child.commit();
    root.commit();
    peer.turn();
    assert_eq!(peer.client.discarded, [1]);
    assert!(peer.current(&child).unwrap().feedback.is_some());
    attach(&child, &peer.shm(2, 32));
    role.destroy();
    peer.turn();
    assert_eq!(peer.client.released, [1, 2]);
    assert_eq!(peer.client.discarded, [1, 2]);
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn unsupported_modifier_and_non_dma_descriptors_fail_without_creating_buffers() {
    let mut peer = Peer::new(true);
    assert!(peer.client.formats.contains(&(XR24, 0, 0)));
    assert!(
        peer.client
            .formats
            .iter()
            .all(|&(_, hi, lo)| hi == 0 && lo == 0)
    );
    assert!(peer.client.explicit.is_none());
    let file = tempfile::tempfile().unwrap();
    file.set_len(4096).unwrap();
    let dma = plane();
    for (fd, modifier) in [(file.as_fd(), 0), (dma.as_fd(), 1)] {
        let params = peer
            .client
            .dma
            .as_ref()
            .unwrap()
            .create_params(&peer.events.handle(), ());
        params.add(fd, 0, 0, 32, 0, modifier);
        params.create(8, 8, XR24, params::Flags::empty());
        peer.turn();
        params.destroy();
    }
    assert_eq!(peer.client.failed, 2);
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn plane_retains_the_original_dma_layout_and_release_independently_of_the_texture() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        let buffer = peer.dma(7);
        let mut planes = Vec::new();
        attach(&surface, &buffer);
        peer.dispatch(Some(&mut planes));
        assert!(planes.is_empty());
        let current = peer.wait_for_upload(&surface, &mut planes).await;
        let plane = planes.pop().unwrap();
        assert_eq!(plane.read.commit(), current.commit);
        assert_eq!(plane.layout.offset, 4);
        assert_eq!(plane.layout.stride, 128);
        assert!(peer.client.released.is_empty());

        attach(&surface, &peer.shm(2, 8));
        peer.dispatch(Some(&mut planes));
        assert!(planes.is_empty());
        assert_eq!(peer.client.released, [2]);
        drop(plane);
        peer.turn();
        assert_eq!(peer.client.released, [2, 7]);
        assert_eq!(current.content.texture().unwrap().size(), [24, 16]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn recommit_during_copy_reuses_the_texture_but_not_the_plane() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        let mut planes = Vec::new();
        attach(&surface, &peer.dma(7));
        peer.dispatch(Some(&mut planes));
        surface.commit();
        peer.dispatch(Some(&mut planes));
        let current = peer.wait_for_upload(&surface, &mut planes).await;
        assert_ne!(current.commit, current.content.id);
        assert_eq!(current.content.texture().unwrap().size(), [24, 16]);
        assert!(planes.is_empty());
        assert_eq!(peer.client.released, [7]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn shared_dma_release_waits_for_both_copies_and_destruction_never_replaces_current_pixels() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let first = peer.surface();
        let second = peer.surface();
        let buffer = peer.dma(7);
        let old = peer.shm(1, 8);
        attach(&first, &old);
        peer.turn();
        let before = peer.current(&first).unwrap();
        attach(&first, &buffer);
        attach(&second, &buffer);
        peer.turn();
        assert_eq!(peer.current(&first).unwrap().commit, before.commit);
        assert!(peer.current(&second).is_none());
        assert_eq!(peer.client.released, [1]);
        first.destroy();
        peer.turn();
        assert_eq!(peer.client.released, [1]);
        timeout(Duration::from_secs(2), async {
            while peer.current(&second).is_none() {
                poll_fn(|cx| peer.session.state.buffers.poll_ready(cx))
                    .await
                    .unwrap();
                peer.turn();
            }
        })
        .await
        .unwrap();
        let uploaded = peer.current(&second).unwrap();
        assert_eq!(uploaded.content.texture().unwrap().size(), [24, 16]);
        assert_eq!(peer.client.released, [1, 7]);
        attach(&second, &buffer);
        peer.turn();
        attach(&second, &old);
        peer.turn();
        assert_eq!(
            peer.current(&second)
                .unwrap()
                .content
                .texture()
                .unwrap()
                .size(),
            [8, 2]
        );
        assert_eq!(peer.client.released, [1, 7, 1]);
        peer.session.state.buffers.drain().await.unwrap();
        peer.turn();
        assert_eq!(peer.client.released, [1, 7, 1, 7]);
        assert_eq!(peer.session.state.buffers.renderer().retire_copies(), 0);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn retained_scene_reads_the_original_shm_pixel_after_release_rewrite_and_destroy() {
    use std::os::unix::fs::FileExt;

    use yambaru_render::{Draw, Plan};

    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        let file = tempfile::tempfile_in(peer.dir.path()).unwrap();
        file.set_len(4096).unwrap();
        file.write_all_at(&[255; 4], 16).unwrap();
        let qh = peer.events.handle();
        let pool = peer
            .client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), 4096, &qh, ());
        let buffer = pool.create_buffer(16, 1, 1, 8, wl_shm::Format::Xrgb8888, &qh, 5);
        pool.destroy();
        attach(&surface, &buffer);
        peer.turn();
        let first = peer.current(&surface).unwrap();
        assert_eq!(peer.client.released, [5]);
        file.write_all_at(&[0; 4], 16).unwrap();
        attach(&surface, &buffer);
        buffer.destroy();
        peer.turn();
        let second = peer.current(&surface).unwrap();
        assert_ne!(first.commit, second.commit);
        let white = first.content.texture().unwrap();
        let black = second.content.texture().unwrap();
        let frame = peer
            .session
            .state
            .buffers
            .renderer()
            .submit_sdr(Plan {
                target: yambaru_render::Target {
                    epoch: 17,
                    output: 1,
                    generation: 1,
                    frame: 1,
                    revision: 2,
                },
                size: [2, 1],
                deadline: Instant::now(),
                draws: &[Draw::new(&white, [0, 0]), Draw::new(&black, [1, 0])],
                cursor: None,
                readback: true,
            })
            .unwrap();
        timeout(Duration::from_secs(2), async {
            while !frame.is_ready().unwrap() {
                compio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        let linear = frame.pixels().unwrap().unwrap();
        assert!(
            linear[0][..3]
                .iter()
                .all(|value| (value.to_f32() - 2.03).abs() < 0.002)
        );
        assert!(linear[1][..3].iter().all(|value| value.to_f32() == 0.0));
        // The SDR shoulder maps white to 99.5% of peak. At the origin
        // the fixed dither rounds the resulting sRGB code 254.44 down.
        assert_eq!(
            frame.xrgb8888().unwrap().unwrap(),
            &[254, 254, 254, 255, 0, 0, 0, 255]
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn client_disconnect_during_copy_drains_without_retaining_a_surface() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        let buffer = peer.dma(1);
        attach(&surface, &buffer);
        peer.turn();
        assert!(peer.current(&surface).is_none());
        rustix::net::shutdown(&peer.conn, rustix::net::Shutdown::Both).unwrap();
        let session = &mut peer.session;
        session.server.dispatch(&mut session.state).unwrap();
        let buffers = &mut session.state.buffers;
        assert!(buffers.gpu_mut().surfaces.is_empty());
        buffers.drain().await.unwrap();
        assert_eq!(buffers.renderer().retire_copies(), 0);
        assert_eq!(buffers.deadline(), None);
    });
}

fn signaled_file() -> OwnedFd {
    let device = open_timeline_device();
    let handle = drm_ffi::syncobj::create(device.as_fd(), true)
        .unwrap()
        .handle;
    let result = drm_ffi::syncobj::handle_to_fd(device.as_fd(), handle, true).unwrap();
    // SAFETY: successful HANDLE_TO_FD transferred a new sync_file descriptor.
    unsafe { OwnedFd::from_raw_fd(result.fd) }
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn file_releases_follow_commits_not_the_busy_period_or_extension() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let acquire = signaled_file();
        let child = peer.surface();
        let parent = peer.surface();
        let qh = peer.events.handle();
        let _role = peer
            .client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &parent, &qh, ());
        let manager = peer.client.fences.clone().unwrap();
        let sync = manager.get_synchronization(&child, &qh, ());
        let buffer = peer.dma(1);
        sync.set_acquire_fence(acquire.as_fd());
        sync.get_release(&qh, 1);
        attach(&child, &buffer);
        peer.turn();
        assert!(peer.client.immediate.is_empty() && peer.client.released.is_empty());
        sync.get_release(&qh, 2);
        sync.destroy();
        attach(&child, &buffer);
        peer.turn();
        assert_eq!(peer.client.immediate, [1]);
        assert!(peer.client.released.is_empty());
        parent.commit();
        peer.turn();
        timeout(Duration::from_secs(2), async {
            while peer.current(&child).is_none() {
                poll_fn(|cx| peer.session.state.buffers.poll_ready(cx))
                    .await
                    .unwrap();
                peer.turn();
            }
        })
        .await
        .unwrap();
        assert_eq!(peer.client.immediate, [1, 2]);
        assert_eq!(peer.client.released, [1]);

        let sync = manager.get_synchronization(&child, &qh, ());
        manager.destroy();
        sync.set_acquire_fence(acquire.as_fd());
        sync.get_release(&qh, 3);
        attach(&child, &buffer);
        sync.destroy();
        buffer.destroy();
        parent.commit();
        let old = peer.current(&child).unwrap().commit;
        peer.turn();
        peer.wait_for_change(&child, old).await;
        assert_eq!(peer.client.immediate, [1, 2, 3]);
        assert_eq!(peer.client.released, [1]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn release_only_accepts_shm_but_requires_a_new_non_null_attachment() {
    let mut peer = Peer::new(true);
    let surface = peer.surface();
    let qh = peer.events.handle();
    let manager = peer.client.fences.clone().unwrap();
    let sync = manager.get_synchronization(&surface, &qh, ());
    sync.get_release(&qh, 21);
    attach(&surface, &peer.shm(1, 8));
    peer.turn();
    assert_eq!(peer.client.immediate, [21]);
    assert_eq!(peer.client.released, [1]);
    sync.destroy();
    let next = manager.get_synchronization(&surface, &qh, ());
    next.get_release(&qh, 22);
    surface.attach(None, 0, 0);
    surface.commit();
    let error = peer.protocol_error().unwrap();
    assert_eq!(error.object_id, next.id().protocol_id());
    assert_eq!(error.code, FenceError::NoBuffer as u32);
}

#[test]
#[ignore = "requires isolated Lavapipe and KVM timeline device"]
fn acquire_requires_a_new_buffer_even_with_a_current_attachment() {
    let mut peer = Peer::new(true);
    let surface = peer.surface();
    attach(&surface, &peer.shm(1, 8));
    peer.turn();
    let sync = peer.client.fences.as_ref().unwrap().get_synchronization(
        &surface,
        &peer.events.handle(),
        (),
    );
    sync.set_acquire_fence(signaled_file().as_fd());
    surface.commit();
    let error = peer.protocol_error().unwrap();
    assert_eq!(error.object_id, sync.id().protocol_id());
    assert_eq!(error.code, FenceError::NoBuffer as u32);
}

#[test]
#[ignore = "requires isolated Lavapipe and KVM timeline device"]
fn file_requests_validate_fences_surface_and_attachment_before_reading() {
    let acquire = signaled_file();
    for error in [
        FenceError::InvalidFence,
        FenceError::DuplicateFence,
        FenceError::DuplicateRelease,
        FenceError::NoSurface,
        FenceError::NoBuffer,
        FenceError::UnsupportedBuffer,
    ] {
        let mut peer = Peer::new(true);
        let surface = peer.surface();
        let qh = peer.events.handle();
        let sync = peer
            .client
            .fences
            .as_ref()
            .unwrap()
            .get_synchronization(&surface, &qh, ());
        match error {
            FenceError::InvalidFence => {
                sync.set_acquire_fence(tempfile::tempfile().unwrap().as_fd())
            }
            FenceError::DuplicateFence => {
                sync.set_acquire_fence(acquire.as_fd());
                sync.set_acquire_fence(acquire.as_fd());
            }
            FenceError::DuplicateRelease => {
                sync.get_release(&qh, 1);
                sync.get_release(&qh, 2);
            }
            FenceError::NoSurface => {
                surface.destroy();
                sync.get_release(&qh, 3);
            }
            FenceError::NoBuffer => {
                sync.get_release(&qh, 4);
                surface.commit();
            }
            FenceError::UnsupportedBuffer => {
                sync.set_acquire_fence(acquire.as_fd());
                attach(&surface, &peer.shm(1, 4));
            }
            _ => unreachable!(),
        }
        let protocol = peer.protocol_error().unwrap();
        assert_eq!(
            (protocol.object_id, protocol.code),
            (sync.id().protocol_id(), error as u32)
        );
    }
    let mut peer = Peer::new(true);
    let surface = peer.surface();
    let manager = peer.client.fences.as_ref().unwrap();
    for _ in 0..2 {
        manager.get_synchronization(&surface, &peer.events.handle(), ());
    }
    let expected = (
        manager.id().protocol_id(),
        fences::Error::SynchronizationExists as u32,
    );
    let protocol = peer.protocol_error().unwrap();
    assert_eq!((protocol.object_id, protocol.code), expected);
}

fn open_timeline_device() -> File {
    assert_eq!(std::env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
    let path = std::env::var("YAMBARU_RENDER_TIMELINE").unwrap();
    File::options().read(true).write(true).open(path).unwrap()
}

/// Delay an otherwise valid root transaction on a synchronized child. Its
/// XDG state has already changed, but none of its pixels may be sampled yet.
pub(in crate::session) fn hold_acquire(
    session: &mut Session,
    conn: &Connection,
    root: &wl_surface::WlSurface,
) -> impl FnOnce() + use<> {
    let display = session.server.display.handle();
    session
        .state
        .buffers
        .gpu_mut()
        .timelines
        .install(&display, Some(Rc::new(open_timeline_device().into())));
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut client = Client::default();
    conn.display().get_registry(&qh, ());
    conn.display().sync(&qh, ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    queue.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(&mut client).unwrap();
    let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    client
        .sub
        .as_ref()
        .unwrap()
        .get_subsurface(&child, root, &qh, ());
    let device = open_timeline_device();
    let (producer, first) = timeline(&device);
    let (_, second) = timeline(&device);
    let manager = client.explicit.as_ref().unwrap();
    let sync = manager.get_surface(&child, &qh, ());
    let acquire = manager.import_timeline(first.as_fd(), &qh, ());
    let release = manager.import_timeline(second.as_fd(), &qh, ());
    sync.set_acquire_point(&acquire, 0, 7);
    sync.set_release_point(&release, 0, 8);
    attach(&child, &client.dma(&qh, 1));
    move || {
        drm_ffi::syncobj::timeline_signal(device.as_fd(), &[producer], &[7]).unwrap();
    }
}

fn timeline_device(peer: &mut Peer) -> File {
    assert!(peer.client.explicit.is_none());
    // Exercise real timeline operations in isolation. The guest's VirtIO
    // device neither matches Lavapipe nor guarantees cross-export identity.
    let display = peer.session.server.display.handle();
    peer.session
        .state
        .buffers
        .gpu_mut()
        .timelines
        .install(&display, Some(Rc::new(open_timeline_device().into())));
    peer.turn();
    open_timeline_device()
}

fn timeline(client: &File) -> (u32, OwnedFd) {
    let handle = drm_ffi::syncobj::create(client.as_fd(), false)
        .unwrap()
        .handle;
    let export = drm_ffi::syncobj::handle_to_fd(client.as_fd(), handle, false).unwrap();
    // SAFETY: successful HANDLE_TO_FD returned a new owned syncobj FD.
    (handle, unsafe { OwnedFd::from_raw_fd(export.fd) })
}

#[test]
#[ignore = "requires the isolated KVM timeline device"]
fn independent_exports_without_identity_withhold_the_timeline_manager() {
    let mut peer = Peer::new(true);
    let client = open_timeline_device();
    let (handle, first) = timeline(&client);
    let export = drm_ffi::syncobj::handle_to_fd(client.as_fd(), handle, false).unwrap();
    // SAFETY: successful HANDLE_TO_FD transferred a new descriptor.
    let second = unsafe { OwnedFd::from_raw_fd(export.fd) };
    let (_, separate) = timeline(&client);
    // This is the actual alias case on the pinned guest kernel.
    assert!(syncobj::same_file(&first, &first));
    assert!(!syncobj::same_file(&first, &second));
    assert!(!syncobj::same_file(&first, &separate));
    let display = peer.session.server.display.handle();
    peer.session
        .state
        .buffers
        .set_device(&display, Some(Rc::new(open_timeline_device().into())));
    peer.turn();
    assert!(peer.client.explicit.is_none());
    let mut point = [0];
    drm_ffi::syncobj::query(client.as_fd(), &[handle], &mut point, false).unwrap();
    assert_eq!(point, [0]);
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn loss_of_timeline_support_withdraws_only_explicit_sync() {
    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let _device = timeline_device(&mut peer);
        assert!(peer.client.explicit.is_some());
        let display = peer.session.server.display.handle();
        peer.session.state.buffers.set_device(&display, None);
        peer.turn();
        assert!(peer.client.explicit.is_none());
        let surface = peer.surface();
        attach(&surface, &peer.dma(12));
        peer.turn();
        timeout(Duration::from_secs(2), async {
            while peer.current(&surface).is_none() {
                poll_fn(|cx| peer.session.state.buffers.poll_ready(cx))
                    .await
                    .unwrap();
                peer.turn();
            }
        })
        .await
        .unwrap();
        assert_eq!(peer.client.released, [12]);
    });
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn equal_points_conflict_only_on_the_same_opaque_timeline() {
    use drm_ffi::syncobj;
    use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_surface_v1::Error;
    for alias in [true, false] {
        let mut peer = Peer::new(true);
        let client = timeline_device(&mut peer);
        let (_, first) = timeline(&client);
        let (other, second) = timeline(&client);
        let manager = peer.client.explicit.as_ref().unwrap();
        let qh = peer.events.handle();
        let surface = peer.surface();
        let extension = manager.get_surface(&surface, &qh, ());
        let acquire = manager.import_timeline(first.as_fd(), &qh, ());
        extension.set_acquire_point(&acquire, 0, 7);
        acquire.destroy();
        let release =
            manager.import_timeline(if alias { first.as_fd() } else { second.as_fd() }, &qh, ());
        extension.set_release_point(&release, 0, 7);
        release.destroy();
        attach(&surface, &peer.dma(9));
        surface.destroy();
        let error = peer.protocol_error();
        if alias {
            assert_eq!(error.unwrap().code, Error::ConflictingPoints as u32);
        } else {
            assert!(error.is_none());
            let mut point = [0];
            syncobj::query(client.as_fd(), &[other], &mut point, false).unwrap();
            assert_eq!(point, [7]);
        }
    }
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn newer_release_never_signals_through_a_held_or_abandoned_plane() {
    use drm_ffi::syncobj;
    use yambaru_kms::DirectSource;

    Runtime::new().unwrap().block_on(async {
        for abandon in [false, true] {
            let mut peer = Peer::new(true);
            let client = timeline_device(&mut peer);
            let (handle, export) = timeline(&client);
            let value = || {
                let mut point = [0];
                syncobj::query(client.as_fd(), &[handle], &mut point, false).unwrap();
                point[0]
            };
            let manager = peer.client.explicit.as_ref().unwrap().clone();
            let buffer = peer.dma(7);
            let qh = peer.events.handle();
            let mut planes = Vec::new();
            let mut owners = Vec::new();
            syncobj::timeline_signal(client.as_fd(), &[handle], &[2]).unwrap();
            for release in [3, 4] {
                let surface = peer.surface();
                let ext = manager.get_surface(&surface, &qh, ());
                let points = manager.import_timeline(export.as_fd(), &qh, ());
                ext.set_acquire_point(&points, 0, 2);
                ext.set_release_point(&points, 0, release);
                attach(&surface, &buffer);
                // The first wl_resource is gone before the alias arrives.
                points.destroy();
                peer.dispatch(Some(&mut planes));
                let sample = peer.wait_for_upload(&surface, &mut planes).await;
                let index = planes
                    .iter()
                    .position(|plane| plane.read.commit() == sample.commit)
                    .unwrap();
                owners.push(planes.swap_remove(index));
            }
            drop(owners.pop().unwrap());
            assert_eq!(value(), 2);
            let held = Box::new(owners.pop().unwrap());
            if abandon {
                held.abandon();
                assert_eq!(value(), 2);
                assert_eq!(
                    peer.session.state.buffers.drain().await.unwrap_err().kind(),
                    io::ErrorKind::ConnectionAborted
                );
                assert_eq!(value(), 2);
            } else {
                drop(held);
                assert_eq!(value(), 4);
                peer.session.state.buffers.drain().await.unwrap();
            }
            assert!(peer.client.released.is_empty());
            syncobj::destroy(client.as_fd(), handle).unwrap();
        }
    });
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn abandoned_planes_never_signal_a_listener_buffer_or_timeline() {
    use drm_ffi::syncobj;
    use yambaru_kms::DirectSource;

    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let client = timeline_device(&mut peer);
        let (handle, export) = timeline(&client);
        let qh = peer.events.handle();
        let a = peer.surface();
        let b = peer.surface();
        let shared = peer.dma(7);
        let sync = peer
            .client
            .fences
            .as_ref()
            .unwrap()
            .get_synchronization(&a, &qh, ());
        sync.set_acquire_fence(signaled_file().as_fd());
        sync.get_release(&qh, 1);
        attach(&a, &shared);
        attach(&b, &shared);
        let mut planes = Vec::new();
        peer.dispatch(Some(&mut planes));
        let first = peer.wait_for_upload(&a, &mut planes).await;
        peer.wait_for_upload(&b, &mut planes).await;
        let index = planes
            .iter()
            .position(|p| p.read.commit() == first.commit)
            .unwrap();
        Box::new(planes.swap_remove(index)).abandon();
        assert_eq!(
            peer.session
                .state
                .buffers
                .gpu_mut()
                .releases
                .check()
                .unwrap_err()
                .kind(),
            io::ErrorKind::ConnectionAborted
        );
        drop(planes.pop().unwrap());
        peer.turn();
        assert!(peer.client.released.is_empty());
        assert!(peer.client.immediate.is_empty());

        let c = peer.surface();
        let manager = peer.client.explicit.as_ref().unwrap();
        let ext = manager.get_surface(&c, &qh, ());
        let points = manager.import_timeline(export.as_fd(), &qh, ());
        ext.set_acquire_point(&points, 0, 2);
        ext.set_release_point(&points, 0, 3);
        syncobj::timeline_signal(client.as_fd(), &[handle], &[2]).unwrap();
        let buffer = peer.dma(9);
        attach(&c, &buffer);
        peer.dispatch(Some(&mut planes));
        peer.wait_for_upload(&c, &mut planes).await;
        Box::new(planes.pop().unwrap()).abandon();
        let error = peer.session.state.buffers.drain().await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        let mut point = [0];
        syncobj::query(client.as_fd(), &[handle], &mut point, false).unwrap();
        assert_eq!(point, [2]);
        syncobj::destroy(client.as_fd(), handle).unwrap();
    });
}

#[test]
#[ignore = "requires the isolated KVM timeline device and /dev/udmabuf"]
fn explicit_points_cross_independent_drm_handles() {
    use drm_ffi::syncobj;

    Runtime::new().unwrap().block_on(async {
        let mut peer = Peer::new(true);
        let client = timeline_device(&mut peer);
        let (handle, export) = timeline(&client);
        let query = || {
            let mut point = [0];
            syncobj::query(client.as_fd(), &[handle], &mut point, false).unwrap();
            point[0]
        };
        let display = peer.session.server.display.handle();
        let manager = peer.client.explicit.as_ref().unwrap();
        let qh = peer.events.handle();
        let surface = peer.surface();
        let extension = manager.get_surface(&surface, &qh, ());
        let timeline = manager.import_timeline(export.as_fd(), &qh, ());
        drop(export);
        let buffer = peer.dma(9);
        extension.set_acquire_point(&timeline, 1, 7);
        extension.set_release_point(&timeline, 1, 11);
        attach(&surface, &buffer);
        timeline.destroy();
        extension.destroy();
        peer.turn();
        let retry = peer
            .session
            .state
            .buffers
            .deadline()
            .expect("producer has not submitted the point");
        assert!(peer.current(&surface).is_none());
        assert_eq!(query(), 0);
        // A client must retain both points after destroying its resources.
        // Removing the compositor's admission device must not revoke them.
        peer.session.state.buffers.set_device(&display, None);
        let base = 1_u64 << 32;
        syncobj::timeline_signal(client.as_fd(), &[handle], &[base + 7]).unwrap();
        compio::time::sleep(retry.saturating_duration_since(Instant::now())).await;
        peer.turn();
        assert_eq!(query(), base + 7);
        timeout(Duration::from_secs(2), async {
            while peer.current(&surface).is_none() {
                poll_fn(|cx| peer.session.state.buffers.poll_ready(cx))
                    .await
                    .unwrap();
                peer.turn();
            }
        })
        .await
        .unwrap();
        assert_eq!(
            peer.current(&surface)
                .unwrap()
                .content
                .texture()
                .unwrap()
                .size(),
            [24, 16]
        );
        assert_eq!(query(), base + 11);
        assert!(peer.client.released.is_empty());
        syncobj::destroy(client.as_fd(), handle).unwrap();
    });
}

// Linux uapi/linux/udmabuf.h. Only export private, shrink-sealed memory.
#[repr(C)]
struct Create {
    memfd: u32,
    flags: u32,
    offset: u64,
    size: u64,
}

// SAFETY: UDMABUF_CREATE reads exactly one repr(C) request synchronously and
// returns a new owned descriptor, not a userspace pointer.
unsafe impl Ioctl for Create {
    type Output = OwnedFd;

    const IS_MUTATING: bool = false;

    fn opcode(&self) -> Opcode {
        opcode::write::<Self>(b'u', 0x42)
    }

    fn as_ptr(&mut self) -> *mut c_void {
        std::ptr::from_mut(self).cast()
    }

    unsafe fn output_from_ptr(out: IoctlOutput, _: *mut c_void) -> rustix::io::Result<OwnedFd> {
        // SAFETY: Only called on a successful UDMABUF_CREATE.
        Ok(unsafe { OwnedFd::from_raw_fd(out) })
    }
}

pub(in crate::session) fn plane() -> OwnedFd {
    let device = File::open("/dev/udmabuf").unwrap();
    let memory = File::from(
        memfd_create("client", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap(),
    );
    memory.set_len(4096).unwrap();
    fcntl_add_seals(&memory, SealFlags::SHRINK).unwrap();
    let request = Create {
        memfd: memory.as_raw_fd() as u32,
        flags: 1,
        offset: 0,
        size: 4096,
    };
    // SAFETY: The device and sealed backing file are live during the ioctl.
    unsafe { ioctl(device, request).unwrap() }
}
