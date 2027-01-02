use std::io;
use std::os::fd::AsFd;
use std::rc::Rc;

use drm::buffer::DrmFourcc;
use drm::control::{Device, Mode, PageFlipEvent, crtc, framebuffer, from_u32};
use drm_ffi::drm_mode_create_dumb;
use drm_ffi::mode::dumbbuffer;
use memmap2::{MmapMut, MmapOptions};

use crate::atomic::{Image, Request};
use crate::card::{Card, Link, Nodes};
use crate::modeset::{Check, Modeset, Readback, Route};
use crate::signal::{Recovery, Signal};
use crate::stamp::Counter;
use crate::timing::{Start, refresh};
use crate::vrr::Vrr;
use crate::{
    Encoding, Event, FrameRefresh, Output, OutputId, SignalFailure, SignalPolicy, SignalState,
    TimingFallback, VrrState,
};

mod buffer;
mod direct;
#[cfg(test)]
mod transaction;

pub use buffer::{Admission, ScanoutBuffer};
use direct::Direct;
pub(super) use direct::Retired;
pub use direct::{DirectFailure, DirectSource, FlipMode};

// A renderer can report the same errno as a disappearing DRM device. Only
// failures at the device boundary should invalidate the output generation.
#[derive(Debug)]
pub(super) enum PresentError {
    Denied,
    Device(io::Error),
    Draw(io::Error),
    Rejected(SignalFailure, io::Error),
    Retired,
}

struct Surface {
    card: Rc<Card>,
    buffer: drm_mode_create_dumb,
    fb: framebuffer::Handle,
    map: Option<MmapMut>,
}

impl Surface {
    fn new(card: Rc<Card>, size: (u32, u32), format: DrmFourcc) -> io::Result<Self> {
        let buffer = dumbbuffer::create(card.as_fd(), size.0, size.1, 32, 0)?;
        // Legacy ADDFB can choose a different channel order. Bind the exact
        // one-plane fourcc used by the renderer and primary plane instead.
        let fb = match drm_ffi::mode::add_fb2(
            card.as_fd(),
            size.0,
            size.1,
            format as u32,
            &[buffer.handle, 0, 0, 0],
            &[buffer.pitch, 0, 0, 0],
            &[0; 4],
            &[0; 4],
            0,
        ) {
            Ok(fb) => from_u32(fb.fb_id).expect("DRM returned a zero framebuffer ID"),
            Err(e) => {
                let _ = dumbbuffer::destroy(card.as_fd(), buffer.handle);
                return Err(e);
            }
        };
        Ok(Self {
            card,
            buffer,
            fb,
            map: None,
        })
    }

    // Map on first write so a failed map remains retryable at the same
    // boundary as before. Keep the page tables warm across subsequent flips.
    fn pixels(&mut self) -> io::Result<&mut [u8]> {
        if self.map.is_none() {
            let len = mapping_len(&self.buffer)?;
            let fd = self.card.as_fd();
            let offset = dumbbuffer::map(fd, self.buffer.handle, 0, 0)?.offset;
            // SAFETY: This unexported, fixed-size allocation has one mapping,
            // dropped before its handle. KMS only reads it. We borrow pixels
            // before modeset or for the idle slot selected by Flips::submit,
            // never while queued or displayed.
            self.map = Some(unsafe { MmapOptions::new().offset(offset).len(len).map_mut(&fd)? });
        }
        Ok(self.map.as_deref_mut().unwrap())
    }

    fn draw(
        &mut self,
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<FrameRefresh>,
    ) -> Result<FrameRefresh, PresentError> {
        let width = self.buffer.width as i32;
        let height = self.buffer.height as i32;
        let stride = self.buffer.pitch as usize;
        let map = self.pixels().map_err(PresentError::Device)?;
        draw(&mut map[..stride * height as usize], width, height, stride)
            .map_err(PresentError::Draw)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        drop(self.map.take());
        if !self.card.revoked() {
            let _ = self.card.destroy_framebuffer(self.fb);
            let _ = dumbbuffer::destroy(self.card.as_fd(), self.buffer.handle);
        }
    }
}

