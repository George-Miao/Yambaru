use std::cell::RefCell;
use std::io;
use std::os::fd::AsFd;
use std::rc::{Rc, Weak};

use drm::buffer::DrmFourcc;
use drm::control::{AtomicCommitFlags as Flags, Device, crtc, framebuffer, from_u32};
use drm_ffi::{DRM_MODE_FB_MODIFIERS, gem, mode};

use super::{Card, Flips, Imported, Modeset, Pending, Route, Scanout, denied};
use crate::atomic::Arrays;
use crate::card::Node;
use crate::{Encoding, SignalState, VrrState};

/// A read of the original DMA-BUF. Normal destruction retires the read.
pub trait DirectSource: AsFd + 'static {
    /// Final shutdown without proof that scanout stopped. Close resources
    /// without ever notifying the producer that this buffer is reusable.
    fn abandon(self: Box<Self>);
}

/// Synchronization of a direct primary flip. `Async` permits tearing; it
/// does not guarantee that the hardware switched between retraces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlipMode {
    Sync,
    Async,
}

impl FlipMode {
    pub(crate) fn for_primary(self, capable: bool, front: Option<Self>, refresh: VrrState) -> Self {
        if capable && front.is_some() && !refresh.active && !refresh.pending {
            self
        } else {
            Self::Sync
        }
    }
}

/// Why the client buffer could not be submitted to the primary plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectFailure {
    Unavailable,
    Layout,
    Import,
    Framebuffer,
    Test,
    Commit,
}

type Attempt<T> = Result<T, (DirectFailure, io::Error)>;

// An unresolved read must not keep a revoked seat device open. On a live
// file remove the FB before returning the buffer to its producer. Otherwise
// the kernel owns file cleanup; never issue RMFB on a reopened device.
#[derive(Debug)]
pub(super) struct Framebuffer {
    pub(super) card: Weak<Card>,
    pub(super) id: framebuffer::Handle,
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        if let Some(card) = self.card.upgrade()
            && !card.revoked()
        {
            let _ = card.destroy_framebuffer(self.id);
        }
    }
}

pub(super) struct Direct {
    fb: Framebuffer,
    source: Box<dyn DirectSource>,
    mode: FlipMode,
}

impl Framebuffer {
    pub(super) fn import(
        card: &Rc<Card>,
        source: impl AsFd,
        [width, height]: [u32; 2],
        format: DrmFourcc,
        stride: u32,
        offset: u32,
    ) -> Attempt<Self> {
        const LINEAR: u64 = 0;
        let fd = card.as_fd();
        // PRIME aliases imports of the same object on one DRM file. This
        // file is private, dumb buffers are never exported and imports are
        // serialized. Leave no GEM handle alive across attempts, including
        // when ADDFB2 fails. The FB keeps its own reference on success.
        let handle = gem::fd_to_handle(fd, source.as_fd())
            .map_err(|e| (DirectFailure::Import, e))?
            .handle;
        let added = mode::add_fb2(
            fd,
            width,
            height,
            format as u32,
            &[handle, 0, 0, 0],
            &[stride, 0, 0, 0],
            &[offset, 0, 0, 0],
            &[LINEAR, 0, 0, 0],
            DRM_MODE_FB_MODIFIERS,
        );
        let closed = gem::close(fd, handle);
        let added = added.map_err(|e| (DirectFailure::Framebuffer, e))?;
        let fb = Framebuffer {
            card: Rc::downgrade(card),
            id: from_u32(added.fb_id).expect("DRM returned a zero framebuffer ID"),
        };
        closed.map_err(|e| (DirectFailure::Import, e))?;
        Ok(fb)
    }
}

impl Direct {
    fn import(
        card: &Rc<Card>,
        source: impl DirectSource,
        size: [u32; 2],
        stride: u32,
        mode: FlipMode,
    ) -> Attempt<Self> {
        let fb = Framebuffer::import(card, &source, size, DrmFourcc::Xrgb8888, stride, 0)?;
        Ok(Self {
            fb,
            source: Box::new(source),
            mode,
        })
    }

