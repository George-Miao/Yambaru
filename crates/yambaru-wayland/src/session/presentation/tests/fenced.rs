//! Lavapipe drains on sync_file export. Exercise the admission boundary with
//! its actual Vulkan submission and an independently delayed VGEM writer.
//! A DMA-BUF consumer imports the fence; no KMS device is involved.

use std::fs::File;
use std::future::poll_fn;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

use compio::time::timeout_at;
use yambaru_render::lease::{Commit, Lease, SyncFile};
use yambaru_render::{Plan, Renderer, Target};

use super::{Event, Feedback, LEFT, PERIOD, Peer, Queue, Runtime, stamp, target};
use crate::session::buffer;

const COMMIT: Commit = Commit {
    epoch: LEFT.epoch,
    generation: LEFT.generation,
    surface: 1,
    serial: 1,
};

// Linux vgem_drm.h. Attach an exclusive writer to the private DMA-BUF's
// reservation, then export the resulting sync_file through the usual lease.
#[repr(C)]
struct Attach {
    handle: u32,
    flags: u32,
    fence: u32,
    pad: u32,
}

#[repr(C)]
struct Signal {
    fence: u32,
    flags: u32,
}

struct Writer {
    device: File,
    dma: OwnedFd,
    fence: u32,
}

impl Writer {
    fn new() -> Self {
        assert_eq!(std::env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
        let device = File::options()
            .read(true)
            .write(true)
            .open(std::env::var_os("YAMBARU_RENDER_VGEM").unwrap())
            .unwrap();
        let dma = buffer::plane();
        let mut attach = Attach {
            handle: drm_ffi::gem::fd_to_handle(device.as_fd(), dma.as_fd())
                .unwrap()
                .handle,
            flags: 1,
            fence: 0,
            pad: 0,
        };
        let request = libc::_IOWR::<Attach>(b'd' as u32, 0x41);
        // SAFETY: VGEM owns this GEM handle and fills the live C request.
        let rc = unsafe { libc::ioctl(device.as_raw_fd(), request, &mut attach) };
        assert_eq!(rc, 0, "attach: {}", io::Error::last_os_error());
        Self {
            device,
            dma,
            fence: attach.fence,
        }
    }

    fn consumer(&self, fence: BorrowedFd<'_>) -> Lease {
        let lease = Lease::explicit(
            COMMIT,
            self.dma.try_clone().unwrap(),
            SyncFile::import(fence.try_clone_to_owned().unwrap()).unwrap(),
            |_, status| status.unwrap(),
        );
        assert_eq!(
            lease.read(COMMIT).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        lease
    }

    fn signal(self) {
        let signal = Signal {
            fence: self.fence,
            flags: 0,
        };
        let request = libc::_IOW::<Signal>(b'd' as u32, 0x42);
        // SAFETY: The VGEM file owns this writer and borrows the request only
        // for the duration of the ioctl. An expired fence is an error.
        let rc = unsafe { libc::ioctl(self.device.as_raw_fd(), request, &signal) };
        assert_eq!(rc, 0, "signal: {}", io::Error::last_os_error());
    }
}

fn renderer() -> Renderer {
    let driver = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    renderer
}

fn enqueue(
    queue: &mut Queue,
    renderer: &mut Renderer,
    target: Target,
    feedback: Feedback,
) -> Writer {
    let writer = Writer::new();
    let lease = Lease::implicit(COMMIT, writer.dma.try_clone().unwrap(), |_, status| {
        status.unwrap()
    })
    .unwrap();
    let fd = lease.acquire_fd().unwrap().try_clone_to_owned().unwrap();
    let deadline = Instant::now();
    queue.schedule(target, deadline).unwrap();
    let frame = renderer
        .submit(Plan {
            target,
            deadline,
            draws: &[],
            size: [2, 2],
            cursor: None,
            readback: false,
        })
        .unwrap();
    queue.enqueue(frame, Some(fd), vec![feedback]).unwrap();
    writer
}

async fn finish(queue: &mut Queue, renderer: &mut Renderer, expected: Option<Target>) {
    let stop = Instant::now() + Duration::from_secs(2);
    let mut completed = None;
    while !queue.is_idle() && completed.is_none() {
        let deadline = queue.deadline().unwrap_or(stop).min(stop);
        if let Ok(result) = timeout_at(deadline, poll_fn(|cx| queue.poll_ready(cx))).await {
            result.unwrap();
        }
        let now = Instant::now();
        assert!(now < stop, "lost retirement wake");
        queue
            .dispatch_to(now, true, |_, _| panic!("resubmitted"))
            .unwrap();
        queue
            .retire(now, |frame| {
                assert!(frame.gpu_time().unwrap().is_some());
                assert!(completed.replace(frame.target).is_none());
            })
            .unwrap();
        renderer.retire().unwrap();
    }
    assert_eq!(completed, expected);
}

#[test]
#[ignore = "requires isolated Lavapipe, VGEM and /dev/udmabuf"]
fn retry_lends_the_same_fence_and_only_the_matching_flip_unblocks_a_successor() {
    Runtime::new().unwrap().block_on(async {
        let mut renderer = renderer();
        let mut peer = Peer::new();
        let output = peer.session.outputs[0].head.clone();
        let mut queue = Queue::new(LEFT, PERIOD);
        let first = target(LEFT, 1);
        let second = target(LEFT, 2);
        let a = enqueue(&mut queue, &mut renderer, first, peer.request(1));
        let now = Instant::now();
        let mut readers = Vec::new();
        for (at, accept) in [(now, false), (now + PERIOD, true)] {
            let accepted = queue
                .dispatch_to(at, true, |frame, fence| {
                    assert_eq!(frame.target, first);
                    readers.push(a.consumer(fence.unwrap()));
                    Ok(accept)
                })
                .unwrap();
            assert_eq!(accepted, accept.then_some(first));
            if !accept {
                assert_eq!(queue.deadline(), Some(now + PERIOD));
                assert_eq!(
                    queue
                        .dispatch_to(now, true, |_, _| panic!("early retry"))
                        .unwrap(),
                    None
                );
            }
        }
        queue
            .retire(Instant::now(), |_| panic!("writer still active"))
            .unwrap();
        queue.allow_overlap();
        let b = enqueue(&mut queue, &mut renderer, second, peer.request(2));
        assert_eq!(queue.deadline(), None);
        assert_eq!(
            queue
                .dispatch_to(Instant::now(), true, |_, _| panic!("second admission"))
                .unwrap(),
            None
        );
        assert!(!queue.flipped(second, &output, stamp()));
        assert!(peer.events().is_empty());
        a.signal();
        assert_eq!(readers.len(), 2);
        for reader in readers {
            reader.read(COMMIT).unwrap();
        }
        // Process the flip before the reactor delivers the producer wake.
        assert!(queue.flipped(first, &output, stamp()));
        assert_eq!(
            peer.events(),
            [Event::Presented(1, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
        );
        let mut reader = None;
        let accepted = queue
            .dispatch_to(Instant::now(), true, |_, fence| {
                reader = Some(b.consumer(fence.unwrap()));
                Ok(true)
            })
            .unwrap();
        assert_eq!(accepted, Some(second));
        queue
            .retire(Instant::now(), |_| panic!("wake not observed"))
            .unwrap();
        finish(&mut queue, &mut renderer, Some(first)).await;
        assert_eq!(queue.submitted(), Some(second));
        assert!(peer.events().is_empty());
        b.signal();
        reader.unwrap().read(COMMIT).unwrap();
        finish(&mut queue, &mut renderer, Some(second)).await;
        assert!(peer.events().is_empty());
        assert!(queue.flipped(second, &output, stamp()));
        assert!(queue.is_idle());
        assert_eq!(
            peer.events(),
            [Event::Presented(2, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe, VGEM and /dev/udmabuf"]
fn rejected_cancelled_and_disconnected_images_wait_without_publishing() {
    Runtime::new().unwrap().block_on(async {
        let mut renderer = renderer();
        let mut peer = Peer::new();
        let output = peer.session.outputs[0].head.clone();
        for (serial, decision) in [Err(io::ErrorKind::PermissionDenied), Ok(false), Ok(true)]
            .into_iter()
            .enumerate()
        {
            let mut queue = Queue::new(LEFT, PERIOD);
            let id = target(LEFT, 1);
            let key = serial as u32 + 1;
            let writer = enqueue(&mut queue, &mut renderer, id, peer.request(key));
            let mut reader = None;
            let result = queue.dispatch_to(Instant::now(), true, |_, fd| {
                reader = Some(writer.consumer(fd.unwrap()));
                decision.map_err(io::Error::from)
            });
            assert_eq!(
                result.map_err(|e| e.kind()),
                decision.map(|accepted| accepted.then_some(id))
            );
            if decision == Ok(false) {
                assert!(queue.failed(id));
            }
            queue.disconnect();
            assert!(!queue.flipped(id, &output, stamp()));
            assert_eq!(peer.events(), [Event::Discarded(key)]);
            let now = Instant::now();
            queue
                .dispatch_to(now, true, |_, _| panic!("submitted after disconnect"))
                .unwrap();
            queue
                .retire(now, |_| panic!("writer still active"))
                .unwrap();
            assert!(!queue.is_idle());
            assert_eq!(queue.deadline(), None);
            writer.signal();
            reader.unwrap().read(COMMIT).unwrap();
            finish(
                &mut queue,
                &mut renderer,
                (decision == Ok(true)).then_some(id),
            )
            .await;
            assert!(queue.is_idle());
            assert!(peer.events().is_empty());
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe, VGEM and /dev/udmabuf"]
fn a_lost_flip_withdraws_both_receipts_but_not_their_independent_wakes() {
    Runtime::new().unwrap().block_on(async {
        let mut renderer = renderer();
        let mut peer = Peer::new();
        let mut queue = Queue::new(LEFT, PERIOD);
        let first = target(LEFT, 1);
        let second = target(LEFT, 2);
        let a = enqueue(&mut queue, &mut renderer, first, peer.request(1));
        let mut reader = None;
        let accepted = queue
            .dispatch_to(Instant::now(), true, |_, fd| {
                reader = Some(a.consumer(fd.unwrap()));
                Ok(true)
            })
            .unwrap();
        assert_eq!(accepted, Some(first));
        queue.allow_overlap();
        let b = enqueue(&mut queue, &mut renderer, second, peer.request(2));
        assert!(queue.failed(first));
        assert!(!queue.failed(second));
        let events = peer.events();
        assert_eq!(events.len(), 2);
        assert!(events.contains(&Event::Discarded(1)));
        assert!(events.contains(&Event::Discarded(2)));
        let now = Instant::now();
        queue
            .dispatch_to(now, true, |_, _| panic!("submitted cancelled successor"))
            .unwrap();
        queue
            .retire(now, |_| panic!("writer still active"))
            .unwrap();
        assert_eq!(queue.deadline(), None);
        a.signal();
        reader.unwrap().read(COMMIT).unwrap();
        finish(&mut queue, &mut renderer, Some(first)).await;
        assert!(!queue.is_idle());
        b.signal();
        finish(&mut queue, &mut renderer, None).await;
        assert!(queue.is_idle());
        assert!(peer.events().is_empty());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe, VGEM and /dev/udmabuf"]
fn producer_wake_during_backpressure_does_not_advance_the_retry() {
    Runtime::new().unwrap().block_on(async {
        let mut renderer = renderer();
        let mut peer = Peer::new();
        let mut queue = Queue::new(LEFT, PERIOD);
        let id = target(LEFT, 1);
        let writer = enqueue(&mut queue, &mut renderer, id, peer.request(1));
        let mut reader = None;
        let now = Instant::now();
        let admitted = queue
            .dispatch_to(now, true, |_, fd| {
                reader = Some(writer.consumer(fd.unwrap()));
                Ok(false)
            })
            .unwrap();
        assert_eq!(admitted, None);
        writer.signal();
        timeout_at(
            now + Duration::from_secs(2),
            poll_fn(|cx| queue.poll_ready(cx)),
        )
        .await
        .unwrap()
        .unwrap();
        reader.unwrap().read(COMMIT).unwrap();
        queue
            .dispatch_to(now, true, |_, _| panic!("early retry"))
            .unwrap();
        renderer.retire().unwrap();
        assert!(peer.events().is_empty());
        assert!(queue.failed(id));
        finish(&mut queue, &mut renderer, None).await;
        assert_eq!(peer.events(), [Event::Discarded(1)]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe, VGEM and /dev/udmabuf"]
fn a_virtual_controller_cannot_borrow_the_producer_fence() {
    Runtime::new().unwrap().block_on(async {
        let mut renderer = renderer();
        let mut peer = Peer::new();
        let mut queue = Queue::new(LEFT, PERIOD);
        let id = target(LEFT, 1);
        let writer = enqueue(&mut queue, &mut renderer, id, peer.request(1));
        assert_eq!(
            queue
                .dispatch(Instant::now(), |_| panic!("unready image"))
                .unwrap(),
            None
        );
        assert_eq!(queue.deadline(), None);
        assert!(queue.failed(id));
        assert_eq!(peer.events(), [Event::Discarded(1)]);
        writer.signal();
        finish(&mut queue, &mut renderer, None).await;
        assert!(queue.is_idle());
    });
}
