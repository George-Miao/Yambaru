use std::cell::Cell;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::rc::Rc;

use drm::buffer::DrmFourcc;

use super::direct::Framebuffer;
use super::{Flips, Imported, PresentError, Scanout, commit, denied};
use crate::atomic::Image;
use crate::gbm::Allocator;
use crate::signal::Signal;
use crate::vrr::Vrr;
use crate::{Encoding, FrameRefresh, OutputId};

/// Result of offering a composed image. Only a matching flip can confirm it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Accepted,
    /// Keep this image and its producer fence for a later retry.
    Busy,
    /// Recompose with the ordinary buffers instead of retrying this image.
    Rejected,
}

/// One reusable, single-plane LINEAR DMA-BUF for a single output generation.
/// Import the borrowed file for rendering only; never hand it to clients.
/// Dropping this handle cannot remove a pending or displayed framebuffer.
#[derive(Debug)]
pub struct ScanoutBuffer {
    output: OutputId,
    encoding: Encoding,
    size: [u32; 2],
    stride: u32,
    offset: u32,
    allocation: Rc<Allocation>,
}

#[derive(Debug)]
pub(super) struct Allocation {
    fb: Framebuffer,
    fd: OwnedFd,
    abandoned: Cell<bool>,
}

impl Allocation {
    // A surviving renderer must not recycle a buffer if final shutdown
    // failed to prove that the display engine stopped reading it.
    pub(super) fn abandon(&self) {
        self.abandoned.set(true);
    }
}

impl AsFd for ScanoutBuffer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.allocation.fd.as_fd()
    }
}

impl ScanoutBuffer {
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    pub fn stride(&self) -> u32 {
        self.stride
    }

    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// KMS has no pending or front read. The caller must also wait for its
    /// own GPU work to finish before writing again. The public handle is
    /// unique; only the flip queue and unresolved retirements take references.
    pub fn available(&self) -> bool {
        Rc::strong_count(&self.allocation) == 1 && !self.allocation.abandoned.get()
    }
}

impl Scanout {
    pub fn supports_buffer(&self, encoding: Encoding) -> bool {
        self.modeset.in_fence.is_some()
            && (encoding == Encoding::Sdr || self.modeset.hdr().is_ok())
            && self.card.retired.admits(&self.card.node, self.route())
    }

    pub fn allocate_scanout(
        &self,
        allocator: &Allocator,
        encoding: Encoding,
    ) -> io::Result<Option<ScanoutBuffer>> {
        let (width, height) = self.mode.size();
        let size = [u32::from(width), u32::from(height)];
        let format = match encoding {
            Encoding::Sdr => DrmFourcc::Xrgb8888,
            Encoding::Pq => DrmFourcc::Xrgb2101010,
        };
        let Some(export) = allocator.allocate(size, format) else {
            return Ok(None);
        };
        let fb = match Framebuffer::import(
            &self.card,
            &export.fd,
            size,
            format,
            export.stride,
            export.offset,
        ) {
            Ok(fb) => fb,
            Err((_, e)) if denied(&e) || self.card.lost(&e) => return Err(e),
            Err(_) => return Ok(None),
        };
        Ok(Some(ScanoutBuffer {
            output: self.id(),
            encoding,
            size,
            stride: export.stride,
            offset: export.offset,
            allocation: Rc::new(Allocation {
                fb,
                fd: export.fd,
                abandoned: Cell::new(false),
            }),
        }))
    }

    pub fn present_buffer(
        &mut self,
        frame: u64,
        next_cookie: &mut u64,
        buffer: &ScanoutBuffer,
        fence: Option<BorrowedFd<'_>>,
        refresh: FrameRefresh,
    ) -> Result<Admission, PresentError> {
        let Some(property) = self.modeset.in_fence else {
            return Ok(Admission::Rejected);
        };
        let card = &self.card;
        if !card.retired.admits(&card.node, self.route()) {
            return Ok(Admission::Rejected);
        }
        self.flips.submit_buffer(
            frame,
            buffer,
            &self.signal,
            &mut self.vrr,
            |vrr| {
                let cookie = next_cookie
                    .checked_add(1)
                    .expect("DRM flip cookie exhausted");
                let image = Image {
                    fb: buffer.allocation.fb.id,
                    fence: fence.map(|fd| (property, fd)),
                };
                commit(
                    card,
                    &mut self.modeset,
                    &self.signal,
                    vrr,
                    image,
                    refresh,
                    cookie,
                )?;
                *next_cookie = cookie;
                Ok(cookie)
            },
            |error| card.lost(error),
        )
    }
}

