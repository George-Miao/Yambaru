//! One independent resolve per sink. A source may advance while the GPU is
//! working, but only the receipt actually sampled can identify the copy.

use std::io;

use yambaru_color::Kind;

use super::export::Job;
use super::plan::{Evidence, Pass};
use super::{Destination, DisplayCalibration, Error, Head, Output, Pipeline, State, Texture};
use crate::session::mirror::Proof;

pub(in crate::session) enum Mirror<'a> {
    Pending,
    Blank,

    // Black out the rejected sample, then retry the newer source receipt.
    Stale,

    Image {
        source_frame: u64,
        frame: &'a yambaru_render::Frame,
        size: [u32; 2],
        pixels: &'a [u8],
    },
}

pub(super) struct Transfer {
    pub(super) job: Job,
    sink: usize,
    epoch: u64,
    destination: Destination,
    calibration: Option<DisplayCalibration>,
    sample: Option<(u64, Evidence)>,
}

impl Transfer {
    fn advance(
        &mut self,
        head: &Head,
        state: &mut State,
        cursor: &Texture,
        source_frame: u64,
        waiting: bool,
    ) -> io::Result<bool> {
        let ready = self.job.dispatch(head.refresh, false, |target, deadline| {
            // Leave a free slot for a CLI or portal request even between
            // its retries. A submitted mirror fence still drains normally.
            if waiting {
                return Err(Error::Busy);
            }
            let pass = Pass {
                target,
                deadline,
                destination: self.destination,
                calibration: self.calibration.as_ref(),
                cursor,
            };
            let (frame, evidence) = head.capture_mirror(state, pass)?;
            self.sample = Some((source_frame, evidence));
            Ok(frame)
        })?;
        Ok(ready.is_some())
    }
}

impl Pipeline {
    pub(in crate::session) fn cancel_mirror(&mut self, sink: usize) {
        if let Some(index) = self.mirrors.iter().position(|m| m.sink == sink) {
            self.drop_mirror(index);
        }
    }

    pub(super) fn revoke_mirrors(&mut self, source: Option<usize>) {
        for index in (0..self.mirrors.len()).rev() {
            if source.is_none_or(|id| self.mirrors[index].job.source == id) {
                self.drop_mirror(index);
            }
        }
    }

    fn drop_mirror(&mut self, index: usize) {
        let transfer = self.mirrors.swap_remove(index);
        self.disconnect(transfer.job.queue);
    }

    pub(in crate::session) fn mirror(
        &mut self,
        state: &mut State,
        sink: usize,
        output: &Output,
        source: (usize, u64),
        destination: Destination,
        proof: &mut Proof,
    ) -> io::Result<Mirror<'_>> {
        let (source, source_frame) = source;
        if state.locked() || state.mirrors.source(sink) != Some(source) {
            self.cancel_mirror(sink);
            return Ok(Mirror::Blank);
        }
        let epoch = state.mirrors.permission(sink);
        let Some(head) = self.heads.iter().position(|head| {
            head.id == source && !head.stopped && head.mirror_ready(epoch, source_frame)
        }) else {
            self.cancel_mirror(sink);
            return Ok(Mirror::Blank);
        };

        let calibration = if destination.kind() == Kind::Sdr {
            self.profiles.get(output)
        } else {
            None
        };
        let prior = self.mirrors.iter().position(|m| m.sink == sink);
        let index = if let Some(index) = prior.filter(|&i| {
            let transfer = &self.mirrors[i];
            transfer.job.source == source
                && transfer.epoch == epoch
                && transfer.destination == destination
                && transfer
                    .calibration
                    .as_ref()
                    .map(DisplayCalibration::profile)
                    == calibration.map(DisplayCalibration::profile)
        }) {
            index
        } else {
            let calibration = calibration.cloned();
            if let Some(index) = prior {
                self.drop_mirror(index);
            }
            let job = self.job(source, Some(sink))?;
            self.mirrors.push(Transfer {
                job,
                sink,
                epoch,
                destination,
                calibration,
                sample: None,
            });
            self.mirrors.len() - 1
        };
        let waiting = self.capture.waiting_for_slot()
            || self
                .feed
                .as_ref()
                .is_some_and(|feed| feed.job.waiting_for_slot());
        let head = &self.heads[head];
        let result = self.mirrors[index].advance(head, state, &self.cursor, source_frame, waiting);
        if matches!(result, Ok(false)) {
            return Ok(Mirror::Pending);
        }
        let retired = state.buffers.renderer().retire().map_err(io::Error::other);
        if let Err(error) = result.and(retired) {
            self.drop_mirror(index);
            return Err(error);
        }
        let transfer = &self.mirrors[index];
        let (sampled, evidence) = transfer.sample.as_ref().expect("submitted mirror");
        let sampled = *sampled;
        if transfer.job.queue.submitted().unwrap().generation != head.generation
            || !evidence.mirror_current(head, state, sink)
        {
            self.drop_mirror(index);
            return Ok(if sampled == source_frame {
                Mirror::Blank
            } else {
                Mirror::Stale
            });
        }

        // Only a checked, completed slot can be lent to the KMS copy.
        let frame = self.mirrors[index].job.queue.submitted_frame().unwrap();
        let pixels = match destination.kind() {
            Kind::Sdr => frame.xrgb8888(),
            Kind::Hdr10 => frame.xrgb2101010(),
            Kind::Capture => unreachable!("mirror requires a display target"),
        }
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("missing completed mirror resolve"))?;
        evidence.record_mirror(head, proof);
        Ok(Mirror::Image {
            source_frame: sampled,
            frame,
            size: frame.size(),
            pixels,
        })
    }
}