    fn submit(
        mut self,
        modeset: &mut Modeset,
        cookie: u64,
        submit: impl FnMut(&Arrays<'_>, Flags, u64) -> io::Result<()>,
    ) -> Attempt<Self> {
        self.mode = modeset.direct(self.fb.id, cookie, self.mode, submit)?;
        Ok(self)
    }
}

fn eligible(
    signal: SignalState,
    refresh: VrrState,
    (width, height): (u16, u16),
    size: [u32; 2],
    stride: u32,
) -> Result<(), DirectFailure> {
    if !signal.settled || signal.target != Encoding::Sdr || refresh.pending {
        return Err(DirectFailure::Unavailable);
    }
    if size != [u32::from(width), u32::from(height)]
        || stride < u32::from(width) * 4
        || !stride.is_multiple_of(4)
    {
        return Err(DirectFailure::Layout);
    }
    Ok(())
}

impl Flips {
    pub(super) fn direct_mode(&self) -> Option<FlipMode> {
        match &self.imported {
            Some(Imported::Direct(direct)) => Some(direct.mode),
            Some(Imported::Composed(_)) | None => None,
        }
    }

    fn submit_direct(
        &mut self,
        frame: u64,
        next_cookie: &mut u64,
        submit: impl FnOnce(u64) -> Attempt<Direct>,
    ) -> Attempt<Option<FlipMode>> {
        let mut accepted = None;
        self.queue(frame, |_| -> Attempt<_> {
            let cookie = next_cookie
                .checked_add(1)
                .expect("DRM flip cookie exhausted");
            let direct = submit(cookie)?;
            accepted = Some(direct.mode);
            *next_cookie = cookie;
            Ok((cookie, Some(Imported::Direct(direct))))
        })?;
        Ok(accepted)
    }
}

impl Scanout {
    pub fn direct_mode(&self) -> Option<FlipMode> {
        self.flips.direct_mode()
    }

    pub fn present_direct(
        &mut self,
        frame: u64,
        next_cookie: &mut u64,
        source: impl DirectSource,
        size: [u32; 2],
        stride: u32,
        mode: FlipMode,
    ) -> io::Result<Result<FlipMode, DirectFailure>> {
        if let Err(reason) = eligible(self.signal(), self.vrr(), self.mode.size(), size, stride) {
            return Ok(Err(reason));
        }
        let card = &self.card;
        if !card.retired.admits(&card.node, self.route()) {
            return Ok(Err(DirectFailure::Unavailable));
        }
        let result = self.flips.submit_direct(frame, next_cookie, |cookie| {
            let direct = Direct::import(card, source, size, stride, mode)?;
            direct.submit(&mut self.modeset, cookie, |arrays, flags, key| {
                let result = arrays.submit(card, flags, key);
                if result.as_ref().is_err_and(denied) {
                    card.revoke();
                }
                result
            })
        });
        match result {
            Ok(accepted) => Ok(accepted.ok_or(DirectFailure::Unavailable)),
            Err((_, error)) if denied(&error) => Err(error),
            Err((DirectFailure::Test | DirectFailure::Commit, error)) if card.lost(&error) => {
                Err(error)
            }
            Err((reason, _)) => Ok(Err(reason)),
        }
    }
}

// At most one pair per unresolved route. A blocking black modeset replaces
// the primary and disables any inherited planes on its CRTC. A different
// connector's flip, new seat lease or reused frame number proves nothing.
#[derive(Default)]
pub(crate) struct Retired {
    imports: RefCell<Vec<Held>>,
    pub(crate) leases: crate::lease::Retirements,
}

struct Held {
    node: Rc<Node>,
    route: Route,
    front: Option<Imported>,
    pending: Option<Pending>,
}

impl Held {
    fn conflicts(&self, node: &Node, route: Route) -> bool {
        self.node.same(node) && self.route.conflicts(route)
    }
}

impl Retired {
    pub(super) fn retire(&self, node: &Rc<Node>, route: Route, flips: &mut Flips, disabled: bool) {
        let front = flips.imported.take();
        let pending = flips.pending.take();
        if !disabled && (front.is_some() || pending.as_ref().is_some_and(|p| p.imported.is_some()))
        {
            self.imports.borrow_mut().push(Held {
                node: node.clone(),
                route,
                front,
                pending,
            });
        }
    }

