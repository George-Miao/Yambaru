//! Each output can own one accepted flip and one subsequent GPU render.
//! Only the confirmed flip can publish that output's geometry or callbacks.

use std::future::poll_fn;
use std::io;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use compio::time::timeout_at;
use smithay::output::Output;
use yambaru_color::{Target as Destination, Temperature};
use yambaru_render::{DisplayCalibration, Error, Format, Layout, Renderer, Target, Texture, lease};

use super::native::Native;
use super::presentation::{self, Queue, Stamp};
use super::{Session, State, buffer, color, lock};

mod calibration;
mod export;
mod feed;
mod flight;
mod membership;
mod mirror;
mod plan;
mod primary;
mod privacy;

use export::Capture;
pub use export::Export;
pub(in crate::session) use mirror::Mirror;
pub use privacy::ExportPermit;
pub(super) use privacy::ExportWatch;
#[cfg(all(test, feature = "test-input"))]
mod tests;
#[cfg(feature = "test-input")]
mod trace;
#[cfg(feature = "test-input")]
pub use trace::FrameMetrics;

pub(super) struct Pipeline {
    epoch: u64,
    generation: u64,
    revision: u64,
    cursor: Texture,
    heads: Vec<Head>,
    profiles: calibration::Profiles,
    planes: Vec<buffer::Plane>,
    retiring: Vec<Queue>,
    capture: Capture,
    feed: Option<Box<feed::Feed>>,
    mirrors: Vec<mirror::Transfer>,
}

struct Head {
    id: usize,
    output: Output,
    generation: u64,
    queue: Queue,
    refresh: Duration,
    next: Instant,
    retry: Option<Instant>,
    cover: Option<lock::Frame>,
    image: Option<plan::Image>,
    scanout_requested: bool,
    offer: Option<primary::Offer>,
    workspace: Option<Box<plan::Workspace>>,
    destination: Destination,
    calibration: Option<DisplayCalibration>,
    stopped: bool,
    presented: Option<Destination>,
    members: membership::Members,
    #[cfg(feature = "test-input")]
    trace: trace::Trace,
}

impl Head {
    fn sync_lock(&mut self, state: &mut State) {
        let frame = state.lock_frame(self.id);
        let cover = frame.covering().then_some(frame);
        if self.cover != cover {
            // Neither a desktop configure barrier nor the old image's refresh
            // budget may delay a cover. Drop retained textures, preview
            // sources and damage history in both directions.
            self.cancel_successor(state);
            self.cover = cover;
            self.workspace = None;
            self.image = None;
            self.next = Instant::now();
            self.retry = None;
            state.dirty = true;
        }
    }

    fn output<'a>(&self, state: &'a State) -> &'a super::Head {
        state
            .heads
            .iter()
            .find(|head| head.id == self.id)
            .expect("connected output")
    }

    fn reject(&mut self, state: &mut State, target: Target) {
        self.withdraw(state);
        self.queue.failed(target);
        state.dirty = true;
    }

    fn withdraw(&mut self, state: &mut State) {
        self.cancel_successor(state);
        state.discard_scene(self.id);
        self.members.discard();
        self.image = None;
        if let Some(workspace) = &mut self.workspace {
            workspace.reject();
        }
    }

    fn schedule(&mut self, epoch: u64, revision: u64, now: Instant) -> io::Result<()> {
        self.queue.schedule(
            Target {
                epoch,
                output: self.id as u64,
                generation: self.generation,
                frame: revision,
                revision,
            },
            self.next.max(now),
        )
    }

    fn deadline(&self) -> Option<Instant> {
        let queued = self.retry.or_else(|| self.queue.admission_deadline());
        let next = match &self.workspace {
            Some(workspace) => {
                // Only a plan deadline can be deferred by a configure. A
                // pending renderer fence or KMS retry must continue to drain.
                let plan = queued.is_some_and(|at| self.queue.due(at).is_some());
                workspace.deadline(queued, plan)
            }
            None => queued,
        };
        next.into_iter()
            .chain(self.queue.retirement_deadline())
            .chain(self.offer.as_ref().map(|offer| offer.expires))
            .min()
    }
}

