use std::io;
use std::os::fd::AsFd;
use std::rc::Rc;

use drm::buffer::{Buffer, DrmFourcc};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{Device, Mode, PageFlipEvent, crtc, framebuffer, from_u32};

use crate::atomic::Request;
use crate::card::{Card, Link, Nodes};
use crate::modeset::{Modeset, Route};
use crate::signal::Signal;
use crate::stamp::Counter;
use crate::timing::refresh;
use crate::{
    Encoding, Event, Output, OutputId, SignalFailure, SignalPolicy, SignalState, TimingFallback,
};

#[cfg(test)]
mod transaction;

// A renderer can report the same errno as a disappearing DRM device. Only
// failures at the device boundary should invalidate the output generation.
#[derive(Debug)]
pub(super) enum PresentError {
    Denied,
    Device(io::Error),
    Draw(io::Error),
    Rejected(SignalFailure, io::Error),
}

struct Surface {
    card: Rc<Card>,
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
}

impl Surface {
    fn new(card: Rc<Card>, size: (u32, u32), format: DrmFourcc) -> io::Result<Self> {
        let buffer = card.create_dumb_buffer(size, format, 32)?;
        // Legacy ADDFB can choose a different channel order. Bind the exact
        // one-plane fourcc used by the renderer and primary plane instead.
        let fb = match drm_ffi::mode::add_fb2(
            card.as_fd(),
            size.0,
            size.1,
            format as u32,
            &[buffer.handle().into(), 0, 0, 0],
            &[buffer.pitch(), 0, 0, 0],
            &[0; 4],
            &[0; 4],
            0,
        ) {
            Ok(fb) => from_u32(fb.fb_id).expect("DRM returned a zero framebuffer ID"),
            Err(e) => {
                let _ = card.destroy_dumb_buffer(buffer);
                return Err(e);
            }
        };
        Ok(Self { card, buffer, fb })
    }

    fn draw(
        &mut self,
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<()>,
    ) -> Result<(), PresentError> {
        let (width, height) = self.buffer.size();
        let stride = self.buffer.pitch() as usize;
        let mut map = self
            .card
            .map_dumb_buffer(&mut self.buffer)
            .map_err(PresentError::Device)?;
        let pixels = map
            .get_mut(..stride * height as usize)
            .ok_or_else(|| PresentError::Device(io::ErrorKind::InvalidData.into()))?;
        draw(pixels, width as i32, height as i32, stride).map_err(PresentError::Draw)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let _ = self.card.destroy_framebuffer(self.fb);
        let _ = self.card.destroy_dumb_buffer(self.buffer);
    }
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

// Frame numbers belong to the caller and can repeat, even on the same
// CRTC. Only the card-wide submission cookie identifies a kernel request.
struct Pending {
    frame: u64,
    cookie: u64,
}
struct Flips {
    id: OutputId,
    crtc: crtc::Handle,
    front: usize,
    pending: Option<Pending>,
    counter: Counter,
}

impl Flips {
    fn submit(
        &mut self,
        id: OutputId,
        frame: u64,
        submit: impl FnOnce(usize) -> Result<u64, PresentError>,
    ) -> Result<bool, PresentError> {
        if id != self.id {
            return Err(PresentError::Device(io::ErrorKind::NotFound.into()));
        }
        if self.pending.is_some() {
            return Ok(false);
        }
        let cookie = submit(1 - self.front)?;
        self.pending = Some(Pending { frame, cookie });
        Ok(true)
    }

    fn verified(
        &mut self,
        signal: &mut Signal,
        cookie: u64,
        flip: PageFlipEvent,
        readback: impl FnOnce(Option<u16>) -> io::Result<()>,
    ) -> Option<Event> {
        let event = self.complete(cookie, flip)?;
        let peak = signal.peak();
        if signal.flipped(|| readback(peak)) {
            return Some(event);
        }
        let Event::Flipped { id, frame, .. } = event else {
            unreachable!()
        };
        Some(Event::Discarded { id, frame })
    }

