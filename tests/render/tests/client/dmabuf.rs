use std::env;
use std::fs::{File, OpenOptions};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use rustix::fs::{SealFlags, fcntl_add_seals};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as dma,
};

use super::{Buffer, Client, Event, SIDE, SIZE, STRIDE, State, fence::Fence, storage};

const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const ARGB8888: u32 = u32::from_le_bytes(*b"AR24");

impl Dispatch<dma::ZwpLinuxDmabufV1, ()> for State {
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
            modifier_hi: 0,
            modifier_lo: 0,
        } = event
        {
            state.linear_rgb |= format == XRGB8888;
            state.linear_argb |= format == ARGB8888;
        }
    }
}

impl Dispatch<params::ZwpLinuxBufferParamsV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &params::ZwpLinuxBufferParamsV1,
        event: params::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(
            matches!(event, params::Event::Failed),
            "unexpected import result: {event:?}"
        );
        state.events.push(Event::ImportFailed);
    }
}

impl Client {
    /// The caller finishes painting before signalling the write fence.
    pub fn dmabuf(&mut self, id: u32) -> (Buffer, impl FnOnce() + use<>) {
        self.check_software_globals();
        let file = storage();
        fcntl_add_seals(&file, SealFlags::SHRINK).unwrap();
        let dma = export(&file);
        let qh = self.queue.handle();
        let factory = self.state.dma.clone().unwrap();

        // The software import path only supports upright images. A declined
        // asynchronous request must leave the factory and the connection live.
        let inverted = factory.create_params(&qh, ());
        inverted.add(dma.as_fd(), 0, 0, STRIDE as u32, 0, 0);
        inverted.create(SIDE, SIDE, XRGB8888, params::Flags::YInvert);
        self.queue.flush().unwrap();
        self.expect(Event::ImportFailed);
        inverted.destroy();

        let params = factory.create_params(&qh, ());
        params.add(dma.as_fd(), 0, 0, STRIDE as u32, 0, 0);
        let proxy = params.create_immed(SIDE, SIDE, XRGB8888, params::Flags::empty(), &qh, id);
        params.destroy();
        let acquire = Fence::attach(dma.as_fd());
        (Buffer { proxy, file }, move || acquire.signal())
    }
}

// Linux uapi/linux/udmabuf.h: export only our own page-aligned, sealed memfd.
#[repr(C)]
struct Create {
    memfd: u32,
    flags: u32,
    offset: u64,
    size: u64,
}

fn export(file: &File) -> OwnedFd {
    assert_eq!(env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/udmabuf")
        .unwrap();
    let request = Create {
        memfd: file.as_raw_fd() as u32,
        flags: 1,
        offset: 0,
        size: SIZE as u64,
    };
    // SAFETY: UDMABUF_CREATE reads the repr(C) request synchronously; both descriptors are live.
    let raw = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            libc::_IOW::<Create>(b'u' as u32, 0x42),
            &request,
        )
    };
    assert!(
        raw >= 0,
        "UDMABUF_CREATE: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: successful UDMABUF_CREATE returns a newly owned descriptor.
    unsafe { OwnedFd::from_raw_fd(raw) }
}