impl Pipeline {
    pub fn new(
        state: &mut State,
        mut renderer: Renderer,
        device: Option<Rc<OwnedFd>>,
    ) -> io::Result<Box<Self>> {
        if state.graphics.effect.is_some() || state.window_hook.is_some() {
            renderer
                .install_effects(state.graphics.effect.as_ref(), state.window_hook.as_ref())
                .map_err(io::Error::other)?;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let epoch = NEXT.fetch_add(1, Ordering::Relaxed);
        let cursor = renderer
            .upload(
                Layout {
                    size: [1, 1],
                    format: Format::Xrgb8888,
                    stride: 4,
                    offset: 0,
                },
                &[255; 4],
            )
            .map_err(io::Error::other)?;
        let profiles = calibration::Profiles::default().prepare(&renderer, &state.graphics)?;
        presentation::install(&state.display);
        state.shm.update_formats(buffer::shm_formats(&renderer));
        state.buffers = buffer::Buffers::new(&state.display, epoch, renderer, device);
        Ok(Box::new(Self {
            epoch,
            generation: 0,
            revision: 0,
            cursor,
            heads: Vec::new(),
            profiles,
            planes: Vec::new(),
            retiring: Vec::new(),
            capture: Capture::Idle,
            feed: None,
            mirrors: Vec::new(),
        }))
    }

    pub fn add(&mut self, id: usize, output: Output) -> io::Result<()> {
        let mode = output.current_mode().ok_or(io::ErrorKind::InvalidInput)?;
        if mode.refresh <= 0 || self.heads.iter().any(|head| head.id == id) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let refresh = Duration::from_nanos(1_000_000_000_000 / mode.refresh as u64);
        self.generation += 1;
        let key = lease::Output {
            epoch: self.epoch,
            connector: id as u64,
            generation: self.generation,
        };
        self.heads.push(Head {
            id,
            calibration: self.profiles.get(&output).cloned(),
            output,
            generation: key.generation,
            queue: Queue::new(key, refresh),
            refresh,
            next: Instant::now(),
            retry: None,
            cover: None,
            image: None,
            scanout_requested: false,
            offer: None,
            workspace: None,
            destination: Destination::SDR,
            stopped: false,
            presented: None,
            members: membership::Members::default(),
            #[cfg(feature = "test-input")]
            trace: trace::Trace::default(),
        });
        Ok(())
    }

    // A CRTC property change must ride a real submission even without
    // surface damage. Keep pending across dropped frames, not after a flip.
    pub(super) fn request_scanout(&mut self, state: &mut State, id: usize) {
        let head = self
            .heads
            .iter_mut()
            .find(|head| head.id == id)
            .expect("mapped output");
        head.cancel_successor(state);
        head.scanout_requested = true;
        state.dirty = true;
    }

    pub(super) fn set_temperature(&mut self, state: &mut State, id: usize, next: Temperature) {
        let index = self
            .heads
            .iter()
            .position(|h| h.id == id)
            .expect("mapped output");
        let target = self.heads[index].destination.with_temperature(next);
        self.retarget_at(state, index, Some(target));
    }

    pub fn retarget(&mut self, state: &mut State, id: usize, next: Option<Destination>) {
        if let Some(index) = self.heads.iter().position(|head| head.id == id) {
            self.retarget_at(state, index, next);
        }
    }

    // All KMS transition paths converge here between submissions. A parked
    // head still owns its last hit scene, but no longer authorizes any export.
    fn retarget_at(&mut self, state: &mut State, index: usize, next: Option<Destination>) {
        let head = &mut self.heads[index];
        if next == Some(head.destination) {
            return;
        }
        head.cancel_successor(state);
        // A temperature change is not a signal transition. Keep captures,
        // coverage and pending flips. The next composition cannot reuse an
        // old display resolve, even if that frame is still in flight.
        if let Some(next) = next
            && head.destination.with_temperature(next.temperature()) == next
        {
            head.destination = next;
            head.image = None;
            state.dirty = true;
            return;
        }
        debug_assert!(head.queue.submitted().is_none());
        state.head(head.id).clock.reset();
        // A retained output can change encoding without a topology event.
        // Revoke the old indicator and cover just as on a replacement.
        if head.presented.is_some() {
            state.stop_sharing();
            state.invalidate_lock_output(head.id);
        }
        head.retry = None;
        head.image = None;
        if let Some(next) = next {
            if let Some(workspace) = &mut head.workspace {
                workspace.invalidate();
            }
            head.destination = next;
            state.dirty = true;
        } else {
            head.queue.disconnect();
            head.workspace = None;
            head.stopped = true;
            let id = head.id;
            state.park_workspace(id);
            self.revoke(Some(id));
        }
    }

    pub fn discarded(&mut self, state: &mut State, output: u64, frame: u64) -> bool {
        let Some(head) = self.heads.iter_mut().find(|head| head.id as u64 == output) else {
            return false;
        };
        let Some(target) = head
            .queue
            .submitted()
            .filter(|target| target.frame == frame)
        else {
            return false;
        };
        // Readback rejected a completed flip, not a failed submission.
        state.invalidate_navigation(head.id);
        head.reject(state, target);
        // A failed readback invalidates the current signal, even when a
        // successful SDR restore may later make the same connector usable.
        self.revoke(Some(output as usize));
        true
    }

    pub fn invalidate(&mut self, state: &mut State) {
        for head in &mut self.heads {
            head.cancel_successor(state);
            head.image = None;
            if let Some(workspace) = &mut head.workspace {
                workspace.invalidate();
            }
        }
        state.dirty = true;
    }

    fn disconnect(&mut self, mut queue: Queue) {
        queue.disconnect();
        if !queue.is_idle() {
            self.retiring.push(queue);
        }
    }

    pub fn remove(&mut self, id: usize) {
        if let Some(index) = self.heads.iter().position(|head| head.id == id) {
            let head = self.heads.remove(index);
            head.members.leave(&self.heads);
            color::output(&head.output, None);
            self.revoke(Some(id));
            self.detach_feed(id);
            self.disconnect(head.queue);
        }
    }

    pub fn outputs_idle(&self) -> bool {
        self.heads.iter().all(|head| head.queue.is_idle())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.heads
            .iter()
            .filter_map(Head::deadline)
            .chain(self.retiring.iter().filter_map(Queue::deadline))
            .chain(self.capture.deadline())
            .chain(self.feed.as_ref().and_then(|feed| feed.job.deadline()))
            .chain(
                self.mirrors
                    .iter()
                    .filter_map(|mirror| mirror.job.deadline()),
            )
            .min()
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let queues = self
            .retiring
            .iter()
            .chain(self.heads.iter().map(|head| &head.queue))
            .chain(self.capture.queue())
            .chain(self.feed.as_ref().map(|feed| &feed.job.queue))
            .chain(self.mirrors.iter().map(|mirror| &mirror.job.queue));
        super::any_ready(queues.map(|queue| queue.poll_ready(cx)))
    }

    pub fn dispatch(
        &mut self,
        state: &mut State,
        mut native: Option<&mut Native>,
    ) -> io::Result<()> {
        if state.locked() {
            self.revoke(None);
        }
        self.retire(state.buffers.renderer())?;
        for head in self.heads.iter_mut().filter(|head| !head.stopped) {
            head.sync_lock(state);
            head.prepare_capture(state, self.capture.pending_source());
        }
        let covering = state.covering();
        let clock = if covering { None } else { state.effect_clock() };
        let workspace = !covering && state.workspaces.is_some();
        if workspace {
            state.sync_grab();
        }
        // Keep fence retirement and previously submitted flips live during
        // the drain. Wake or cancellation always requests a complete repaint.
        let dirty = std::mem::take(&mut state.dirty);
        let motion = state.take_workspace_motion();
        let cursor = std::mem::take(&mut state.cursor_dirty);
        let pixels = state.heads.iter().any(|head| head.repaint);
        if (dirty || (workspace && (motion.is_some() || pixels || cursor)))
            && !native.as_ref().is_some_and(|n| n.paused())
        {
            if dirty {
                if workspace {
                    state.update_workspaces()?;
                } else if !covering {
                    state.refresh();
                }
            }
            self.revision += 1;
            let now = Instant::now();
            for head in self.heads.iter_mut().filter(|head| !head.stopped) {
                if workspace {
                    let scene_changed = dirty
                        || motion == Some(head.id)
                        || cursor
                            && (head
                                .workspace
                                .as_ref()
                                .is_some_and(|scene| scene.has_cursor())
                                || head.cursor_visible(state));
                    if !scene_changed && !head.output(state).repaint {
                        continue;
                    }
                    let scene = head.workspace.get_or_insert_with(Box::default);
                    let barrier = state.workspace_barrier_for(head.id);
                    if scene_changed {
                        scene.request(barrier);
                    } else {
                        scene.request_pixels(barrier);
                    }
                }
                head.schedule(self.epoch, self.revision, now)?;
            }
        }
        if pixels {
            for head in &mut state.heads {
                head.repaint = false;
            }
        }
        // One admission instant for the cohort. Recording an eligible sibling
        // cannot consume a waiting head's configure budget in this turn.
        let now = Instant::now();
        for index in 0..self.heads.len() {
            let head = &mut self.heads[index];
            head.check_successor(state, self.capture.pending_source(), native.as_deref());
            let queued = &head.output(state).queued;
            if let Some(target) = queued.rendering
                && (queued.lock != Some(state.lock_frame(head.id))
                    || queued.cast
                        != state
                            .cast_frame(head.id)
                            .map(super::cast::Indicator::Active)
                    || !queued.shell_current(state)
                    || head.stale_copy(state)
                    || queued.revoked().is_some())
            {
                // Keep any still-running fence but never submit stale pixels
                // to KMS. An accepted flip must instead retire in confirm.
                head.reject(state, target);
            }
            if let Some(scene) = &mut head.workspace
                && scene.tick(now)
            {
                self.revision += 1;
                head.schedule(self.epoch, self.revision, now)?;
            }
            if head.retry.is_some_and(|at| at > now) {
                continue;
            }
            if let Some((target, at)) = head.queue.due(now)
                && !head
                    .workspace
                    .as_ref()
                    .is_some_and(|scene| scene.blocked(now))
            {
                head.retry = None;
                let overlap = head.queue.submitted().is_some();
                let copying = head
                    .workspace
                    .as_ref()
                    .is_some_and(|scene| scene.copy_requested());
                let scanout = if !copying
                    && !state.locked()
                    && let Some(controller) = native.as_deref_mut()
                {
                    controller.scanout(head.id, state.buffers.renderer())?
                } else {
                    None
                };
                let primary = native
                    .as_deref_mut()
                    .filter(|n| !overlap && n.wants_plane(head.id))
                    .map(|controller| primary::Primary {
                        controller,
                        capture: head.capturing(state, self.capture.pending_source()),
                    });
                let result = if copying {
                    let result = head.copy_shown(state, target, at);
                    if result.is_ok()
                        && let Some(primary) = primary
                    {
                        primary.controller.return_for_capture(head.id);
                    }
                    result
                } else {
                    if overlap {
                        head.exchange(state);
                    }
                    let display = plan::Display {
                        primary,
                        scanout: scanout.as_ref(),
                    };
                    let result = head.compose(state, target, at, &self.cursor, clock, display);
                    if overlap {
                        head.exchange(state);
                        head.queue.hold();
                    }
                    result
                };
                match result {
                    Ok(()) => {
                        if !copying && let Some(scene) = &mut head.workspace {
                            scene.admitted();
                        }
                    }
                    // A failed export can still own GPU work but cannot yield
                    // a scanout frame. Retry on host memory, never downgrade
                    // the signal or discard the accepted predecessor here.
                    Err(ref error)
                        if scanout.is_some()
                            && !error.is_device_lost()
                            && !matches!(error, Error::Busy) =>
                    {
                        native
                            .as_deref_mut()
                            .unwrap()
                            .disable_scanout_buffers(head.id);
                        if overlap {
                            state.dirty = true;
                        } else {
                            head.reject(state, target);
                        }
                        continue;
                    }
                    // The flip can free a slot. A signal fallback also has to
                    // wait for that acceptance to retire before reconfiguring.
                    Err(error)
                        if overlap
                            && (matches!(error, Error::Busy)
                                || (!error.is_device_lost()
                                    && head.destination.kind() == yambaru_color::Kind::Hdr10)) =>
                    {
                        continue;
                    }
                    Err(Error::Busy) => {
                        // No slot was admitted. Keep the unsent plan eligible
                        // for replacement but do not spin on its old deadline.
                        head.retry = Some(now + head.refresh);
                        continue;
                    }
                    Err(error) => {
                        if !error.is_device_lost()
                            && head.destination.kind() == yambaru_color::Kind::Hdr10
                            && let Some(native) = native.as_deref_mut()
                        {
                            head.reject(state, target);
                            let next = native.reject_hdr(head.id)?;
                            self.retarget_at(state, index, next);
                            continue;
                        }
                        return Err(io::Error::other(error));
                    }
                }
            }
            let mut repaint = None;
            let result =
                head.queue
                    .dispatch_to(Instant::now(), native.is_some(), |frame, fence| {
                        use super::native::Submission;
                        match native.as_deref_mut() {
                            Some(native) => match native.present(state, frame, fence)? {
                                Submission::Accepted(at) => {
                                    state.head(head.id).clock.reserve(at);
                                    Ok(true)
                                }
                                Submission::Busy => Ok(false),
                                Submission::Repaint(next) => {
                                    repaint = Some((frame.target, next));
                                    Ok(false)
                                }
                            },
                            // Fixtures hold the completed image until flip or
                            // fail.
                            #[cfg(feature = "test-input")]
                            None => Ok(true),
                            #[cfg(not(feature = "test-input"))]
                            None => unreachable!("GPU output without display controller"),
                        }
                    });
            state
                .buffers
                .renderer()
                .retire()
                .map_err(io::Error::other)?;
            if let Some((target, next)) = repaint {
                head.reject(state, target);
                self.retarget_at(state, index, next);
                continue;
            }
            let accepted = result.inspect_err(|_| {
                if head.queue.submitted().is_none() {
                    head.withdraw(state);
                }
            })?;
            if let Some(target) = accepted {
                let transition = std::mem::take(&mut head.scanout_requested);
                let queued = &mut state.head(head.id).queued;
                queued.rendering = None;
                queued.key = Some((target.generation, target.frame));
                #[cfg(feature = "test-input")]
                head.trace.submitted(
                    head.queue.submitted_frame().unwrap(),
                    head.queue.awaiting_gpu(),
                )?;
                if !transition
                    && !state.scene_manual()
                    && native.as_ref().is_some_and(|n| n.can_overlap(head.id))
                {
                    head.arm(
                        state,
                        self.capture.pending_source(),
                        self.epoch,
                        &mut self.revision,
                        Instant::now(),
                    )?;
                }
            }
        }
        // Observe the producer independently of admission, including on a
        // busy, parked or already flipped head.
        let now = Instant::now();
        let mut retired = false;
        for head in &mut self.heads {
            head.queue.retire(now, |frame| {
                retired = true;
                match frame.gpu_time() {
                    Ok(Some(duration)) => {
                        if let Some(native) = native.as_deref_mut() {
                            native.scanout_time(frame.target, duration);
                        }
                        #[cfg(feature = "test-input")]
                        head.trace.completed(duration);
                    }
                    Ok(None) => {}
                    // A timestamp query cannot undo a display acceptance.
                    Err(error) => {
                        eprintln!("Could not measure scanout {:?}: {error}", frame.target)
                    }
                }
            })?;
        }
        if retired {
            state
                .buffers
                .renderer()
                .retire()
                .map_err(io::Error::other)?;
        }
        if workspace
            && self
                .heads
                .iter()
                .all(|head| head.workspace.as_ref().is_none_or(|scene| !scene.waiting()))
        {
            state.workspace_admitted();
        }
        self.capture(state, clock)
    }

    fn retire(&mut self, renderer: &mut Renderer) -> io::Result<()> {
        for queue in &mut self.retiring {
            let now = Instant::now();
            let result = queue.dispatch(now, |_| unreachable!("disconnected display"));
            queue.retire(now, |_| {})?;
            renderer.retire().map_err(io::Error::other)?;
            result?;
        }
        self.retiring.retain(|queue| !queue.is_idle());
        Ok(())
    }

    pub fn flipped(
        &mut self,
        state: &mut State,
        output: u64,
        frame: u64,
        stamp: Stamp,
        measured: bool,
    ) -> bool {
        let Some(target) = self
            .heads
            .iter()
            .find(|head| head.id as u64 == output)
            .and_then(|head| head.queue.submitted())
            .filter(|target| target.frame == frame)
        else {
            return false;
        };
        self.confirm(state, target, stamp, Some((Instant::now(), measured)))
    }

    fn confirm(
        &mut self,
        state: &mut State,
        target: Target,
        stamp: Stamp,
        native_flip: Option<(Instant, bool)>,
    ) -> bool {
        let Some(index) = self
            .heads
            .iter()
            .position(|head| head.id as u64 == target.output)
        else {
            return false;
        };
        let head = &mut self.heads[index];
        // Queue::flipped also publishes presentation feedback. Retire a stale
        // KMS acceptance before *any* client, color or scene publication.
        let current = state.lock_frame(head.id);
        let queued = &head.output(state).queued;
        if queued.key != Some((target.generation, target.frame))
            || queued.lock != Some(current)
            || head.stale_copy(state)
            || !state.cast_allows_flip(head.id, queued.cast)
            || !queued.shell_current(state)
        {
            if head.queue.submitted() == Some(target) {
                state.invalidate_navigation(head.id);
                head.reject(state, target);
                if let Some(workspace) = &mut head.workspace {
                    workspace.invalidate();
                }
            }
            return false;
        }
        // If this flip arrived a refresh late, an in-progress animation
        // prepared for that same refresh can no longer be shown on time.
        // Retire only the speculative receipt, preserving the accepted one.
        let missed = native_flip.is_some_and(|(_, measured)| measured)
            && !stamp.variable
            && head.queue.speculative().is_some()
            && head
                .output(state)
                .following
                .workspace
                .as_ref()
                .filter(|plan| plan.active())
                .and_then(|plan| plan.prediction)
                .is_some_and(|slot| head.output(state).clock.consumed(slot, stamp.time));
        if missed {
            head.cancel_successor(state);
        }
        if !head.queue.flipped(target, &head.output, stamp) {
            return false;
        }
        // A matched KMS completion paces this head, even when composition
        // began late in the previous refresh. Release both an already
        // coalesced plan and the floor for commits arriving after the flip.
        if let Some((now, _)) = native_flip.filter(|(now, _)| *now < head.next) {
            head.queue.release_pacing(head.next, now);
            head.next = now;
        }
        #[cfg(feature = "test-input")]
        head.trace.flipped(
            head.refresh,
            target,
            stamp,
            head.queue.speculative(),
            native_flip.is_some_and(|(_, measured)| measured),
        );
        if head
            .workspace
            .as_mut()
            .is_some_and(|scene| scene.confirm_copy(stamp.time))
        {
            // The displayed scene did not change. Re-arm its deferred plan
            // without confirming new geometry, focus or callbacks.
            state.head(head.id).queued.discard();
            state.dirty = true;
            return true;
        }
        let published = state.flipped(target.generation, target.frame, stamp.time);
        if published {
            let following = head.queue.speculative().is_some();
            let animating = !following && !missed && !current.covering() && state.animating();
            if let Some(scene) = &mut head.workspace {
                // A pending successor already owns the next animation sample.
                // Manual clocks still catch up once, without a wall timer.
                let tick = if following {
                    None
                } else if missed {
                    native_flip.map(|(now, _)| now)
                } else if animating {
                    Some(
                        state
                            .workspace_barrier_for(head.id)
                            .unwrap_or(state.started),
                    )
                } else {
                    state.virtual_deadline(head.id)
                };
                scene.confirm(tick, stamp.time);
            }
            membership::flipped(&mut self.heads, index);
            if following {
                self.heads[index].exchange(state);
            } else if animating && self.heads[index].workspace.is_none() {
                // The non-workspace renderer has no per-head animation timer.
                self.heads[index].image = None;
                state.dirty = true;
            }
        }
        published
    }

    async fn drain(&mut self, state: &mut State) -> io::Result<()> {
        self.planes.clear();
        while let Some(head) = self.heads.last_mut() {
            let id = head.id;
            head.withdraw(state);
            self.remove(id);
        }
        for head in &mut state.heads {
            head.queued.discard();
        }
        let copies = state.buffers.drain().await;
        while !self.retiring.is_empty() {
            let ready = poll_fn(|cx| self.poll_ready(cx));
            if let Some(deadline) = self.deadline() {
                if let Ok(result) = timeout_at(deadline, ready).await {
                    result?;
                }
            } else {
                ready.await?;
            }
            self.retire(state.buffers.renderer())?;
        }
        state
            .buffers
            .renderer()
            .retire()
            .map_err(io::Error::other)?;
        copies
    }
}

impl Session {
    /// Terminal operation after the driver has stopped accepting requests.
    /// Preserve GPU reads even if display or client teardown happened first.
    pub async fn drain(&mut self) -> io::Result<()> {
        self.state.revoke_assistance();
        if let Some(mut native) = self.native.take() {
            native.suspend(&mut self.state, self.gpu.as_deref_mut());
        }
        // Suspension can retire more globals. No registry binds can arrive
        // after terminal shutdown, so their grace periods can end together.
        self.state.retired.clear(&self.state.display);
        // Suspension and helper retirement can queue final keyboard ups
        // after the last ordinary dispatch, including on software seats.
        let result = match &mut self.gpu {
            Some(gpu) => gpu.drain(&mut self.state).await,
            None => Ok(()),
        };
        // An importer can finish during KMS retirement after the bounded
        // client drain timed out. Deliver those releases on the final flush.
        if self.gpu.is_some() {
            self.state.buffers.renderer().retire_copies();
        }
        result
            .and(self.state.buffers.check_releases())
            .and(self.server.display.flush_clients())
    }
}

#[cfg(feature = "test-input")]
impl Session {
    pub(super) fn enable_gpu(
        &mut self,
        renderer: Renderer,
        device: Option<Rc<OwnedFd>>,
    ) -> io::Result<()> {
        self.gpu = Some(Pipeline::new(&mut self.state, renderer, device)?);
        self.server.next_key = Some(0);
        Ok(())
    }

