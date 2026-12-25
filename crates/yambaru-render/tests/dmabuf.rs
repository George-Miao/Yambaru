use std::cell::Cell;
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::rc::Rc;
use std::thread;
use std::time::Instant;

use yambaru_render::lease::{Commit, Lease, Read, SyncFile};
use yambaru_render::{Error, Format, Layout, Renderer};

const LINEAR: u64 = 0;
const PLANE: Layout = Layout {
    size: [3, 129],
    offset: 8,
    stride: 32,
    format: Format::Argb8888,
};

fn renderer() -> Renderer {
    let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    renderer
}

// The client allocates plain kernel memory without any Vulkan provenance.
fn buffer(size: u64) -> (File, OwnedFd) {
    #[repr(C)]
    struct Create {
        memfd: u32,
        flags: u32,
        offset: u64,
        size: u64,
    }
    let device = File::open("/dev/udmabuf").unwrap();
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    // SAFETY: The string and flags are valid for memfd_create.
    let fd = unsafe { libc::memfd_create(c"client".as_ptr(), flags) };
    assert_ne!(fd, -1);
    // SAFETY: The fresh file descriptor has a single owner.
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(size).unwrap();
    // SAFETY: F_ADD_SEALS takes an integer bitmask on the owned file.
    let sealed = unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) };
    assert_eq!(sealed, 0);
    let create = Create {
        memfd: fd as u32,
        flags: 1,
        offset: 0,
        size,
    };
    let request = libc::_IOW::<Create>(b'u' as u32, 0x42);
    // SAFETY: UDMABUF_CREATE consumes the initialized UAPI struct by value.
    let raw = unsafe { libc::ioctl(device.as_raw_fd(), request, &create) };
    assert_ne!(raw, -1, "{}", std::io::Error::last_os_error());
    // SAFETY: On success UDMABUF_CREATE returns a new owned FD.
    (file, unsafe { OwnedFd::from_raw_fd(raw) })
}

fn acquire(fd: &OwnedFd, serial: u64, releases: &Rc<Cell<u64>>) -> Read {
    let id = Commit {
        epoch: 1,
        surface: 7,
        generation: 1,
        serial,
    };
    let count = releases.clone();
    let owner = thread::current().id();
    let lease = Lease::implicit(id, fd.try_clone().unwrap(), move |commit, status| {
        status.unwrap();
        assert_eq!(commit, id);
        assert_eq!(thread::current().id(), owner);
        count.set(count.get() + 1);
    })
    .unwrap();
    lease.read(id).unwrap()
}

