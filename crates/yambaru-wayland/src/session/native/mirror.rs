//! Submit an independent output from an already confirmed public workspace.
//! Each sink owns at most one resolve and one outstanding KMS flip. A busy
//! sink skips intermediate source frames; it cannot stall the desktop.

use std::io;
use std::time::{Duration, Instant};

use yambaru_kms::{Display, Encoding};

use super::slot::Slot;
use super::{Native, NativeStatus, Pipeline, Screen, State};
use crate::session::mirror::Proof;
use crate::session::{gpu, lock};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    id: usize,
    frame: u64,
    epoch: u64,
}

impl Source {
    fn current(self, latest: Option<Self>) -> bool {
        latest.is_some_and(|other| {
            self.id == other.id && self.epoch == other.epoch && self.frame <= other.frame
        })
    }
}

fn source(state: &State, screens: &[Screen], sink: usize) -> Option<Source> {
    if state.locked() {
        return None;
    }
    let id = state.mirrors.source(sink)?;
    state.workspaces.as_ref()?.capture_page(id)?;
    let screen = screens
        .iter()
        .find(|screen| screen.mode.id.get() as usize == id)?;
    if !screen.ready_for_input() {
        return None;
    }
    Some(Source {
        id,
        frame: screen.receipt.frame()?,
        epoch: state.mirrors.permission(sink),
    })
}

#[derive(Clone, Copy)]
struct Flip {
    frame: u64,
    lock: lock::Frame,
    // A passive workspace or failed privacy check can produce a confirmed
    // black flip for a real source. Do not spin trying that same frame.
    requested: Option<Source>,
    copied: bool,
}

#[derive(Default)]
pub(super) struct Mirror {
    pending: Option<Flip>,
    shown: Option<Flip>,
    retry: Option<Instant>,
    // A rejected latch still replaced the physical front. Clear it before
    // waiting for a new GPU fence, even if a fresh source is already ready.
    must_blank: bool,
}

impl Mirror {
    pub(super) fn idle(&self) -> bool {
        self.pending.is_none()
    }

    pub(super) fn discard(&mut self, state: &mut State, id: usize) {
        state.mirrors.discard(id);
        *self = Self {
            must_blank: true,
            ..Self::default()
        };
    }

    fn next(
        &self,
        state: &State,
        id: usize,
        latest: Option<Source>,
        dirty: bool,
        frame: u64,
    ) -> Option<Flip> {
        let lock = state.lock_frame(id);
        let mut requested = latest;
        if self.must_blank {
            requested = None;
        } else if let Some(shown) = self.shown {
            if shown.copied
                && shown
                    .requested
                    .is_none_or(|s| !s.current(latest) || !state.mirror_current(id, s.id, s.epoch))
            {
                requested = None;
            } else if !dirty && shown.lock == lock && shown.requested == latest {
                return None;
            }
        }
        Some(Flip {
            frame,
            lock,
            requested,
            copied: false,
        })
    }

    pub(super) fn confirm(
        &mut self,
        state: &mut State,
        id: usize,
        frame: u64,
        settled: bool,
    ) -> bool {
        self.shown = None;
        self.must_blank = true;
        state.mirrors.present(id);
        let Some(flip) = self.pending.take().filter(|flip| flip.frame == frame) else {
            return false;
        };
        if flip.lock != state.lock_frame(id)
            || flip.copied
                && flip
                    .requested
                    .is_none_or(|s| !state.mirror_current(id, s.id, s.epoch))
        {
            return false;
        }
        if settled && !flip.copied {
            state.lock_presented(flip.lock, None);
        }
        self.shown = Some(flip);
        self.must_blank = false;
        true
    }
}

impl NativeStatus<'_> {
    pub(super) fn mirrored_frame(&self, screen: &Screen) -> Option<(u64, u64)> {
        let shown = screen.mirror.as_ref()?.shown?;
        if !self.active || !screen.ready() || !shown.copied {
            return None;
        }
        let copied = shown.requested?;
        let sink = screen.mode.id.get() as usize;
        let latest = source(self.state, self.screens, sink);
        (copied.current(latest) && self.state.mirror_current(sink, copied.id, copied.epoch))
            .then_some((copied.id as u64, copied.frame))
    }
}

impl Native {
    pub(super) fn mirror_deadline(&self) -> Option<Instant> {
        if self.paused() {
            return None;
        }
        self.screens
            .iter()
            .filter_map(|s| s.mirror.as_ref()?.retry)
            .min()
    }