    pub(super) fn add_gpu_output(&mut self, id: usize, output: Output) -> io::Result<()> {
        self.state.dirty = true;
        self.gpu.as_mut().unwrap().add(id, output)
    }

    /// Physical LTRB scissor on the last confirmed workspace frame. A full
    /// repaint returns the entire head, not `None`.
    pub fn workspace_gpu_damage(&self, id: usize) -> Option<[i32; 4]> {
        self.gpu
            .as_ref()?
            .heads
            .iter()
            .find(|head| head.id == id)?
            .workspace
            .as_ref()?
            .repaint()
    }

    /// Change the color target of an idle offscreen head without changing its
    /// scale, position or generation. Native outputs require KMS validation.
    pub fn fixture_target(&mut self, id: usize, target: Destination) -> io::Result<()> {
        if self.native.is_some()
            || target.kind() == yambaru_color::Kind::Capture
            || Destination::capture(target.white()).is_err()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let gpu = self.gpu.as_mut().ok_or(io::ErrorKind::NotFound)?;
        let index = gpu
            .heads
            .iter()
            .position(|head| head.id == id)
            .ok_or(io::ErrorKind::NotFound)?;
        let queued = &self.state.head(id).queued;
        if queued.key.is_some() || queued.rendering.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if target.kind() == yambaru_color::Kind::Hdr10
            && !self.state.buffers.renderer().supports_hdr()
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        gpu.retarget_at(&mut self.state, index, Some(target));
        Ok(())
    }

    pub(super) fn gpu_frame(&self, id: usize) -> Option<&yambaru_render::Frame> {
        self.gpu
            .as_ref()?
            .heads
            .iter()
            .find(|head| head.id == id)?
            .queue
            .submitted_frame()
    }

    pub(super) fn confirm(&mut self, target: Target, stamp: Stamp) -> bool {
        if self.native.is_some() {
            return false;
        }
        self.gpu
            .as_mut()
            .is_some_and(|gpu| gpu.confirm(&mut self.state, target, stamp, None))
    }

    pub(super) fn reject(&mut self, target: Target) -> bool {
        if self.native.is_some() {
            return false;
        }
        let Some(head) = self.gpu.as_mut().and_then(|gpu| {
            gpu.heads
                .iter_mut()
                .find(|head| head.id as u64 == target.output)
        }) else {
            return false;
        };
        if head.queue.submitted() != Some(target) {
            return false;
        }
        head.reject(&mut self.state, target);
        true
    }
}