// Map the full DRM allocation, but expose only the pitched rows to draw.
fn mapping_len(buffer: &drm_mode_create_dumb) -> io::Result<usize> {
    let row = u64::from(buffer.width) * 4;
    let pitch = u64::from(buffer.pitch);
    if row == 0
        || buffer.height == 0
        || buffer.height > i32::MAX as u32
        || pitch < row
        || pitch * u64::from(buffer.height) > buffer.size
        || buffer.size > isize::MAX as u64
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(buffer.size as usize)
}

// Keep both SDR buffers available for rollback even under VRAM pressure.
// Both pairs share a front/back index; a failed submit never advances it.
struct Buffers<T> {
    sdr: [T; 2],
    hdr: Option<[T; 2]>,
}

impl<T> Buffers<T> {
    fn back(
        &mut self,
        index: usize,
        encoding: Encoding,
        mut allocate: impl FnMut(DrmFourcc) -> Result<T, PresentError>,
    ) -> Result<&mut T, PresentError> {
        match encoding {
            Encoding::Sdr => Ok(&mut self.sdr[index]),
            Encoding::Pq => {
                if self.hdr.is_none() {
                    let mut new = || allocate(DrmFourcc::Xrgb2101010);
                    self.hdr = Some([new()?, new()?]);
                }
                Ok(&mut self.hdr.as_mut().unwrap()[index])
            }
        }
    }
}

// Imported primaries share the same cookie, replacement and retirement
// rules. Only a client read grants eligibility for asynchronous flips.
enum Imported {
    Direct(Direct),
    Composed(Rc<buffer::Allocation>),
}

// Frame numbers belong to the caller and can repeat, even on the same
// CRTC. Only the card-wide submission cookie identifies a kernel request.
struct Pending {
    frame: u64,
    cookie: u64,
    imported: Option<Imported>,
}

struct Flips {
    id: OutputId,
    crtc: crtc::Handle,

    // Only a latched dumb buffer advances the shared SDR/PQ slot.
    front: usize,

    imported: Option<Imported>,
    pending: Option<Pending>,
    counter: Counter,
}

impl Flips {
    fn can_switch(&self, vrr: &Vrr) -> bool {
        self.pending.is_none() && !vrr.unverified()
    }

    fn submit(
        &mut self,
        id: OutputId,
        frame: u64,
        submit: impl FnOnce(usize) -> Result<u64, PresentError>,
    ) -> Result<bool, PresentError> {
        if id != self.id {
            return Err(PresentError::Device(io::ErrorKind::NotFound.into()));
        }
        self.queue(frame, |back| Ok((submit(back)?, None)))
    }

    fn queue<E>(
        &mut self,
        frame: u64,
        submit: impl FnOnce(usize) -> Result<(u64, Option<Imported>), E>,
    ) -> Result<bool, E> {
        if self.pending.is_some() {
            return Ok(false);
        }
        let (cookie, imported) = submit(1 - self.front)?;
        self.pending = Some(Pending {
            frame,
            cookie,
            imported,
        });
        Ok(true)
    }

    fn verified(
        &mut self,
        signal: &mut Signal,
        vrr: &mut Vrr,
        cookie: u64,
        flip: PageFlipEvent,
        readback: impl FnOnce(Check) -> Readback,
    ) -> Option<Event> {
        let event = self.complete(cookie, flip)?;
        let mut refresh = true;
        let signal_ok = if let Some(enabled) = vrr.submitted() {
            refresh = readback(Check::Vrr(enabled)).status.is_ok();
            vrr.flipped(refresh);
            true
        } else {
            let peak = signal.peak();
            signal.flipped(|| {
                let result = readback(Check::Signal(peak));
                if let Some(fixed) = result.fixed {
                    vrr.baseline(fixed);
                    refresh = fixed;
                }
                result.status
            })
        };
        if signal_ok && refresh {
            return Some(event);
        }
        let Event::Flipped { id, frame, .. } = event else {
            unreachable!()
        };
        Some(Event::Discarded {
            id,
            frame,
            refresh_only: signal_ok,
        })
    }

