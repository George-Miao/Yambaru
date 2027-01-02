//! The frame queue retains the GPU write. KMS independently retains the
//! front and pending framebuffer until a replacement flip or retirement.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::time::Duration;

use smithay::utils::Transform;
use yambaru_kms::{Admission, Display, Encoding, OutputId, ScanoutBuffer};
use yambaru_render::{Format, Frame, Layout, Renderer, Scanout, Target};

use super::{FrameCost, Native, Route, Screen, State, Submission, rate};

struct Slot {
    buffer: ScanoutBuffer,
    image: Scanout,
}

#[derive(Default)]
pub(super) struct Pool {
    encoding: Option<Encoding>,
    slots: Vec<Slot>,
    disabled: bool,
}

impl Pool {
    fn disable(&mut self) {
        self.disabled = true;
        self.slots.clear();
    }

    fn acquire(
        &mut self,
        display: &mut Display,
        output: OutputId,
        encoding: Encoding,
        renderer: &Renderer,
    ) -> io::Result<Option<Scanout>> {
        if self.encoding != Some(encoding) {
            self.slots.clear();
            self.encoding = Some(encoding);
            self.disabled = false;
        }
        if self.disabled {
            return Ok(None);
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.buffer.available() && s.image.available())
        {
            return Ok(Some(slot.image.clone()));
        }
        // Front, accepted flip, render in progress. A cancelled GPU flight
        // can temporarily pin a slot; use the normal resolve rather than grow.
        if self.slots.len() == 3 {
            return Ok(None);
        }
        let Some(buffer) = display.allocate_scanout(output, encoding)? else {
            if !display.submissions_blocked() {
                self.disable();
            }
            return Ok(None);
        };
        let layout = Layout {
            size: buffer.size(),
            format: match buffer.encoding() {
                Encoding::Sdr => Format::Xrgb8888,
                Encoding::Pq => Format::Xrgb2101010,
            },
            offset: buffer.offset(),
            stride: buffer.stride(),
        };
        // SAFETY: connect_renderer verified this primary on the chosen GPU.
        // KMS allocated a private single-plane LINEAR BO, never a client FD.
        // Only this pool issues writes, and both readers above must be idle.
        let image = match unsafe { renderer.import_scanout(layout, buffer.as_fd()) } {
            Ok(image) => image,
            Err(error) if error.is_device_lost() => return Err(io::Error::other(error)),
            Err(_) => {
                self.disable();
                return Ok(None);
            }
        };
        self.slots.push(Slot {
            buffer,
            image: image.clone(),
        });
        Ok(Some(image))
    }
}

impl Native {
    pub(in crate::session) fn scanout(
        &mut self,
        head: usize,
        renderer: &Renderer,
    ) -> io::Result<Option<Scanout>> {
        if !matches!(
            self.route,
            Route::Display
                | Route::Preferred {
                    cross_device: false,
                    ..
                }
        ) {
            return Ok(None);
        }
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() as usize == head)
            .ok_or(io::ErrorKind::NotFound)?;
        // Rotation still happens in the CPU copy. Settle a new modeset on
        // the fallback pair before admitting shared buffers for that signal.
        if !screen.ready_for_input() || screen.head.current_transform() != Transform::Normal {
            return Ok(None);
        }
        screen.pool.acquire(
            &mut self.display,
            screen.mode.id,
            screen.signal.target,
            renderer,
        )
    }

    // A producer wake may arrive on either side of the matching flip. Never
    // charge a late timestamp to a newer receipt or a replacement screen.
    pub(in crate::session) fn scanout_time(&mut self, target: Target, duration: Duration) {
        let Some(screen) = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() == target.output)
        else {
            return;
        };
        rate::complete(
            &screen.head,
            &mut screen.pending_cost,
            screen.receipt.frame(),
            target.frame,
            duration,
        );
    }

    pub(in crate::session) fn disable_scanout_buffers(&mut self, head: usize) {
        if let Some(screen) = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() as usize == head)
        {
            screen.pool.disable();
        }
    }
}

impl Screen {
    pub(super) fn present_scanout(
        &mut self,
        display: &mut Display,
        state: &State,
        frame: &Frame,
        out: &Scanout,
        fence: Option<BorrowedFd<'_>>,
    ) -> io::Result<Submission> {
        // Neither old dumb slot is the previous scanout image anymore.
        self.damage = None;
        let id = self.mode.id;
        let number = frame.target.frame;
        if let Some(slot) = self.pool.slots.iter().find(|s| s.image.same(out)) {
            match display.present_buffer(
                id,
                number,
                &slot.buffer,
                fence,
                self.frame_refresh(state),
            )? {
                Admission::Accepted => {
                    let at = crate::session::render::clock::now();
                    let cost = if fence.is_some() {
                        FrameCost::scanout(None)
                    } else {
                        FrameCost::measured(frame, None)
                    };
                    self.pending_cost = Some((number, cost));
                    return Ok(Submission::Accepted(at));
                }
                Admission::Busy => return Ok(Submission::Busy),
                Admission::Rejected => {}
            }
        }
        // This frame has no host copy. Discard its receipt and recompose
        // instead of resubmitting an unsupported plane or downgrading HDR.
        self.pool.disable();
        self.signal = display.signal(id)?;
        Ok(Submission::Repaint(self.destination()?))
    }
}
