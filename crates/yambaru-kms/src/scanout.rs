use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;
use std::task::{Context, Poll};

use compio::runtime::fd::PollFd;
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{Device, Event as DrmEvent, PageFlipEvent, ResourceHandles, crtc, framebuffer};

use crate::card::{Card, Link, Nodes, refresh};
use crate::modeset::Modeset;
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

// Each output generation has a fresh DRM open file description. Late flips
// from a previous generation can only reach its retired fd, never this queue.
struct Flips {
    id: OutputId,
    crtc: crtc::Handle,
    front: usize,
    pending: Option<u64>,
    counter: Counter,
}

impl Flips {
    fn submit(
        &mut self,
        id: OutputId,
        frame: u64,
        submit: impl FnOnce(usize) -> Result<(), PresentError>,
    ) -> Result<bool, PresentError> {
        if id != self.id {
            return Err(PresentError::Device(io::ErrorKind::NotFound.into()));
        }
        if self.pending.is_some() {
            return Ok(false);
        }
        submit(1 - self.front)?;
        self.pending = Some(frame);
        Ok(true)
    }

    fn complete(&mut self, flip: PageFlipEvent) -> Option<Event> {
        if flip.crtc != self.crtc {
            return None;
        }
        let frame = self.pending.take()?;
        self.front = 1 - self.front;
        Some(Event::Flipped {
            id: self.id,
            frame,
            stamp: self.counter.stamp(flip.frame, flip.duration),
        })
    }
}

pub(super) struct Scanout {
    watch: PollFd<OwnedFd>,
    modeset: Modeset,
    surfaces: [Surface; 2],
    flips: Flips,
    nodes: Nodes,
    pub card: Rc<Card>,
    pub link: Link,
}

impl Scanout {
    pub fn start(card: Rc<Card>, resources: &ResourceHandles, link: Link) -> io::Result<Self> {
        let watch = PollFd::new(card.as_fd().try_clone_to_owned()?)?;
        let nodes = Nodes::query(&card)?;
        let (width, height) = link.mode.size();
        let size = (u32::from(width), u32::from(height));
        let mut front = Surface::new(card.clone(), size)?;
        let back = Surface::new(card.clone(), size)?;
        card.map_dumb_buffer(&mut front.buffer)?.fill(0);
        let modeset = Modeset::enable(&card, resources, &link, front.fb)?;
        let flips = Flips {
            id: OutputId::next(),
            crtc: modeset.crtc,
            counter: Counter::new(&link.driver, link.connector.interface()),
            front: 0,
            pending: None,
        };
        Ok(Self {
            watch,
            modeset,
            surfaces: [front, back],
            flips,
            nodes,
            card,
            link,
        })
    }

    pub fn id(&self) -> OutputId {
        self.flips.id
    }

    pub fn open_render(&self) -> io::Result<Option<OwnedFd>> {
        self.nodes.open_render(&self.card)
    }

    pub fn output(&self) -> Output {
        let (width, height) = self.link.mode.size();
        Output {
            id: self.id(),
            driver: self.link.driver.clone(),
            primary: self.nodes.primary(),
            syncobj_timeline: self.nodes.timeline,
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
        draw: impl FnOnce(&mut [u8], i32, i32, usize) -> io::Result<()>,
    ) -> Result<bool, PresentError> {
        self.flips.submit(id, frame, |back| {
            let surface = &mut self.surfaces[back];
            surface.draw(draw)?;
            self.modeset
                .flip(&self.card, surface.fb)
                .map_err(PresentError::Device)
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.flips.pending.is_none() {
            return Poll::Pending;
        }
        self.watch.poll_read_ready(cx)
    }

    pub fn dispatch(&mut self, events: &mut Vec<Event>) -> io::Result<()> {
        if self.flips.pending.is_none() {
            return Ok(());
        }
        let batch = match self.card.receive_events() {
            Ok(batch) => batch,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e),
        };
        for event in batch {
            if let DrmEvent::PageFlip(flip) = event
                && let Some(event) = self.flips.complete(flip)
            {
                events.push(event);
            }
        }
        Ok(())
    }
}

impl Drop for Scanout {
    fn drop(&mut self) {
        // A synchronous disable orders retirement after any in-flight flip.
        // If the fd has already been revoked, the kernel retains active FB
        // references until replacement; neither buffer is ever written again.
        let _ = self.modeset.disable(&self.card);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use drm::control::{connector::Interface, from_u32};

    use super::*;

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
        assert_eq!(flips.complete(flip(crtc, u32::MAX)), None);
        let mut writes = Vec::new();
        let mut draw = |slot| {
            writes.push(slot);
            Ok(())
        };
        assert!(flips.submit(id, 12, &mut draw).unwrap());
        assert!(!flips.submit(id, 13, &mut draw).unwrap());
        assert_eq!(flips.complete(flip(from_u32(7).unwrap(), u32::MAX)), None);
        let Some(Event::Flipped {
            id: output,
            frame,
            stamp,
        }) = flips.complete(flip(crtc, 19))
        else {
            panic!("missing page-flip completion");
        };
        assert_eq!((output, frame), (id, 12));
        assert_eq!(stamp.sequence, 19);
        assert_eq!(stamp.time, Duration::from_micros(345_678));
        assert_eq!(flips.complete(flip(crtc, u32::MAX)), None);
        let stale = flips.submit(OutputId::next(), 14, &mut draw);
        assert!(
            matches!(stale, Err(PresentError::Device(e)) if e.kind() == io::ErrorKind::NotFound)
        );
        assert!(flips.submit(id, 15, draw).unwrap());
        assert_eq!(writes, [1, 0]);
    }
}