    pub(in crate::session) fn paint_mirrors(
        &mut self,
        state: &mut State,
        mut gpu: Option<&mut Pipeline>,
    ) -> io::Result<()> {
        if self.paused() {
            return Ok(());
        }
        for index in 0..self.screens.len() {
            let screen = &self.screens[index];
            let Some(mirror) = &screen.mirror else {
                continue;
            };
            if screen.parked()
                || !mirror.idle()
                || mirror.retry.is_some_and(|retry| retry > Instant::now())
            {
                continue;
            }
            let id = screen.mode.id.get() as usize;
            let latest = source(state, &self.screens, id);
            let Some(next) = mirror.next(state, id, latest, screen.dirty, self.next_frame) else {
                // The source can disappear while a first copy is resolving,
                // leaving an existing black flip valid.
                if latest.is_none()
                    && let Some(gpu) = gpu.as_deref_mut()
                {
                    gpu.cancel_mirror(id);
                }
                continue;
            };
            let mut proof = std::mem::take(state.mirrors.pending(id));
            let accepted = self.screens[index].present_mirror(
                &mut self.display,
                state,
                gpu.as_deref_mut(),
                next,
                &mut proof,
            )?;
            if !accepted {
                proof.clear();
            }
            *state.mirrors.pending(id) = proof;
            if accepted {
                self.next_frame += 1;
            }
        }
        Ok(())
    }
}

impl Screen {
    pub(super) fn request_scanout(&mut self, state: &mut State, gpu: Option<&mut Pipeline>) {
        let id = self.mode.id.get() as usize;
        if let Some(mirror) = &mut self.mirror {
            if let Some(gpu) = gpu {
                gpu.cancel_mirror(id);
            }
            mirror.retry = None;
            self.dirty = !self.parked();
        } else if let Some(gpu) = gpu {
            gpu.request_scanout(state, id);
        } else {
            self.dirty = true;
        }
    }

    fn present_mirror(
        &mut self,
        display: &mut Display,
        state: &mut State,
        mut gpu: Option<&mut Pipeline>,
        mut flip: Flip,
        proof: &mut Proof,
    ) -> io::Result<bool> {
        let id = self.mode.id;
        let sink = id.get() as usize;
        let encoding = self.signal.target;
        self.mirror.as_mut().unwrap().retry = None;
        let mut rendered = None;
        let image = match (flip.requested.as_mut(), gpu.as_deref_mut()) {
            (Some(source), Some(pipeline)) => {
                let target = self.destination()?.expect("live mirror");
                match pipeline.mirror(
                    state,
                    sink,
                    &self.head,
                    (source.id, source.frame),
                    target,
                    proof,
                ) {
                    Ok(gpu::Mirror::Pending) => return Ok(false),
                    Ok(gpu::Mirror::Stale) => {
                        // The rejected job sampled an older source. Black is
                        // not a successful attempt at the new, static frame.
                        flip.requested = None;
                        None
                    }
                    Ok(gpu::Mirror::Blank) => None,
                    Ok(gpu::Mirror::Image {
                        source_frame,
                        frame,
                        size,
                        pixels,
                    }) => {
                        rendered = Some(frame);
                        source.frame = source_frame;
                        Some((size, pixels))
                    }
                    Err(error) => {
                        pipeline.cancel_mirror(sink);
                        if encoding != Encoding::Pq
                            || error
                                .get_ref()
                                .and_then(|e| e.downcast_ref::<yambaru_render::Error>())
                                .is_none_or(|e| e.is_device_lost())
                        {
                            return Err(error);
                        }
                        self.signal = display.reject_hdr(id)?;
                        self.defer_mirror();
                        return Ok(false);
                    }
                }
            }
            (Some(_), None) => state.software_mirror(sink, proof),
            (None, _) => None,
        };
        flip.copied = image.is_some();
        if !flip.copied {
            proof.clear();
        }
        let mut copy = None;
        let result = display.present(id, flip.frame, encoding, |bytes, w, h, stride| {
            let slot = Slot::new(bytes, w, h, stride)?;
            let start = rendered.map(|_| Instant::now());
            slot.mirror(encoding, self.head.current_transform(), image)?;
            copy = start.map(|t| t.elapsed());
            if flip.copied
                && let Some(filter) = &self.filter
            {
                filter.apply(&mut bytes[..stride * h as usize], w as usize, stride);
            }
            Ok(self.frame_refresh(state))
        });
        if matches!(result, Ok(true)) {
            self.pending_cost =
                rendered.map(|frame| (flip.frame, super::FrameCost::measured(frame, copy)));
        }
        if let Some(gpu) = gpu {
            gpu.cancel_mirror(sink);
        }
        if !result? {
            self.signal = display.signal(id)?;
            self.defer_mirror();
            return Ok(false);
        }
        self.mirror.as_mut().unwrap().pending = Some(flip);
        self.dirty = false;
        Ok(true)
    }

    // A declined atomic commit has no event to wake a static desktop.
    fn defer_mirror(&mut self) {
        self.dirty = !self.parked();
        if self.dirty {
            let period = Duration::from_nanos(1_000_000_000_000 / u64::from(self.mode.refresh_mhz));
            self.mirror.as_mut().unwrap().retry = Some(Instant::now() + period);
        }
    }
}
