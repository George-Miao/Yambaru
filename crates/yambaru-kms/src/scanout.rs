use std::io;
use std::rc::Rc;

use drm::buffer::{Buffer, DrmFourcc};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{Device, PageFlipEvent, crtc, framebuffer};

use crate::card::{Card, Link, Nodes, refresh};
use crate::modeset::{Modeset, Route};
use crate::stamp::Counter;
use crate::{Event, Output, OutputId};

// A renderer can report the same errno as a disappearing DRM device. Only
// failures at the device boundary should invalidate the output generation.
#[derive(Debug)]
pub(super) enum PresentError {
    Device(io::Error),
    Draw(io::Error),
}

struct Surface {
    card: Rc<Card>,
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
}

impl Surface {
    fn new(card: Rc<Card>, size: (u32, u32)) -> io::Result<Self> {
        let buffer = card.create_dumb_buffer(size, DrmFourcc::Xrgb8888, 32)?;
        let fb = match card.add_framebuffer(&buffer, 24, 32) {
            Ok(fb) => fb,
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
    surfaces: [Surface; 2],
    flips: Flips,
    card: Rc<Card>,
    pub link: Link,
}

impl Scanout {
    pub fn start(card: Rc<Card>, link: Link, routes: &[Route]) -> io::Result<Self> {
        let (width, height) = link.mode.size();
        let size = (u32::from(width), u32::from(height));
        let mut front = Surface::new(card.clone(), size)?;
        let back = Surface::new(card.clone(), size)?;
        card.map_dumb_buffer(&mut front.buffer)?.fill(0);
        let mut modeset = Err(io::Error::from(io::ErrorKind::Unsupported));
        for &route in routes {
            modeset = Modeset::enable(&card, route, &link, front.fb);
            if modeset.is_ok() {
                break;
            }
        }
        let modeset = modeset?;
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
            surfaces: [front, back],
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

    pub fn output(&self, nodes: &Nodes) -> Output {
        let (width, height) = self.link.mode.size();
        Output {
            id: self.id(),
            driver: self.link.driver.clone(),
            primary: nodes.primary(),
            syncobj_timeline: nodes.timeline,
            connector: self.link.connector.to_string(),
            edid: self.link.edid.clone(),
            width: width.into(),
            height: height.into(),
            refresh_mhz: refresh(self.link.mode),
        }
    }

    pub fn present(
        &mut self,
        id: OutputId,
        frame: u64,
        next_cookie: &mut u64,
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<()>,
    ) -> Result<bool, PresentError> {
        self.flips.submit(id, frame, |back| {
            let surface = &mut self.surfaces[back];
            surface.draw(draw)?;
            let cookie = next_cookie
                .checked_add(1)
                .expect("DRM flip cookie exhausted");
            self.modeset
                .flip(&self.card, surface.fb, cookie)
                .map_err(PresentError::Device)?;
            *next_cookie = cookie;
            Ok(cookie)
        })
    }

    pub fn complete(&mut self, cookie: u64, flip: PageFlipEvent) -> Option<Event> {
        self.flips.complete(cookie, flip)
    }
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

    use drm::control::{connector::Interface, from_u32};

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
