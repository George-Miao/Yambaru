use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{
    Event as FrameEvent, FailureReason,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::Event as SessionEvent;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, ZwlrLayerSurfaceV1,
};

use super::client::{Capture, Frame, Layers, LockManager, Manager, Source, Sources};

#[derive(Default)]
pub(super) struct Events {
    pub(super) outputs: Vec<(String, wl_output::WlOutput)>,
    pub(super) offer: Option<[u32; 2]>,
    xrgb: bool,
    pub(super) done: Option<Capture>,
    pub(super) stopped: Option<Capture>,
    pub(super) frame: Receipt,
    pub(super) locked: bool,
    pub(super) configured: bool,
    pub(super) shown: bool,
}

#[derive(Default)]
pub(super) struct Receipt {
    normal: bool,
    timestamp: bool,
    damage: bool,
    pub(super) result: Option<(Frame, Result<(), FailureReason>)>,
}

delegate_noop!(Events: Sources);
delegate_noop!(Events: Source);
delegate_noop!(Events: Manager);
delegate_noop!(Events: LockManager);
delegate_noop!(Events: Layers);
delegate_noop!(Events: wl_compositor::WlCompositor);
delegate_noop!(Events: ignore wl_output::WlOutput);
delegate_noop!(Events: ignore wl_shm::WlShm);
delegate_noop!(Events: wl_shm_pool::WlShmPool);
delegate_noop!(Events: ignore wl_buffer::WlBuffer);
delegate_noop!(Events: ignore wl_surface::WlSurface);

impl Dispatch<wl_output::WlOutput, u32> for Events {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            assert!(!state.outputs.iter().any(|(n, o)| *n == name || o == output));
            state.outputs.push((name, output.clone()));
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Admission must not transiently advertise capture on a registry that
        // was already bound when the broker connected.
        if let wl_registry::Event::Global { interface, .. } = event {
            assert_ne!(interface, Manager::interface().name);
            assert_ne!(interface, Sources::interface().name);
        }
    }
}

impl Dispatch<Capture, ()> for Events {
    fn event(
        state: &mut Self,
        session: &Capture,
        event: SessionEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            SessionEvent::BufferSize { width, height } => {
                assert!(state.offer.replace([width, height]).is_none());
            }
            SessionEvent::ShmFormat { format } => {
                assert_eq!(format, WEnum::Value(wl_shm::Format::Xrgb8888));
                state.xrgb = true;
            }
            SessionEvent::Done => {
                assert!(state.xrgb && state.offer.is_some());
                assert!(state.done.replace(session.clone()).is_none());
                state.xrgb = false;
            }
            SessionEvent::Stopped => assert!(state.stopped.replace(session.clone()).is_none()),
            _ => panic!("unexpected capture constraints: {event:?}"),
        }
    }
}

impl Dispatch<Frame, [i32; 2]> for Events {
    fn event(
        state: &mut Self,
        frame: &Frame,
        event: FrameEvent,
        size: &[i32; 2],
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let receipt = &mut state.frame;
        assert!(receipt.result.is_none(), "event after frame completion");
        match event {
            FrameEvent::Transform { transform } => {
                assert_eq!(transform, WEnum::Value(wl_output::Transform::Normal));
                receipt.normal = true;
            }
            FrameEvent::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                assert!(tv_nsec < 1_000_000_000);
                assert_ne!((tv_sec_hi, tv_sec_lo, tv_nsec), (0, 0, 0));
                receipt.timestamp = true;
            }
            FrameEvent::Damage {
                x,
                y,
                width,
                height,
            } => {
                assert_eq!((x, y, [width, height]), (0, 0, *size));
                receipt.damage = true;
            }
            FrameEvent::Ready => {
                assert!(
                    receipt.normal && receipt.timestamp && receipt.damage,
                    "ready before complete frame metadata"
                );
                receipt.result = Some((frame.clone(), Ok(())));
            }
            FrameEvent::Failed {
                reason: WEnum::Value(reason),
            } => {
                receipt.result = Some((frame.clone(), Err(reason)));
            }
            _ => panic!("unexpected frame event: {event:?}"),
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for Events {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, ext_session_lock_v1::Event::Locked));
        state.locked = true;
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for Events {
    fn event(
        state: &mut Self,
        role: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        else {
            panic!("notification closed");
        };
        assert_eq!((width, height), (96, 96));
        role.ack_configure(serial);
        state.configured = true;
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.shown = true;
    }
}