#[test]
#[ignore = "requires /dev/udmabuf"]
fn explicit_acquire_releases_after_last_read_without_a_drm_device() {
    let (_, fd) = buffer(8192);
    let producer = Commit {
        epoch: 1,
        surface: 7,
        generation: 1,
        serial: 1,
    };
    // Obtain a real signaled sync_file by exporting the idle reservation.
    let source = Lease::implicit(producer, fd.try_clone().unwrap(), |_, r| r.unwrap()).unwrap();
    let fence = source.acquire_fd().unwrap().try_clone_to_owned().unwrap();
    drop(source);
    let pending = SyncFile::import(fence).unwrap();
    let id = Commit {
        serial: 2,
        ..producer
    };
    let count = Rc::new(Cell::new(0));
    let releases = count.clone();
    let raw = fd.as_raw_fd();
    let lease = Lease::explicit(id, fd, pending, move |commit, result| {
        result.unwrap();
        assert_eq!(commit, id);
        releases.set(releases.get() + 1);
    });
    assert!(lease.read(producer).is_err());
    let gpu = lease.read(id).unwrap();
    let capture = lease.read(id).unwrap();
    let scanout = gpu.clone();
    drop((lease, gpu, capture));
    assert_eq!(count.get(), 0);
    assert_eq!(scanout.dmabuf().unwrap().as_raw_fd(), raw);
    drop(scanout);
    assert_eq!(count.get(), 1);
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn client_copy_detaches_visible_rows_before_reuse_with_a_new_layout() {
    let renderer = renderer();
    let (file, fd) = buffer(8192);
    assert!(renderer.accepts(PLANE.format, LINEAR));
    renderer.validate_dmabuf(PLANE, LINEAR, fd.as_fd()).unwrap();
    for y in 0..PLANE.size[1] {
        let offset = u64::from(PLANE.offset + PLANE.stride * y);
        file.write_all_at(&[y as u8; 12], offset).unwrap();
    }
    let count = Rc::new(Cell::new(0));
    let read = acquire(&fd, 1, &count);
    let commit = read.commit();
    let job = renderer.copy_dmabuf(PLANE, LINEAR, &read).unwrap();
    drop(read);
    let next = acquire(&fd, 2, &count);
    let changed = Layout {
        format: Format::Xrgb8888,
        size: [2, 1],
        stride: 8,
        offset: 8184,
    };
    assert!(matches!(
        renderer.copy_dmabuf(changed, LINEAR, &next),
        Err(Error::Busy)
    ));
    assert_eq!(renderer.retire_copies(), 1);
    assert_eq!(count.get(), 0);
    let pixels = thread::spawn(move || job.run()).join().unwrap().unwrap();
    assert_eq!(pixels.commit(), commit);
    assert_eq!(renderer.retire_copies(), 0);
    assert_eq!(count.get(), 1);
    assert_eq!(
        pixels.layout(),
        Layout {
            stride: 12,
            offset: 0,
            ..PLANE
        }
    );
    let texture = renderer.upload(pixels.layout(), pixels.bytes()).unwrap();
    assert_eq!(texture.size(), PLANE.size);
    let replacement = renderer.copy_dmabuf(changed, LINEAR, &next).unwrap();
    drop(next);
    let second = replacement.run().unwrap();
    assert_eq!(second.commit().serial, 2);
    assert_eq!(second.bytes(), &[0; 8]);
    assert_eq!(renderer.retire_copies(), 0);
    assert_eq!(count.get(), 2);
    file.write_all_at(&[255; 8192], 0).unwrap();
    for (y, row) in pixels.bytes().as_chunks::<12>().0.iter().enumerate() {
        assert_eq!(row, &[y as u8; 12]);
    }
    assert_eq!(pixels.bytes().len(), 129 * 12);
    assert_eq!(second.bytes(), &[0; 8]);
    drop(texture);
    assert_eq!(count.get(), 2);
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn admission_rejects_wrong_handles_and_unsupported_planes() {
    let renderer = renderer();
    let (file, fd) = buffer(8192);
    assert!(matches!(
        renderer.validate_dmabuf(PLANE, LINEAR, file.as_fd()),
        Err(Error::InvalidDmaBuf)
    ));
    // An O_PATH reference has the right kernel inode and size but cannot
    // actually supply a readable plane. Admission must test more than stat.
    let path = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .unwrap();
    assert!(matches!(
        renderer.validate_dmabuf(PLANE, LINEAR, path.as_fd()),
        Err(Error::Io(_))
    ));
    assert_eq!(path.metadata().unwrap().len(), 8192);
    let count = Rc::new(Cell::new(0));
    let read = acquire(&fd, 1, &count);
    let shm = Lease::ready(read.commit(), |_, result| result.unwrap());
    let unrelated = shm.read(read.commit()).unwrap();
    assert!(matches!(
        renderer.copy_dmabuf(PLANE, LINEAR, &unrelated),
        Err(Error::InvalidDmaBuf)
    ));
    for modifier in [1, (1 << 56) - 1] {
        assert!(!renderer.accepts(PLANE.format, modifier));
        assert!(matches!(
            renderer.validate_dmabuf(PLANE, modifier, fd.as_fd()),
            Err(Error::UnsupportedModifier)
        ));
        assert!(matches!(
            renderer.copy_dmabuf(PLANE, modifier, &read),
            Err(Error::UnsupportedModifier)
        ));
    }
    for plane in [
        Layout { offset: 1, ..PLANE },
        Layout {
            offset: 4088,
            ..PLANE
        },
        Layout { stride: 8, ..PLANE },
        Layout {
            stride: 15,
            ..PLANE
        },
        Layout {
            size: [0, 1],
            ..PLANE
        },
        Layout {
            size: [1, u32::MAX],
            ..PLANE
        },
    ] {
        assert!(matches!(
            renderer.validate_dmabuf(plane, LINEAR, fd.as_fd()),
            Err(Error::InvalidLayout)
        ));
        assert!(matches!(
            renderer.copy_dmabuf(plane, LINEAR, &read),
            Err(Error::InvalidLayout)
        ));
    }
    assert!(renderer.validate_size([8192, 8192]).is_err());
    drop(read);
    assert_eq!(count.get(), 1);
    assert_eq!(renderer.retire_copies(), 0);
    renderer.validate_dmabuf(PLANE, LINEAR, fd.as_fd()).unwrap();
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn abandoned_jobs_retire_once_and_queued_work_cannot_read_after_shutdown() {
    let renderer = renderer();
    let (_, fd) = buffer(8192);
    let count = Rc::new(Cell::new(0));
    let start = |serial| {
        renderer
            .copy_dmabuf(PLANE, LINEAR, &acquire(&fd, serial, &count))
            .unwrap()
    };
    drop(start(1));
    assert_eq!(renderer.retire_copies(), 0);
    assert_eq!(count.get(), 1);
    let job = start(2);
    thread::spawn(move || drop(job.run().unwrap()))
        .join()
        .unwrap();
    assert_eq!(count.get(), 1);
    assert_eq!(renderer.retire_copies(), 0);
    assert_eq!(count.get(), 2);
    let queued = start(3);
    drop(renderer);
    assert_eq!(count.get(), 3);
    assert!(
        matches!(queued.run(), Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted)
    );
    assert_eq!(count.get(), 3);
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn repeated_snapshots_do_not_pin_old_commits() {
    let renderer = renderer();
    let (_, fd) = buffer(256 * 1024);
    let layout = Layout {
        size: [256, 256],
        stride: 1024,
        offset: 0,
        ..PLANE
    };
    let count = Rc::new(Cell::new(0));
    let mut times = [0; 64];
    for (index, time) in times.iter_mut().enumerate() {
        let serial = index as u64 + 1;
        let job = renderer
            .copy_dmabuf(layout, LINEAR, &acquire(&fd, serial, &count))
            .unwrap();
        let start = Instant::now();
        let pixels = job.run().unwrap();
        *time = start.elapsed().as_micros();
        assert_eq!(renderer.retire_copies(), 0);
        assert_eq!(count.get(), serial);
        assert_eq!(pixels.commit().serial, serial);
    }
    times.sort_unstable();
    eprintln!(
        "256x256 DMA-BUF SYNC + detached snapshot, 64 copies: median={}us p99={}us",
        times[31], times[63]
    );
}

#[test]
#[ignore = "requires isolated Lavapipe and /dev/udmabuf"]
fn pending_descriptors_are_bounded_and_slots_reopen_after_cancellation() {
    let renderer = renderer();
    let count = Rc::new(Cell::new(0));
    let mut pending = Vec::new();
    for serial in 1..=32 {
        let (_, fd) = buffer(8192);
        let read = acquire(&fd, serial, &count);
        pending.push(renderer.copy_dmabuf(PLANE, LINEAR, &read).unwrap());
    }
    let (_, fd) = buffer(8192);
    let read = acquire(&fd, 33, &count);
    assert!(matches!(
        renderer.copy_dmabuf(PLANE, LINEAR, &read),
        Err(Error::Busy)
    ));
    pending.pop();
    assert_eq!(renderer.retire_copies(), 31);
    assert_eq!(count.get(), 1);
    pending.push(renderer.copy_dmabuf(PLANE, LINEAR, &read).unwrap());
    drop(read);
    drop(pending);
    assert_eq!(renderer.retire_copies(), 0);
    assert_eq!(count.get(), 33);
}