    fn complete(&mut self, cookie: u64, flip: PageFlipEvent) -> Option<Event> {
        if flip.crtc != self.crtc || self.pending.as_ref()?.cookie != cookie {
            return None;
        }
        let frame = self.pending.take()?.frame;
        self.front = 1 - self.front;
        Some(Event::Flipped {
            id: self.id,
            frame,
            stamp: self.counter.stamp(flip.frame, flip.duration),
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
    flips: Flips,
    card: Rc<Card>,
    pub link: Link,
}

pub(super) struct Rollback {
    signal: Signal,
    timing: Option<TimingFallback>,
}

impl Scanout {
    pub fn start(
        card: Rc<Card>,
        link: Link,
        routes: &[Route],
        rollback: Option<Rollback>,
    ) -> io::Result<Self> {
        let ((modeset, front, back), mode, timing_fallback) =
            link.timings.start(rollback.is_some(), |mode| {
                let (width, height) = mode.size();
                let size = (u32::from(width), u32::from(height));
                let mut front = Surface::new(card.clone(), size, DrmFourcc::Xrgb8888)?;
                let back = Surface::new(card.clone(), size, DrmFourcc::Xrgb8888)?;
                card.map_dumb_buffer(&mut front.buffer)?.fill(0);
                let mut error = io::Error::from(io::ErrorKind::Unsupported);
                for &route in routes {
                    match Modeset::enable(&card, route, &link, mode, front.fb) {
                        Ok(modeset) => return Ok((modeset, front, back)),
                        Err(e) if card.lost(&e) => return Err(e),
                        Err(e) => error = e,
                    }
                }
                Err(error)
            })?;
        let flips = Flips {
            id: OutputId::next(),
            crtc: modeset.route.crtc,
            counter: Counter::new(&link.driver, link.connector.interface()),
            front: 0,
            pending: None,
        };
        Ok(Self {
            lost: false,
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
        if self.flips.pending.is_some() || !self.signal().settled {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.modeset.standby(request);
        Ok(())
    }

    pub fn suspended(&mut self) {
        self.signal.suspended();
    }

    pub fn rollback(&self) -> Option<Rollback> {
        let signal = self
            .signal
            .rollback(|| self.link.timings.custom(self.mode))?;
        Some(Rollback {
            signal,
            timing: self.timing_fallback,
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

    pub fn signal(&self) -> SignalState {
        let mut state = self.signal.snapshot();
        state.settled &= !self.lost;
        state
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
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<()>,
    ) -> Result<bool, PresentError> {
        if !self.signal.accepts(encoding) {
            return Ok(false);
        }
        let result = self.flips.submit(id, frame, |back| {
            let surface = self.buffers.back(back, encoding, |format| {
                let (width, height) = self.mode.size();
                Surface::new(self.card.clone(), (width.into(), height.into()), format)
                    .map_err(PresentError::Device)
            })?;
            surface.draw(draw)?;
            let cookie = next_cookie
                .checked_add(1)
                .expect("DRM flip cookie exhausted");
            if self.signal.transition() {
                self.modeset
                    .transition(&self.card, surface.fb, cookie, self.signal.peak())
                    .map_err(|(failure, error)| PresentError::Rejected(failure, error))?;
            } else {
                self.modeset
                    .flip(&self.card, surface.fb, cookie)
                    .map_err(|e| PresentError::Rejected(SignalFailure::Commit, e))?;
            }
            *next_cookie = cookie;
            Ok(cookie)
        });
        let trial =
            self.signal.snapshot().presented.is_none() && self.link.timings.custom(self.mode);
        submitted(&mut self.signal, result, trial, |error| {
            self.card.lost(error)
        })
    }

    pub fn complete(&mut self, cookie: u64, flip: PageFlipEvent) -> Option<Event> {
        let event = self
            .flips
            .verified(&mut self.signal, cookie, flip, |peak| {
                self.modeset.verify(&self.card, peak)
            })?;
        if self.signal.snapshot().presented == Some(Encoding::Sdr) {
            self.buffers.hdr = None;
        }
        Some(event)
    }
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
    if matches!(failure, SignalFailure::Test | SignalFailure::Commit)
        && error.raw_os_error() == Some(rustix::io::Errno::ACCESS.raw_os_error())
    {
        return Err(PresentError::Denied);
    }
    if !trial && signal.accepts(Encoding::Sdr) && !signal.transition() {
        return Err(PresentError::Device(error));
    }
    signal.reject(failure, error.raw_os_error());
    Ok(false)
}

impl Drop for Scanout {
    fn drop(&mut self) {
        // A synchronous disable orders retirement after any in-flight flip.
        // If the fd has already been revoked, the kernel retains active FB
        // references until replacement; neither buffer is ever written again.
        if !matches!(self.card.detached(), Ok(true)) {
            let _ = self.modeset.disable(&self.card);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use drm::control::connector::Interface;
    use drm::control::from_u32;

    use super::*;

    #[test]
    fn a_reused_crtc_cannot_consume_a_retired_cookie_or_another_heads_frame() {
        let queue = |crtc| Flips {
            id: OutputId::next(),
            crtc: from_u32(crtc).unwrap(),
            counter: Counter::new("vkms", Interface::Virtual),
            front: 0,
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