    fn complete(&mut self, cookie: u64, flip: PageFlipEvent) -> Option<Event> {
        if flip.crtc != self.crtc || self.pending.as_ref()?.cookie != cookie {
            return None;
        }
        let Pending {
            frame, imported, ..
        } = self.pending.take()?;
        // A discarded receipt still replaced the old primary in hardware.
        self.imported = imported;
        if self.imported.is_none() {
            self.front = 1 - self.front;
        }
        let mode = self.direct_mode().unwrap_or(FlipMode::Sync);
        Some(Event::Flipped {
            id: self.id,
            frame,
            stamp: self.counter.stamp(flip.frame, flip.duration, mode),
        })
    }
}

pub(super) struct Scanout {
    pub lost: bool,
    modeset: Modeset,
    mode: Mode,
    timing_fallback: Option<TimingFallback>,
    buffers: Buffers<Surface>,
    signal: Signal,
    vrr: Vrr,
    flips: Flips,
    card: Rc<Card>,
    pub link: Link,
}

pub(super) struct Rollback {
    signal: Signal,
    timing: Option<TimingFallback>,
    start: Start,
    pub inhibit_vrr: bool,
    pub exhausted: bool,
}

// Losing ACTIVE does not imply that VRR_ENABLED cleared. Conversely, an
// ACTIVE mismatch with confirmed fixed rate must not poison VRR policy.
fn standby_result(vrr: &mut Vrr, readback: Readback) -> io::Result<()> {
    if let Some(fixed) = readback.fixed {
        vrr.baseline(fixed);
    } else if readback.status.is_err() && vrr.snapshot().capable {
        vrr.baseline(false);
    }
    readback.initial()
}

impl Rollback {
    fn for_output(
        signal: &Signal,
        vrr: &Vrr,
        timing: Option<TimingFallback>,
        current: impl Fn() -> (Mode, bool),
    ) -> Option<Self> {
        let (signal, start, exhausted) = match signal.rollback(|| current().1) {
            Some((next, Recovery::Live)) => (next, Start::Retain(current().0), false),
            Some((next, recovery)) => (next, Start::Default, recovery == Recovery::Exhausted),
            // A fixed-refresh readback may fail on the very flip that
            // verified a new signal. Its timing was already proven.
            None if vrr.retiring() => (
                signal.restart(Recovery::Live),
                Start::Retain(current().0),
                false,
            ),
            None => return None,
        };
        Some(Self {
            signal,
            timing,
            start,
            inhibit_vrr: vrr.unverified() || vrr.inhibited(),
            exhausted: exhausted || (vrr.unverified() && vrr.inhibited()),
        })
    }

    pub fn park_on_failure(&self) -> bool {
        self.inhibit_vrr || matches!(self.start, Start::Retain(_))
    }
}

impl Scanout {
    pub fn start(
        card: Rc<Card>,
        link: Link,
        routes: &[Route],
        rollback: Option<Rollback>,
    ) -> io::Result<Self> {
        let ((modeset, front, back), mode, timing_fallback) = link.timings.start(
            rollback.as_ref().map_or(Start::Requested, |r| r.start),
            |mode| {
                let (width, height) = mode.size();
                let size = (u32::from(width), u32::from(height));
                let mut front = Surface::new(card.clone(), size, DrmFourcc::Xrgb8888)?;
                let back = Surface::new(card.clone(), size, DrmFourcc::Xrgb8888)?;
                front.pixels()?.fill(0);
                let mut error = io::Error::from(io::ErrorKind::Unsupported);
                for &route in routes {
                    match Modeset::enable(&card, route, &link, mode, front.fb) {
                        Ok(modeset) => return Ok((modeset, front, back)),
                        Err(e) if card.lost(&e) || denied(&e) => return Err(e),
                        Err(e) => error = e,
                    }
                }
                Err(error)
            },
        )?;
        let flips = Flips {
            id: OutputId::next(),
            crtc: modeset.route.crtc,
            counter: Counter::new(&link.driver, link.connector.interface()),
            front: 0,
            imported: None,
            pending: None,
        };
        Ok(Self {
            lost: false,
            vrr: Vrr::new(
                modeset.vrr_capable,
                rollback.as_ref().is_some_and(|r| r.inhibit_vrr),
            ),
            modeset,
            mode,
            // A failed wake of an already downgraded mode does not change
            // the original reason for choosing that timing.
            timing_fallback: rollback.as_ref().and_then(|r| r.timing).or(timing_fallback),
            buffers: Buffers {
                sdr: [front, back],
                hdr: None,
            },
            signal: rollback.map(|r| r.signal).unwrap_or_default(),
            flips,
            card,
            link,
        })
    }