    pub(crate) fn admits(&self, node: &Node, route: Route) -> bool {
        let held = self.imports.borrow();
        // DRM routes are represented by a 32-bit possible_crtcs mask. Never
        // keep admitting new card generations after a card's worth of lost
        // reads, even when repeated removal prevents a matching re-enable.
        held.len() < u32::BITS as usize && !held.iter().any(|h| h.conflicts(node, route))
    }

    pub(crate) fn awaiting(&self, node: &Rc<Node>) -> bool {
        self.imports
            .borrow()
            .iter()
            .any(|held| Rc::ptr_eq(&held.node, node) && held.pending.is_some())
    }

    pub(crate) fn completed(&self, node: &Rc<Node>, crtc: crtc::Handle, cookie: u64) {
        let mut held = self.imports.borrow_mut();
        let Some(index) = held.iter().position(|h| {
            Rc::ptr_eq(&h.node, node)
                && h.route.crtc == crtc
                && h.pending.as_ref().is_some_and(|flip| flip.cookie == cookie)
        }) else {
            return;
        };
        let item = &mut held[index];
        item.front = item.pending.take().unwrap().imported;
        if item.front.is_none() {
            held.swap_remove(index);
        }
    }

    pub(crate) fn replaced(&self, node: &Node, route: Route) {
        self.imports
            .borrow_mut()
            .retain(|held| !held.conflicts(node, route));
    }
}

impl Drop for Retired {
    fn drop(&mut self) {
        for held in self.imports.get_mut().drain(..) {
            for imported in held
                .front
                .into_iter()
                .chain(held.pending.and_then(|flip| flip.imported))
            {
                match imported {
                    Imported::Direct(direct) => direct.source.abandon(),
                    Imported::Composed(buffer) => buffer.abandon(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::{BorrowedFd, OwnedFd};
    use std::time::Duration;

    use drm::control::PageFlipEvent;
    use drm::control::connector::Interface;
    use rustix::fs::{MemfdFlags, memfd_create};
    use rustix::io::Errno;

    use super::*;
    use crate::modeset::Readback;
    use crate::modeset::tests::panel;
    use crate::signal::Signal;
    use crate::stamp::Counter;
    use crate::vrr::Vrr;
    use crate::{Event, FrameRefresh, OutputId, SignalPolicy};

    // Distinct reads of the same allocation. No device or import is needed
    // to exercise the real queue, primary transaction and retirement paths.
    struct Buffer {
        fd: OwnedFd,
        released: RefCell<Vec<(u8, bool)>>,
    }

    impl Buffer {
        fn new() -> Rc<Self> {
            Rc::new(Self {
                fd: memfd_create(c"reads", MemfdFlags::CLOEXEC).unwrap(),
                released: RefCell::default(),
            })
        }

        fn read(self: &Rc<Self>, id: u8) -> Direct {
            self.primary(id, FlipMode::Sync)
        }

        fn primary(self: &Rc<Self>, id: u8, mode: FlipMode) -> Direct {
            Direct {
                mode,
                fb: Framebuffer {
                    card: Weak::new(),
                    id: from_u32(100 + u32::from(id)).unwrap(),
                },
                source: Box::new(Read {
                    buffer: self.clone(),
                    id,
                    abandoned: false,
                }),
            }
        }
    }

    struct Read {
        buffer: Rc<Buffer>,
        id: u8,
        abandoned: bool,
    }

    impl AsFd for Read {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.buffer.fd.as_fd()
        }
    }

    impl DirectSource for Read {
        fn abandon(mut self: Box<Self>) {
            self.abandoned = true;
        }
    }

    impl Drop for Read {
        fn drop(&mut self) {
            self.buffer
                .released
                .borrow_mut()
                .push((self.id, self.abandoned));
        }
    }

    fn queue(route: Route) -> Flips {
        Flips {
            id: OutputId::next(),
            crtc: route.crtc,
            counter: Counter::new("fixture", Interface::DisplayPort),
            front: 0,
            imported: None,
            pending: None,
        }
    }

    fn flip(crtc: crtc::Handle) -> PageFlipEvent {
        PageFlipEvent {
            crtc,
            frame: 12,
            duration: Duration::from_millis(16),
        }
    }

    #[test]
    fn direct_requires_a_verified_sdr_mode_and_no_pending_refresh_change() {
        let mut signal = Signal::default();
        let mut vrr = Vrr::new(true, false);
        let check = |signal: &Signal, vrr: &Vrr, size, stride| {
            eligible(signal.snapshot(), vrr.snapshot(), (80, 60), size, stride)
        };
        let unavailable = Err(DirectFailure::Unavailable);
        signal
            .configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
            .unwrap();
        assert_eq!(check(&signal, &vrr, [80, 60], 320), unavailable);
        assert!(signal.flipped(|| Ok(())));
        for (size, stride) in [
            ([80, 59], 320),
            ([81, 60], 324),
            ([80, 60], 316),
            ([80, 60], 321),
        ] {
            assert_eq!(
                check(&signal, &vrr, size, stride),
                Err(DirectFailure::Layout)
            );
        }
        assert_eq!(check(&signal, &vrr, [80, 60], 384), Ok(()));
        assert!(vrr.request(true, true));
        assert_eq!(check(&signal, &vrr, [80, 60], 320), unavailable);
        vrr.request(false, true);
        signal.suspended();
        assert_eq!(check(&signal, &vrr, [80, 60], 320), unavailable);
    }

    #[test]
    fn async_requires_opt_in_support_and_a_fixed_direct_front() {
        use FlipMode::{Async, Sync};

        let fixed = VrrState::default();
        let active = VrrState {
            active: true,
            capable: true,
            ..fixed
        };
        let pending = VrrState {
            pending: true,
            capable: true,
            ..fixed
        };
        assert_eq!(Async.for_primary(true, None, fixed), Sync);
        for front in [Some(Sync), Some(Async)] {
            assert_eq!(Sync.for_primary(true, front, fixed), Sync);
            assert_eq!(Async.for_primary(false, front, fixed), Sync);
            assert_eq!(Async.for_primary(true, front, active), Sync);
            assert_eq!(Async.for_primary(true, front, pending), Sync);
            assert_eq!(Async.for_primary(true, front, fixed), Async);
        }
    }

    #[test]
    fn async_refusal_retests_the_same_primary_and_latches_only_the_synchronous_retry() {
        let test = Flags::TEST_ONLY;
        let event = Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT;
        let tearing = Flags::PAGE_FLIP_ASYNC;
        for reject in [test | tearing, event | tearing] {
            let buffer = Buffer::new();
            let mut mode = panel(false);
            let mut flips = queue(mode.route);
            flips.imported = Some(Imported::Direct(buffer.primary(1, FlipMode::Async)));
            let mut cookie = 1 << 42;
            let next = cookie + 1;
            let mut calls = Vec::new();
            let accepted = flips.submit_direct(9, &mut cookie, |key| {
                buffer
                    .primary(2, FlipMode::Async)
                    .submit(&mut mode, key, |arrays, flags, key| {
                        arrays.assert_layout(&[13], &[1], &[12], &[102]);
                        assert_eq!(key, next);
                        calls.push(flags);
                        if flags == reject {
                            return Err(Errno::INVAL.into());
                        }
                        Ok(())
                    })
            });
            assert_eq!(accepted.unwrap(), Some(FlipMode::Sync));
            if reject == (test | tearing) {
                assert_eq!(calls, [test | tearing, test, event]);
            } else {
                assert_eq!(calls, [test | tearing, event | tearing, test, event]);
            }
            assert_eq!(cookie, next);
            assert_eq!(flips.direct_mode(), Some(FlipMode::Async));
            assert!(buffer.released.borrow().is_empty());
            assert!(matches!(
                flips.complete(next, flip(flips.crtc)),
                Some(Event::Flipped { frame: 9, .. })
            ));
            assert_eq!(flips.direct_mode(), Some(FlipMode::Sync));
            assert_eq!(*buffer.released.borrow(), [(1, false)]);
        }
    }

    #[test]
    fn async_permission_or_device_loss_never_retries_or_consumes_the_cookie() {
        for error in [
            Errno::ACCESS,
            Errno::PERM,
            Errno::NODEV,
            Errno::NOENT,
            Errno::NXIO,
        ] {
            for stage in [DirectFailure::Test, DirectFailure::Commit] {
                let buffer = Buffer::new();
                let mut mode = panel(false);
                let mut flips = queue(mode.route);
                flips.imported = Some(Imported::Direct(buffer.read(1)));
                let mut cookie = 8;
                let result = flips.submit_direct(3, &mut cookie, |key| {
                    buffer
                        .primary(2, FlipMode::Async)
                        .submit(&mut mode, key, |_, flags, _| {
                            assert!(flags.contains(Flags::PAGE_FLIP_ASYNC));
                            if stage == DirectFailure::Commit && flags.contains(Flags::TEST_ONLY) {
                                return Ok(());
                            }
                            Err(error.into())
                        })
                });
                let (failure, cause) = result.unwrap_err();
                assert_eq!(failure, stage);
                assert_eq!(Errno::from_io_error(&cause), Some(error));
                assert_eq!(cookie, 8);
                assert!(flips.pending.is_none());
                assert_eq!(flips.direct_mode(), Some(FlipMode::Sync));
                assert_eq!(*buffer.released.borrow(), [(2, false)]);
            }
        }
    }

    #[test]
    fn rejected_direct_attempts_leave_the_same_frame_and_composed_slot_available() {
        for (requested, reject) in [
            (FlipMode::Sync, DirectFailure::Test),
            (FlipMode::Sync, DirectFailure::Commit),
            (FlipMode::Async, DirectFailure::Test),
            (FlipMode::Async, DirectFailure::Commit),
        ] {
            let buffer = Buffer::new();
            let mut mode = panel(false);
            let mut flips = queue(mode.route);
            let mut cookie = 1 << 42;
            let event = Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT;
            let first = cookie + 1;
            let mut calls = Vec::new();
            assert_eq!(
                flips
                    .submit_direct(16, &mut cookie, |key| {
                        buffer.read(1).submit(&mut mode, key, |arrays, flags, key| {
                            arrays.assert_layout(&[13], &[1], &[12], &[101]);
                            calls.push((flags, key));
                            Ok(())
                        })
                    })
                    .unwrap(),
                Some(FlipMode::Sync)
            );
            assert_eq!(calls, [(Flags::TEST_ONLY, first), (event, first)]);
            assert!(flips.imported.is_none());
            assert!(flips.complete(first, flip(flips.crtc)).is_some());

            let mut tested = false;
            let result = flips.submit_direct(17, &mut cookie, |key| {
                buffer
                    .primary(2, requested)
                    .submit(&mut mode, key, |arrays, flags, key| {
                        arrays.assert_layout(&[13], &[1], &[12], &[102]);
                        assert_eq!(key, first + 1);
                        if flags == (Flags::TEST_ONLY | Flags::PAGE_FLIP_ASYNC) {
                            assert_eq!(requested, FlipMode::Async);
                            return Err(Errno::INVAL.into());
                        }
                        if flags == Flags::TEST_ONLY {
                            tested = true;
                            if reject == DirectFailure::Commit {
                                return Ok(());
                            }
                        } else {
                            assert!(tested);
                            assert_eq!(flags, event);
                        }
                        Err(Errno::NOSPC.into())
                    })
            });
            let (failure, cause) = result.unwrap_err();
            assert_eq!(failure, reject);
            assert_eq!(Errno::from_io_error(&cause), Some(Errno::NOSPC));
            assert_eq!(cookie, first);
            assert_eq!(*buffer.released.borrow(), [(2, false)]);
            assert!(
                flips
                    .submit(flips.id, 17, |back| {
                        assert_eq!(back, 1);
                        Ok(first + 1)
                    })
                    .unwrap()
            );
            assert!(flips.imported.is_some());
            assert_eq!(flips.complete(first, flip(flips.crtc)), None);
            assert_eq!(*buffer.released.borrow(), [(2, false)]);
            assert!(matches!(
                flips.complete(first + 1, flip(flips.crtc)),
                Some(Event::Flipped { frame: 17, .. })
            ));
            assert!(flips.imported.is_none());
            assert_eq!(*buffer.released.borrow(), [(2, false), (1, false)]);
        }
    }

    #[test]
    fn repeated_direct_reads_survive_discarded_feedback_and_stale_completions() {
        let buffer = Buffer::new();
        let mut mode = panel(false);
        let mut flips = queue(mode.route);
        flips.counter = Counter::new("amdgpu", Interface::DisplayPort);
        let mut cookie = 0;
        assert_eq!(
            flips
                .submit_direct(7, &mut cookie, |_| Ok(buffer.read(1)))
                .unwrap(),
            Some(FlipMode::Sync)
        );
        // Discard the caller's receipt, not the hardware read.
        let _ = flips.complete(cookie, flip(flips.crtc));
        let mut calls = Vec::new();
        let accepted = flips.submit_direct(7, &mut cookie, |key| {
            buffer
                .primary(2, FlipMode::Async)
                .submit(&mut mode, key, |arrays, flags, key| {
                    arrays.assert_layout(&[13], &[1], &[12], &[102]);
                    calls.push((flags, key));
                    Ok(())
                })
        });
        assert_eq!(accepted.unwrap(), Some(FlipMode::Async));
        assert_eq!(
            calls,
            [
                (Flags::TEST_ONLY | Flags::PAGE_FLIP_ASYNC, cookie),
                (
                    Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT | Flags::PAGE_FLIP_ASYNC,
                    cookie
                ),
            ]
        );
        assert_eq!(
            flips
                .submit_direct(7, &mut cookie, |_| panic!("busy"))
                .unwrap(),
            None
        );
        assert_eq!(flips.complete(cookie - 1, flip(flips.crtc)), None);
        assert_eq!(flips.complete(cookie, flip(from_u32(44).unwrap())), None);
        assert_eq!(flips.direct_mode(), Some(FlipMode::Sync));
        assert!(buffer.released.borrow().is_empty());
        let mut event = flip(flips.crtc);
        event.frame = 0;
        event.duration = Duration::ZERO;
        let now = || {
            Duration::try_from(rustix::time::clock_gettime(
                rustix::time::ClockId::Monotonic,
            ))
            .unwrap()
        };
        let committed = now();
        let Some(Event::Flipped { stamp, .. }) = flips.complete(cookie, event) else {
            panic!("missing asynchronous completion");
        };
        assert!(stamp.estimated && !stamp.vsync && !stamp.hardware_clock);
        assert!((committed..=now()).contains(&stamp.time));
        assert_eq!(stamp.sequence, 0);
        assert_eq!(*buffer.released.borrow(), [(1, false)]);
        assert!(flips.submit(flips.id, 7, |_| Ok(cookie + 1)).unwrap());
        assert_eq!(flips.direct_mode(), Some(FlipMode::Async));
        assert_eq!(*buffer.released.borrow(), [(1, false)]);
        let Some(Event::Flipped { stamp, .. }) = flips.complete(cookie + 1, flip(flips.crtc))
        else {
            panic!("missing synchronized replacement");
        };
        assert!(stamp.vsync && !stamp.estimated);
        assert_eq!(stamp.sequence, 12);
        assert_eq!(flips.direct_mode(), None);
        assert_eq!(*buffer.released.borrow(), [(1, false), (2, false)]);
    }

    #[test]
    fn discarded_refresh_receipt_still_replaces_the_client_primary() {
        let mut mode = panel(true);
        let mut flips = queue(mode.route);
        let mut signal = Signal::default();
        let mut vrr = Vrr::new(true, false);
        signal
            .configure(SignalPolicy::Sdr, 203, false, None, Ok(()))
            .unwrap();
        assert!(signal.flipped(|| Ok(())));
        let buffer = Buffer::new();
        let mut cookie = 0;
        flips
            .submit_direct(1, &mut cookie, |_| Ok(buffer.read(1)))
            .unwrap();
        assert!(flips.complete(cookie, flip(flips.crtc)).is_some());
        assert!(vrr.request(true, true));
        assert!(
            flips
                .submit(flips.id, 2, |_| {
                    vrr.flip(
                        true,
                        FrameRefresh::Requested,
                        |change| {
                            mode.flip(
                                crate::atomic::Image::ready(from_u32(41).unwrap()),
                                2,
                                change,
                                |_, _, _| Ok(()),
                            )
                        },
                        crate::card::gone,
                    )?;
                    Ok(2)
                })
                .unwrap()
        );
        assert!(buffer.released.borrow().is_empty());
        let event = flips.verified(&mut signal, &mut vrr, 2, flip(mode.route.crtc), |_| {
            Readback::single(Err(io::ErrorKind::InvalidData.into()))
        });
        assert!(matches!(event, Some(Event::Discarded { frame: 2, .. })));
        assert!(flips.imported.is_none());
        assert_eq!(*buffer.released.borrow(), [(1, false)]);
    }

    #[test]
    fn blocking_disable_retires_even_an_unreported_replacement() {
        let buffer = Buffer::new();
        let route = panel(false).route;
        let mut flips = queue(route);
        let mut cookie = 0;
        let retired = Retired::default();
        let node = Node::pin(buffer.fd.try_clone().unwrap()).unwrap();
        flips
            .submit_direct(1, &mut cookie, |_| Ok(buffer.read(1)))
            .unwrap();
        assert!(flips.complete(cookie, flip(route.crtc)).is_some());
        flips
            .submit_direct(2, &mut cookie, |_| Ok(buffer.read(2)))
            .unwrap();
        assert!(buffer.released.borrow().is_empty());
        retired.retire(&node, route, &mut flips, true);
        assert!(retired.admits(&node, route));
        buffer.released.borrow_mut().sort_unstable();
        assert_eq!(*buffer.released.borrow(), [(1, false), (2, false)]);
    }

    #[test]
    fn failed_disable_requires_a_matching_replacement_or_abandonment() {
        let route = panel(false).route;
        let mut peer = route;
        peer.crtc = from_u32(31).unwrap();
        peer.plane = from_u32(32).unwrap();
        let buffer = Buffer::new();
        let retired = Retired::default();
        let node = Node::pin(buffer.fd.try_clone().unwrap()).unwrap();
        let reopened = Node::pin(buffer.fd.try_clone().unwrap()).unwrap();
        let other = Node::pin(memfd_create(c"reads", MemfdFlags::CLOEXEC).unwrap()).unwrap();
        let mut cookie = 0;
        for id in [1, 3] {
            let mut flips = queue(route);
            flips
                .submit_direct(1, &mut cookie, |_| Ok(buffer.read(id)))
                .unwrap();
            assert!(flips.complete(cookie, flip(route.crtc)).is_some());
            flips
                .submit_direct(2, &mut cookie, |_| {
                    Ok(buffer.primary(id + 1, FlipMode::Async))
                })
                .unwrap();
            retired.retire(&node, route, &mut flips, false);
            drop(flips);
            retired.replaced(&other, route);
            retired.replaced(&node, peer);
            assert!(!retired.admits(&reopened, route));
            assert!(retired.admits(&node, peer));
            assert!(retired.admits(&other, route));
            if id == 1 {
                assert!(buffer.released.borrow().is_empty());
                retired.replaced(&reopened, route);
                assert!(retired.admits(&node, route));
            }
            assert_eq!(*buffer.released.borrow(), [(1, false), (2, false)]);
        }
        drop(retired);
        assert_eq!(
            *buffer.released.borrow(),
            [(1, false), (2, false), (3, true), (4, true)]
        );
        assert_eq!(Rc::strong_count(&buffer), 1);
    }

    #[test]
    fn final_close_uses_queued_completions_but_never_waits_for_a_missing_flip() {
        use std::os::unix::net::UnixDatagram;

        use crate::heads::drain_retired;

        let route = panel(false).route;
        let buffer = Buffer::new();
        let retired = Retired::default();
        let node = Node::pin(buffer.fd.try_clone().unwrap()).unwrap();
        let mut flips = queue(route);
        let mut cookie = 1 << 41;
        flips
            .submit_direct(1, &mut cookie, |_| Ok(buffer.read(1)))
            .unwrap();
        assert!(flips.complete(cookie, flip(route.crtc)).is_some());
        cookie += 1;
        flips.submit(flips.id, 2, |_| Ok(cookie)).unwrap();
        retired.retire(&node, route, &mut flips, false);
        let (tx, rx) = UnixDatagram::pair().unwrap();
        rx.set_nonblocking(true).unwrap();
        drain_retired(&rx, &node, &retired);
        assert!(buffer.released.borrow().is_empty());
        for key in [cookie - 1, cookie] {
            let mut bytes = Vec::new();
            bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
            bytes.extend(32_u32.to_ne_bytes());
            bytes.extend(key.to_ne_bytes());
            for field in [23, 123_456, 101, u32::from(route.crtc)] {
                bytes.extend(field.to_ne_bytes());
            }
            tx.send(&bytes).unwrap();
        }
        drain_retired(&rx, &node, &retired);
        assert_eq!(*buffer.released.borrow(), [(1, false)]);
        assert!(retired.admits(&node, route));
    }

    #[test]
    fn late_replacement_retires_only_the_front_of_the_original_open() {
        let route = panel(false).route;
        for primary in [true, false] {
            let buffer = Buffer::new();
            let retired = Retired::default();
            let node = Node::pin(buffer.fd.try_clone().unwrap()).unwrap();
            let reopened = Node::pin(buffer.fd.try_clone().unwrap()).unwrap();
            let mut flips = queue(route);
            let mut cookie = 1 << 41;
            flips
                .submit_direct(1, &mut cookie, |_| Ok(buffer.read(1)))
                .unwrap();
            assert!(flips.complete(cookie, flip(route.crtc)).is_some());
            if primary {
                flips
                    .submit_direct(2, &mut cookie, |_| Ok(buffer.read(2)))
                    .unwrap();
            } else {
                cookie += 1;
                flips.submit(flips.id, 2, |_| Ok(cookie)).unwrap();
            }
            retired.retire(&node, route, &mut flips, false);
            retired.completed(&node, route.crtc, cookie - 1);
            retired.completed(&node, from_u32(31).unwrap(), cookie);
            retired.completed(&reopened, route.crtc, cookie);
            assert!(buffer.released.borrow().is_empty());
            retired.completed(&node, route.crtc, cookie);
            retired.completed(&node, route.crtc, cookie);
            assert_eq!(*buffer.released.borrow(), [(1, false)]);
            assert_eq!(retired.admits(&node, route), !primary);
            drop(retired);
            if primary {
                assert_eq!(*buffer.released.borrow(), [(1, false), (2, true)]);
            }
        }
    }
}
