use std::{
    env,
    fs::{File, OpenOptions},
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{SealFlags, fcntl_add_seals},
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::{
    linux_dmabuf::zv1::client::{zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as dma},
    linux_explicit_synchronization::zv1::client::{
        zwp_linux_buffer_release_v1 as release,
        zwp_linux_explicit_synchronization_v1::ZwpLinuxExplicitSynchronizationV1,
        zwp_linux_surface_synchronization_v1::ZwpLinuxSurfaceSynchronizationV1,
    },
};

use super::{Buffer, Client, Event, Layout, SMALL, State, fence::Fence, storage};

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

delegate_noop!(State: ignore ZwpLinuxExplicitSynchronizationV1);
delegate_noop!(State: ignore ZwpLinuxSurfaceSynchronizationV1);

impl Dispatch<release::ZwpLinuxBufferReleaseV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &release::ZwpLinuxBufferReleaseV1,
        event: release::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(
            matches!(event, release::Event::ImmediateRelease),
            "expected immediate_release for commit {id}: {event:?}"
        );
        state.events.push(Event::Immediate(id));
    }
}

pub struct DmaBuffer {
    pub image: Buffer,
    allocation: OwnedFd,
}

impl DmaBuffer {
    pub fn commit(&self, client: &mut Client, id: u32) {
        client.commit(&self.image, id);
    }

    /// Queue a commit with only an explicit dependency. A fence installed on
    /// the submitted DMA-BUF itself would also block implicit-sync readers.
    pub fn commit_explicit(&self, client: &mut Client, id: u32) -> impl FnOnce() + use<> {
        let (_, scratch) = allocate(1);
        let producer = Fence::attach(scratch.as_fd());
        self.assert_readable();
        let sync = client.state.explicit.as_ref().unwrap().get_synchronization(
            client.window.surface(),
            &client.queue.handle(),
            (),
        );
        sync.set_acquire_fence(producer.sync_file());
        sync.get_release(&client.queue.handle(), id);
        self.commit(client, id);
        // Neither the committed fence nor its release object belongs to this
        // extension's lifetime once wl_surface.commit has been issued.
        sync.destroy();
        client.sync();
        self.assert_readable();
        move || producer.signal()
    }

    fn assert_readable(&self) {
        let mut fds = [PollFd::new(&self.allocation, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default())).unwrap();
        assert_eq!(
            fds[0].revents(),
            PollFlags::IN,
            "consumer implicitly blocked"
        );
    }
}

impl Client {
    pub fn dmabuf(&self, id: u32) -> DmaBuffer {
        self.check_software_globals();
        self.linear(id, SMALL, 0)
    }

    pub fn plane(&self, id: u32, size: [u32; 2], bgra: [u8; 4]) -> DmaBuffer {
        assert!(
            self.state.linear_rgb,
            "missing LINEAR XRGB8888 DMA-BUF modifier"
        );
        let buffer = self.linear(id, size, 0);
        buffer.image.paint(bgra);
        buffer
    }

    pub fn linear(&self, id: u32, size: [u32; 2], offset: u32) -> DmaBuffer {
        let layout = Layout {
            offset,
            ..Layout::new(size)
        };
        let bytes = layout
            .bytes
            .checked_add(i32::try_from(offset).unwrap())
            .unwrap();
        let (file, allocation) = allocate(bytes);
        let qh = self.queue.handle();
        let params = self.state.dma.as_ref().unwrap().create_params(&qh, ());
        params.add(allocation.as_fd(), 0, offset, layout.stride as u32, 0, 0);
        let proxy = params.create_immed(
            layout.width,
            layout.height,
            XRGB8888,
            params::Flags::empty(),
            &qh,
            id,
        );
        params.destroy();
        DmaBuffer {
            image: Buffer {
                proxy,
                file,
                layout,
            },
            allocation,
        }
    }

    pub fn implicit_dma(&mut self, id: u32) -> (Buffer, impl FnOnce() + use<>) {
        let DmaBuffer { image, allocation } = self.dmabuf(id);
        let qh = self.queue.handle();

        // The software import path only supports upright images. A declined
        // asynchronous request must leave the factory and the connection live.
        let inverted = self.state.dma.as_ref().unwrap().create_params(&qh, ());
        let layout = &image.layout;
        inverted.add(allocation.as_fd(), 0, 0, layout.stride as u32, 0, 0);
        inverted.create(
            layout.width,
            layout.height,
            XRGB8888,
            params::Flags::YInvert,
        );
        self.queue.flush().unwrap();
        self.expect(Event::ImportFailed);
        inverted.destroy();

        let acquire = Fence::attach(allocation.as_fd());
        (image, move || acquire.signal())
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

fn allocate(bytes: i32) -> (File, OwnedFd) {
    assert_eq!(env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
    // SAFETY: sysconf only reads the system page size for this selector.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let size = (bytes as u64).next_multiple_of(u64::try_from(page).unwrap());
    let file = storage(size);
    fcntl_add_seals(&file, SealFlags::SHRINK).unwrap();
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/udmabuf")
        .unwrap();
    let request = Create {
        memfd: file.as_raw_fd() as u32,
        flags: 1,
        offset: 0,
        size,
    };
    // SAFETY: UDMABUF_CREATE reads the repr(C) request synchronously; both
    // descriptors are live.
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
    (file, unsafe { OwnedFd::from_raw_fd(raw) })
}