impl Flips {
    fn submit_buffer(
        &mut self,
        frame: u64,
        buffer: &ScanoutBuffer,
        signal: &Signal,
        vrr: &mut Vrr,
        submit: impl FnOnce(&mut Vrr) -> Result<u64, PresentError>,
        lost: impl FnOnce(&io::Error) -> bool,
    ) -> Result<Admission, PresentError> {
        if buffer.output != self.id
            || !buffer.available()
            || !signal.accepts(buffer.encoding)
            || vrr.retiring()
        {
            return Ok(Admission::Rejected);
        }
        let result = self.queue(frame, |_| {
            // A refusal can be specific to the DMA-BUF or fence, even on a
            // refresh disable. Only the ordinary retry can reject the signal
            // or retire the generation if we never reached hardware.
            let mut staged = vrr.clone();
            let cookie = submit(&mut staged)?;
            *vrr = staged;
            Ok((cookie, Some(Imported::Composed(buffer.allocation.clone()))))
        });
        match result {
            Err(PresentError::Rejected(_, e)) if lost(&e) => Err(PresentError::Device(e)),
            Err(PresentError::Rejected(_, e)) if denied(&e) => Err(PresentError::Denied),
            Err(PresentError::Rejected(_, e)) if e.kind() == io::ErrorKind::ResourceBusy => {
                Ok(Admission::Busy)
            }
            Err(PresentError::Rejected(..) | PresentError::Retired) => Ok(Admission::Rejected),
            Ok(true) => Ok(Admission::Accepted),
            Ok(false) => Ok(Admission::Busy),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;
    use std::rc::Weak;
    use std::time::Duration;

    use drm::control::connector::Interface;
    use drm::control::{AtomicCommitFlags as Flags, PageFlipEvent, crtc, from_u32};
    use rustix::fs::{MemfdFlags, memfd_create};
    use rustix::io::Errno;

    use super::*;
    use crate::card::{Node, gone};
    use crate::modeset::Readback;
    use crate::modeset::tests::panel;
    use crate::scanout::Retired;
    use crate::stamp::Counter;
    use crate::{Event, SignalFailure, SignalPolicy};

    fn buffer(output: OutputId, fb: u32) -> ScanoutBuffer {
        ScanoutBuffer {
            output,
            encoding: Encoding::Sdr,
            size: [1920, 1080],
            stride: 7680,
            offset: 0,
            allocation: Rc::new(Allocation {
                fb: Framebuffer {
                    card: Weak::new(),
                    id: from_u32(fb).unwrap(),
                },
                fd: memfd_create(c"composed", MemfdFlags::CLOEXEC).unwrap(),
                abandoned: Cell::new(false),
            }),
        }
    }

    fn queue(crtc: crtc::Handle) -> (Flips, Signal, Vrr) {
        let flips = Flips {
            id: OutputId::next(),
            crtc,
            front: 0,
            imported: None,
            pending: None,
            counter: Counter::new("fixture", Interface::DisplayPort),
        };
        let mut signal = Signal::default();
        signal
            .configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
            .unwrap();
        (flips, signal, Vrr::new(true, false))
    }

    fn flip(crtc: crtc::Handle) -> PageFlipEvent {
        PageFlipEvent {
            crtc,
            frame: 8,
            duration: Duration::from_millis(64),
        }
    }

    #[test]
    fn composed_holds_follow_hardware_even_when_feedback_is_discarded() {
        let crtc = panel(true).route.crtc;
        let (mut flips, mut signal, mut vrr) = queue(crtc);
        let first = buffer(flips.id, 61);
        let next = buffer(flips.id, 62);
        let stale = buffer(OutputId::next(), 61);
        let mut pq = buffer(flips.id, 63);
        pq.encoding = Encoding::Pq;
        for invalid in [&stale, &pq] {
            assert_eq!(
                flips
                    .submit_buffer(
                        7,
                        invalid,
                        &signal,
                        &mut vrr,
                        |_| panic!("wrong generation or encoding"),
                        gone
                    )
                    .unwrap(),
                Admission::Rejected
            );
        }
        assert_eq!(
            flips
                .submit_buffer(7, &first, &signal, &mut vrr, |_| Ok(1), gone)
                .unwrap(),
            Admission::Accepted
        );
        assert!(!first.available());
        assert_eq!(
            flips
                .submit_buffer(8, &next, &signal, &mut vrr, |_| panic!("busy"), gone)
                .unwrap(),
            Admission::Busy
        );
        assert!(next.available());
        assert!(
            flips
                .verified(&mut signal, &mut vrr, 1, flip(crtc), |_| Readback::single(
                    Ok(())
                ))
                .is_some()
        );
        assert_eq!(flips.direct_mode(), None);
        assert_eq!(
            flips
                .submit_buffer(8, &first, &signal, &mut vrr, |_| panic!("front"), gone)
                .unwrap(),
            Admission::Rejected
        );
        assert!(vrr.request(true, true));
        assert_eq!(
            flips
                .submit_buffer(
                    8,
                    &next,
                    &signal,
                    &mut vrr,
                    |vrr| {
                        vrr.flip(true, FrameRefresh::Requested, |_| Ok(()), gone)?;
                        Ok(2)
                    },
                    gone
                )
                .unwrap(),
            Admission::Accepted
        );
        assert_eq!(flips.complete(1, flip(crtc)), None);
        assert_eq!(flips.complete(2, flip(from_u32(33).unwrap())), None);
        assert!(!first.available() && !next.available());
        let discarded = flips.verified(&mut signal, &mut vrr, 2, flip(crtc), |_| {
            Readback::single(Err(Errno::IO.into()))
        });
        assert!(matches!(
            discarded,
            Some(Event::Discarded {
                frame: 8,
                refresh_only: true,
                ..
            })
        ));
        assert!(first.available() && !next.available());
        let held = Rc::downgrade(&next.allocation);
        drop(next);
        for (cookie, slot) in [(3, 1), (4, 0)] {
            assert!(
                flips
                    .submit(flips.id, 9, |back| {
                        assert_eq!(back, slot);
                        Ok(cookie)
                    })
                    .unwrap()
            );
            if cookie == 3 {
                assert!(held.upgrade().is_some());
            }
            assert!(flips.complete(cookie, flip(crtc)).is_some());
            assert!(held.upgrade().is_none());
        }
    }

    #[test]
    fn rejected_fenced_disable_leaves_vrr_and_the_dumb_retry_intact() {
        let mut mode = panel(true);
        let (mut flips, mut signal, mut vrr) = queue(mode.route.crtc);
        assert!(signal.flipped(|| Ok(())));
        assert!(vrr.request(true, true));
        vrr.flip(true, FrameRefresh::Requested, |_| Ok(()), gone)
            .unwrap();
        vrr.flipped(true);
        let before = vrr.snapshot();
        let next = buffer(flips.id, 62);
        let fence = memfd_create(c"fence", MemfdFlags::CLOEXEC).unwrap();
        let fd = fence.as_raw_fd() as u64;
        let image = Image {
            fb: next.allocation.fb.id,
            fence: Some((mode.in_fence.unwrap(), fence.as_fd())),
        };
        let mut calls = Vec::new();
        let accepted = flips
            .submit_buffer(
                4,
                &next,
                &signal,
                &mut vrr,
                |vrr| {
                    vrr.flip(
                        true,
                        FrameRefresh::Fixed,
                        |change| {
                            mode.flip(image, 3, change, |arrays, flags, key| {
                                arrays.assert_layout(
                                    &[12, 13],
                                    &[1, 2],
                                    &[11, 12, 22],
                                    &[0, 62, fd],
                                );
                                calls.push((flags, key));
                                if flags.contains(Flags::TEST_ONLY) {
                                    Ok(())
                                } else {
                                    Err(Errno::INVAL.into())
                                }
                            })
                        },
                        gone,
                    )?;
                    Ok(3)
                },
                gone,
            )
            .unwrap();
        assert_eq!(accepted, Admission::Rejected);
        assert!(next.available());
        assert_eq!(
            calls,
            [
                (Flags::TEST_ONLY | Flags::ALLOW_MODESET, 0),
                (
                    Flags::ALLOW_MODESET | Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT,
                    3
                )
            ]
        );
        assert_eq!(vrr.snapshot(), before);
        assert!(
            flips
                .submit(flips.id, 4, |back| {
                    assert_eq!(back, 1);
                    vrr.flip(
                        true,
                        FrameRefresh::Fixed,
                        |change| {
                            mode.flip(
                                Image::ready(from_u32(41).unwrap()),
                                3,
                                change,
                                |arrays, _, _| {
                                    arrays.assert_layout(&[12, 13], &[1, 1], &[11, 12], &[0, 41]);
                                    Ok(())
                                },
                            )
                        },
                        gone,
                    )?;
                    Ok(3)
                })
                .unwrap()
        );
        assert_eq!(vrr.submitted(), Some(false));
    }

    #[test]
    fn busy_atomic_flip_retries_the_same_fenced_buffer_and_refresh_change() {
        let mut mode = panel(true);
        let (mut flips, mut signal, mut vrr) = queue(mode.route.crtc);
        assert!(signal.flipped(|| Ok(())));
        let next = buffer(flips.id, 62);
        let fence = memfd_create(c"producer", MemfdFlags::CLOEXEC).unwrap();
        let image = Image {
            fb: next.allocation.fb.id,
            fence: Some((mode.in_fence.unwrap(), fence.as_fd())),
        };
        for (cookie, change) in [(1, None), (2, Some(true)), (3, Some(false))] {
            if let Some(enable) = change {
                assert!(vrr.request(enable, true));
            }
            let before = vrr.snapshot();
            for expected in [Admission::Busy, Admission::Accepted] {
                let result = flips.submit_buffer(
                    cookie,
                    &next,
                    &signal,
                    &mut vrr,
                    |staged| {
                        staged.flip(
                            true,
                            FrameRefresh::Requested,
                            |update| {
                                assert_eq!(update, change);
                                mode.flip(image, cookie, update, |arrays, flags, key| {
                                    if let Some(enable) = change {
                                        arrays.assert_layout(
                                            &[12, 13],
                                            &[1, 2],
                                            &[11, 12, 22],
                                            &[u64::from(enable), 62, fence.as_raw_fd() as u64],
                                        );
                                    } else {
                                        arrays.assert_layout(
                                            &[13],
                                            &[2],
                                            &[12, 22],
                                            &[62, fence.as_raw_fd() as u64],
                                        );
                                    }
                                    if flags.contains(Flags::TEST_ONLY) {
                                        return Ok(());
                                    }
                                    assert_eq!(key, cookie);
                                    if expected == Admission::Busy {
                                        return Err(Errno::BUSY.into());
                                    }
                                    Ok(())
                                })
                            },
                            gone,
                        )?;
                        Ok(cookie)
                    },
                    gone,
                );
                assert_eq!(result.unwrap(), expected);
                if expected == Admission::Busy {
                    assert_eq!(vrr.snapshot(), before);
                    assert_eq!(flips.complete(cookie, flip(flips.crtc)), None);
                    assert!(next.available());
                }
            }
            assert!(!next.available());
            assert!(
                flips
                    .verified(&mut signal, &mut vrr, cookie, flip(flips.crtc), |_| {
                        Readback::single(Ok(()))
                    })
                    .is_some()
            );
            // The following ordinary flip releases this shared front buffer.
            assert!(
                flips
                    .submit(flips.id, cookie + 10, |_| Ok(cookie + 10))
                    .unwrap()
            );
            assert!(flips.complete(cookie + 10, flip(flips.crtc)).is_some());
            assert!(next.available());
        }
    }

    #[test]
    fn a_failed_composed_commit_distinguishes_fallback_from_master_or_device_loss() {
        let (mut flips, signal, mut vrr) = queue(panel(false).route.crtc);
        let next = buffer(flips.id, 62);
        for errno in [Errno::INVAL, Errno::ACCESS, Errno::NODEV] {
            let result = flips.submit_buffer(
                4,
                &next,
                &signal,
                &mut vrr,
                |_| Err(PresentError::Rejected(SignalFailure::Commit, errno.into())),
                gone,
            );
            match errno {
                Errno::INVAL => assert_eq!(result.unwrap(), Admission::Rejected),
                Errno::ACCESS => assert!(matches!(result, Err(PresentError::Denied))),
                _ => assert!(matches!(result, Err(PresentError::Device(e)) if gone(&e))),
            }
            assert!(next.available());
            assert_eq!(flips.complete(1, flip(flips.crtc)), None);
        }
    }

    #[test]
    fn unresolved_composed_reads_require_a_proven_replacement_even_after_shutdown() {
        let route = panel(false).route;
        for disabled in [true, false] {
            let (mut flips, signal, mut vrr) = queue(route.crtc);
            let first = buffer(flips.id, 61);
            let next = buffer(flips.id, 62);
            let node = Node::pin(first.as_fd().try_clone_to_owned().unwrap()).unwrap();
            let retired = Retired::default();
            assert_eq!(
                flips
                    .submit_buffer(7, &first, &signal, &mut vrr, |_| Ok(1), gone)
                    .unwrap(),
                Admission::Accepted
            );
            assert!(flips.complete(1, flip(route.crtc)).is_some());
            assert_eq!(
                flips
                    .submit_buffer(8, &next, &signal, &mut vrr, |_| Ok(2), gone)
                    .unwrap(),
                Admission::Accepted
            );
            retired.retire(&node, route, &mut flips, disabled);
            assert_eq!(first.available(), disabled);
            assert_eq!(next.available(), disabled);
            retired.completed(&node, route.crtc, 2);
            assert!(first.available());
            drop(retired);
            assert_eq!(next.available(), disabled);
        }
    }
}