    pub fn id(&self) -> OutputId {
        self.flips.id
    }

    pub fn route(&self) -> Route {
        self.modeset.route
    }

    pub fn standby(&self, request: &mut Request) -> io::Result<()> {
        if self.flips.pending.is_some() || self.direct_mode().is_some() || !self.signal().settled {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.modeset.standby(request);
        Ok(())
    }

    pub fn suspended(&mut self) {
        self.signal.suspended();
        self.vrr.request(false, false);
    }

    pub fn verify_standby(&mut self, request: &Request) -> io::Result<()> {
        let actual = self.card.get_properties(self.route().crtc);
        let readback = match actual {
            Ok(actual) => {
                let (properties, values) = actual.as_props_and_values();
                self.modeset.controller(request, properties, values)
            }
            Err(error) => Readback::single(Err(error)),
        };
        standby_result(&mut self.vrr, readback)
    }

    pub fn rollback(&self) -> Option<Rollback> {
        Rollback::for_output(&self.signal, &self.vrr, self.timing_fallback, || {
            (self.mode, self.link.timings.custom(self.mode))
        })
    }

    pub fn output(&self, nodes: &Nodes) -> Output {
        let (width, height) = self.mode.size();
        Output {
            id: self.id(),
            driver: self.link.driver.clone(),
            primary: nodes.primary(),
            syncobj_timeline: nodes.timeline,
            connector: self.link.connector.to_string(),
            edid: self.link.edid.clone(),
            width: width.into(),
            height: height.into(),
            refresh_mhz: refresh(self.mode),
            timing_fallback: self.timing_fallback,
        }
    }

    pub fn configure_signal(
        &mut self,
        policy: SignalPolicy,
        white: u16,
        renderer_pq: bool,
    ) -> io::Result<SignalState> {
        if self.flips.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.signal.configure(
            policy,
            white,
            renderer_pq,
            self.link.edid.as_deref(),
            self.modeset.hdr(),
        )
    }

    pub fn request_signal(
        &mut self,
        policy: SignalPolicy,
        white: u16,
        renderer_pq: bool,
    ) -> Option<SignalState> {
        self.signal.request(
            policy,
            white,
            renderer_pq,
            self.link.edid.as_deref(),
            self.modeset.hdr(),
            self.flips.can_switch(&self.vrr),
        )
    }

    pub fn signal(&self) -> SignalState {
        let mut state = self.signal.snapshot();
        state.settled &= !self.lost && !self.vrr.retiring();
        state
    }

    pub fn vrr(&self) -> VrrState {
        self.vrr.snapshot()
    }

    pub fn request_vrr(&mut self, enable: bool) -> bool {
        let ready = self.flips.pending.is_none() && self.signal().settled;
        self.vrr.request(enable, ready)
    }

    pub fn reject_hdr(&mut self) -> io::Result<SignalState> {
        if self.flips.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if self.signal.accepts(Encoding::Pq) {
            self.signal.reject(SignalFailure::Renderer, None);
        }
        Ok(self.signal())
    }

    pub fn present(
        &mut self,
        id: OutputId,
        frame: u64,
        encoding: Encoding,
        next_cookie: &mut u64,
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<FrameRefresh>,
    ) -> Result<bool, PresentError> {
        if self.vrr.retiring() || !self.signal.accepts(encoding) {
            return Ok(false);
        }
        let result = self.flips.submit(id, frame, |back| {
            let surface = self.buffers.back(back, encoding, |format| {
                let (width, height) = self.mode.size();
                Surface::new(self.card.clone(), (width.into(), height.into()), format)
                    .map_err(PresentError::Device)
            })?;
            let refresh = surface.draw(draw)?;
            let cookie = next_cookie
                .checked_add(1)
                .expect("DRM flip cookie exhausted");
            commit(
                &self.card,
                &mut self.modeset,
                &self.signal,
                &mut self.vrr,
                Image::ready(surface.fb),
                refresh,
                cookie,
            )?;
            *next_cookie = cookie;
            Ok(cookie)
        });
        let trial =
            self.signal.snapshot().presented.is_none() && self.link.timings.custom(self.mode);
        submitted(&mut self.signal, result, trial, |error| {
            self.card.lost(error)
        })
    }

    pub fn complete(&mut self, cookie: u64, flip: PageFlipEvent) -> io::Result<Option<Event>> {
        let mut revoked = None;
        let event = self
            .flips
            .verified(&mut self.signal, &mut self.vrr, cookie, flip, |check| {
                let result = self.modeset.verify(&self.card, check);
                if let Err(error) = &result.status {
                    self.lost = self.card.lost(error);
                    if !self.lost && denied(error) {
                        revoked = Some(rustix::io::Errno::ACCESS);
                    }
                }
                result
            });
        if let Some(error) = revoked {
            return Err(error.into());
        }
        if event.is_some() && self.signal.snapshot().presented == Some(Encoding::Sdr) {
            self.buffers.hdr = None;
        }
        Ok(event)
    }
}

fn commit(
    card: &Card,
    modeset: &mut Modeset,
    signal: &Signal,
    vrr: &mut Vrr,
    image: Image<'_>,
    refresh: FrameRefresh,
    cookie: u64,
) -> Result<(), PresentError> {
    if signal.transition() {
        return modeset
            .transition(card, image, cookie, signal.peak())
            .map_err(|(failure, error)| PresentError::Rejected(failure, error));
    }
    vrr.flip(
        signal.snapshot().settled,
        refresh,
        |change| {
            modeset.flip(image, cookie, change, |arrays, flags, key| {
                arrays.submit(card, flags, key)
            })
        },
        |error| card.lost(error),
    )
}

pub(super) fn denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

fn submitted(
    signal: &mut Signal,
    result: Result<bool, PresentError>,
    trial: bool,
    lost: impl FnOnce(&io::Error) -> bool,
) -> Result<bool, PresentError> {
    let (failure, error) = match result {
        Err(PresentError::Rejected(failure, error)) => (failure, error),
        Err(PresentError::Device(error)) => (SignalFailure::Allocation, error),
        other => return other,
    };
    if lost(&error) {
        return Err(PresentError::Device(error));
    }
    // Losing DRM master invalidates the entire lease. It says nothing
    // about a trial mode or the connector's ability to display PQ.
    if matches!(failure, SignalFailure::Test | SignalFailure::Commit) {
        if denied(&error) {
            return Err(PresentError::Denied);
        }
        if error.kind() == io::ErrorKind::ResourceBusy {
            return Ok(false);
        }
    }
    if !trial && signal.accepts(Encoding::Sdr) && !signal.transition() {
        return Err(PresentError::Device(error));
    }
    signal.reject(failure, error.raw_os_error());
    Ok(false)
}

impl Drop for Scanout {
    fn drop(&mut self) {
        // A blocking disable orders retirement after any in-flight flip.
        // Giving up master or closing the file is not the same guarantee.
        let card = &self.card;
        // Unregister can unlink the device before the driver stops its
        // CRTCs. Only a confirmed disable or replacement permits reuse.
        let disabled = !card.revoked() && {
            let result = self.modeset.disable(card);
            if result.as_ref().is_err_and(denied) {
                card.revoke();
            }
            result.is_ok()
        };
        card.retired
            .retire(&card.node, self.modeset.route, &mut self.flips, disabled);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use drm::control::connector::Interface;
    use drm::control::from_u32;

    use super::*;

    #[test]
    fn scanout_requires_complete_pitched_rows_within_a_mappable_allocation() {
        let mut buffer = drm_mode_create_dumb {
            width: 13,
            height: 2,
            pitch: 64,
            size: 4096,
            ..Default::default()
        };
        assert_eq!(mapping_len(&buffer).unwrap(), 4096);
        for (pitch, size) in [(48, 4096), (64, 127), (64, u64::MAX)] {
            buffer.pitch = pitch;
            buffer.size = size;
            assert_eq!(
                mapping_len(&buffer).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn a_reused_crtc_cannot_consume_a_retired_cookie_or_another_heads_frame() {
        let queue = |crtc| Flips {
            id: OutputId::next(),
            crtc: from_u32(crtc).unwrap(),
            counter: Counter::new("vkms", Interface::Virtual),
            front: 0,
            imported: None,
            pending: None,
        };
        let mut retired = queue(1);
        let mut peer = queue(2);
        let mut replacement = queue(1);
        for (head, cookie) in [(&mut retired, 11), (&mut peer, 12), (&mut replacement, 13)] {
            assert!(head.submit(head.id, 17, |_| Ok(cookie)).unwrap());
        }
        let flip = |crtc| PageFlipEvent {
            crtc,
            frame: 123,
            duration: Duration::from_secs(3),
        };
        assert_eq!(replacement.complete(11, flip(retired.crtc)), None);
        assert_eq!(replacement.complete(12, flip(peer.crtc)), None);
        assert_eq!(peer.complete(12, flip(retired.crtc)), None);
        assert!(
            matches!(peer.complete(12, flip(peer.crtc)), Some(Event::Flipped { id, .. }) if id == peer.id)
        );
        assert!(
            matches!(replacement.complete(13, flip(replacement.crtc)), Some(Event::Flipped { id, .. }) if id == replacement.id)
        );
    }

    #[test]
    fn failed_or_busy_submissions_never_overwrite_scanout_or_report_presentation() {
        let id = OutputId::next();
        let crtc = from_u32(4).unwrap();
        let flip = |crtc, frame| PageFlipEvent {
            crtc,
            frame,
            duration: Duration::from_micros(345_678),
        };
        let mut flips = Flips {
            id,
            crtc,
            counter: Counter::new("vkms", Interface::Virtual),
            front: 0,
            imported: None,
            pending: None,
        };
        let error = flips.submit(id, 11, |_| {
            Err(PresentError::Device(io::ErrorKind::OutOfMemory.into()))
        });
        assert!(
            matches!(error, Err(PresentError::Device(e)) if e.kind() == io::ErrorKind::OutOfMemory)
        );
        assert_eq!(flips.complete(1, flip(crtc, u32::MAX)), None);
        let mut writes = Vec::new();
        let mut draw = |slot| {
            writes.push(slot);
            Ok(writes.len() as u64)
        };
        assert!(flips.submit(id, 12, &mut draw).unwrap());
        assert!(!flips.submit(id, 13, &mut draw).unwrap());
        assert_eq!(
            flips.complete(1, flip(from_u32(7).unwrap(), u32::MAX)),
            None
        );
        assert_eq!(flips.complete(9, flip(crtc, u32::MAX)), None);
        let Some(Event::Flipped {
            id: output,
            frame,
            stamp,
        }) = flips.complete(1, flip(crtc, 19))
        else {
            panic!("missing page-flip completion");
        };
        assert_eq!((output, frame), (id, 12));
        assert_eq!(stamp.sequence, 19);
        assert_eq!(stamp.time, Duration::from_micros(345_678));
        assert_eq!(flips.complete(1, flip(crtc, u32::MAX)), None);
        let stale = flips.submit(OutputId::next(), 14, &mut draw);
        assert!(
            matches!(stale, Err(PresentError::Device(e)) if e.kind() == io::ErrorKind::NotFound)
        );
        assert!(flips.submit(id, 15, draw).unwrap());
        assert_eq!(writes, [1, 0]);
        assert_eq!(flips.complete(1, flip(crtc, 20)), None);
        assert!(matches!(
            flips.complete(2, flip(crtc, 22)),
            Some(Event::Flipped { frame: 15, .. })
        ));
    }
}
