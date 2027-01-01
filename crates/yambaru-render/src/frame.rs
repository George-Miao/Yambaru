use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use ash::vk;
use half::f16;
use yambaru_color::{Calibration, Temperature};
use yambaru_core::geometry::Magnification;

use crate::device::{BYTES, Gpu, SYNC, WORKING};
use crate::effects::{Panel, Program, WindowProgram};
use crate::image::{Backing, Image};
use crate::lease::Commit;
use crate::passes::{Audience, Layer, Scene};
use crate::pipeline::Installed;
use crate::readback::Readback;
use crate::scene::Destination;
use crate::{Draw, DrmNode, Error, Format, Layout, Plan, Target, Texture, WindowScene};

const MAX_FRAMES: usize = 32;

/// A session-local Vulkan queue. Neither the queue nor its handles can be
/// transferred to another thread. Only final shutdown can block for the GPU.
pub struct Renderer {
    pub(crate) gpu: Rc<Gpu>,
    pub(crate) copies: crate::dmabuf::Copies,
    flights: Vec<Flight>,
    effect: Option<Rc<Installed>>,
    hook: Option<Rc<Installed>>,
    revision: u64,
}

/// A retained offscreen image and completion fence. Dropping this handle early
/// never releases in-flight input textures; [`Renderer::retire`] owns that job.
#[must_use]
pub struct Frame {
    pub target: Target,
    pub deadline: Instant,
    pub timings: Timings,
    slot: Rc<Slot>,
    sync_file: Option<OwnedFd>,
    repaint: [i32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct Timings {
    pub thread: ThreadId,
    pub prepare: Duration,
    pub record: Duration,
    pub submit: Duration,
    pub submitted: Instant,
}

/// Pinned working pixels, never a chain of prior input textures or leases.
/// Retain only the most recently confirmed output across presentations.
#[derive(Clone)]
pub struct History {
    pub(crate) slot: Rc<Slot>,
}

#[derive(PartialEq, Eq)]
struct Identity {
    linear: Linear,
    temperature: Temperature,
    magnification: Magnification,

    // History compares profile values, never a recyclable GPU handle.
    calibration: Option<Calibration>,
}

#[derive(PartialEq, Eq)]
struct Linear {
    epoch: u64,
    output: u64,
    generation: u64,
    color: yambaru_color::Target,
    revision: u64,
}

impl Texture {
    /// Only detached uploads may outlive the mapped client in a close.
    pub fn is_owned(&self) -> bool {
        matches!(self.0.backing, Backing::Shm { .. })
    }
}

// Keep GPU inputs separate from the returned image. A capture may retain its
// output for much longer than the final GPU read of any client buffer.
struct Flight {
    slot: Rc<Slot>,
    sources: Vec<Texture>,
    effect: Option<Rc<Installed>>,
    hook: Option<Rc<Installed>>,
    previous: Option<History>,
    pending: bool,
    reusable: bool,
}

pub(crate) struct Packed {
    pub format: Format,
    pub readback: Readback<[u8; 4]>,
}

pub(crate) struct Slot {
    // The first attachment is working light for composition, XR24 for a
    // standalone copy. Only a color resolve needs a second attachment.
    pub target: Image,
    pub resolve: Option<Image>,
    pub readback: Option<Readback<[f16; 4]>>,
    pub packed: Option<Packed>,
    pub blur: Option<[Image; 2]>,
    pub scratch: Option<Image>,
    pub backdrop: Option<Image>,
    identity: Option<Identity>,
    audience: Audience,
    pub pool: vk::CommandPool,
    pub cmd: vk::CommandBuffer,
    pub queries: vk::QueryPool,
    commits: Vec<Commit>,
    fence: vk::Fence,
    signal: vk::Semaphore,
}

impl Renderer {
    /// Select a Vulkan 1.3 graphics device, requiring an exact node match when
    /// requested and excluding CPU drivers in that case. `None` uses the first
    /// compatible device exposed by the loader, including software devices.
    pub fn new(node: Option<DrmNode>) -> Result<Self, Error> {
        Ok(Self {
            gpu: Rc::new(Gpu::new(node)?),
            copies: Default::default(),
            flights: Vec::new(),
            effect: None,
            hook: None,
            revision: 0,
        })
    }

    pub fn device_name(&self) -> &str {
        &self.gpu.name
    }

    /// Revalidate a native DRM node after resume or hotplug. This performs
    /// fresh enumeration and checks both device and driver UUIDs. Renderers
    /// opened without a node never claim a hardware match.
    pub fn matches_node(&self, node: DrmNode) -> Result<bool, Error> {
        self.gpu.matches_node(node)
    }

    /// Reclaim signalled submissions even when their frame was discarded.
    /// Call on fence readiness, or from a timer if sync files are unavailable.
    pub fn retire(&mut self) -> Result<usize, Error> {
        self.gpu.alive()?;
        let mut completed = 0;
        for flight in &mut self.flights {
            if flight.pending && flight.slot.ready()? {
                flight.pending = false;
                flight.release();
                completed += 1;
            }
        }
        Ok(completed)
    }

    /// Record and submit without waiting. When all 32 slots are pending or
    /// pinned by live frame handles, returns [`Error::Busy`] before recording.
    pub fn submit(&mut self, plan: Plan<'_>) -> Result<Frame, Error> {
        self.submit_inner(Scene::new(plan, Destination::Linear, None)?)
    }

    /// Compose the same linear image as [`Self::submit`], then resolve to
    /// full-range SDR over black. The same fence covers both passes and the
    /// transfer to host memory. No wait or CPU color conversion is performed.
    pub fn submit_sdr(&mut self, plan: Plan<'_>) -> Result<Frame, Error> {
        self.resolve(plan, yambaru_color::Target::SDR, 0)
    }

    /// Whether this renderer can provide a byte-exact fallback at this size.
    /// This says nothing about the monitor or its ability to scan out a plane.
    pub fn supports_xrgb_copy(&self, size: [u32; 2]) -> bool {
        self.gpu
            .output
            .bytes
            .is_some_and(|max| size[0] <= max.width && size[1] <= max.height)
            && self.gpu.check_size(size).is_ok()
    }

    /// Sample an opaque XRGB8888 texture through the display view, preserving
    /// each RGB code and setting X to 255. The caller must qualify the single
    /// surface for an unadjusted SDR output, including privacy and effects.
    /// The frame has packed readback but no working image or history.
    pub fn copy_xrgb(
        &mut self,
        target: Target,
        deadline: Instant,
        texture: &Texture,
        magnification: Magnification,
    ) -> Result<Frame, Error> {
        if texture.0.format != Format::Xrgb8888 || !self.supports_xrgb_copy(texture.size()) {
            return Err(Error::UnsupportedFormat);
        }
        let plan = Plan {
            target,
            size: texture.size(),
            deadline,
            draws: &[Draw::new(texture, [0; 2])],
            cursor: None,
            readback: false,
        };
        self.submit_inner(Scene::windows(
            plan,
            Destination::CopyXrgb,
            WindowScene {
                magnification,
                ..Default::default()
            },
        )?)
    }

    /// Whether a 10-bit HDR10 resolve is available on this Vulkan device.
    /// This makes no claim about the sink, scanout format or link depth.
    pub fn supports_hdr(&self) -> bool {
        self.gpu.output.rgb10.is_some()
    }

    /// Compose and resolve one destination. The seed fixes the spatial
    /// dithering phase; it is not advanced by submissions to other outputs.
    pub fn resolve(
        &mut self,
        plan: Plan<'_>,
        target: yambaru_color::Target,
        seed: u32,
    ) -> Result<Frame, Error> {
        self.submit_inner(Scene::new(
            plan,
            Destination::Resolve { target, seed },
            None,
        )?)
    }

    /// Replace the bundled panel only after successful Vulkan creation.
    /// Already submitted panels retain their own pipeline through retirement.
    pub fn install(&mut self, program: &Program) -> Result<(), Error> {
        self.effect = Some(Rc::new(Installed::new(&self.gpu, program)?));
        self.revision += 1;
        Ok(())
    }

    /// Atomically install a validated pair. `None` restores the corresponding
    /// bundled shader. Even a failure during the second creation leaves both
    /// previous programs live.
    pub fn install_effects(
        &mut self,
        panel: Option<&Program>,
        window: Option<&WindowProgram>,
    ) -> Result<(), Error> {
        self.gpu.alive()?;
        let effect = panel.map(|p| Installed::new(&self.gpu, p)).transpose()?;
        let hook = window
            .map(|p| Installed::window(&self.gpu, p))
            .transpose()?;
        self.effect = effect.map(Rc::new);
        self.hook = hook.map(Rc::new);
        self.revision += 1;
        Ok(())
    }

    /// Composite styled subtrees, glass, overlays and cursor into one
    /// destination. Every group is isolated before its motion opacity.
    pub fn windows(
        &mut self,
        plan: Plan<'_>,
        target: yambaru_color::Target,
        seed: u32,
        scene: WindowScene<'_>,
    ) -> Result<Frame, Error> {
        self.submit_inner(Scene::windows(
            plan,
            Destination::Resolve { target, seed },
            scene,
        )?)
    }

    /// Recompose a public workspace for an independent display. The caller
    /// omits shell and auxiliary roles. The explicit cursor is ignored, and
    /// private and closing inputs are redacted before sampling or effects.
    /// Only the destination's display transform applies, including its SDR
    /// calibration. Mirror frames neither consume nor produce display history.
    ///
    /// A capture target, damage or magnification returns
    /// [`Error::InvalidLayout`].
    pub fn mirror(
        &mut self,
        plan: Plan<'_>,
        target: yambaru_color::Target,
        seed: u32,
        scene: WindowScene<'_>,
    ) -> Result<Frame, Error> {
        self.submit_inner(Scene::mirror(plan, target, seed, scene)?)
    }

    /// Render the destination's permitted backdrop, then translucent glass,
    /// trailing overlays, the cursor and finally the destination transform.
    pub fn panel(
        &mut self,
        plan: Plan<'_>,
        target: yambaru_color::Target,
        seed: u32,
        panel: Panel,
    ) -> Result<Frame, Error> {
        self.submit_inner(Scene::new(
            plan,
            Destination::Resolve { target, seed },
            Some(panel),
        )?)
    }

    fn submit_inner(&mut self, scene: Scene<'_>) -> Result<Frame, Error> {
        self.gpu.alive()?;
        let result = self.enqueue(scene);
        self.gpu.track(result)
    }

    fn enqueue(&mut self, mut scene: Scene<'_>) -> Result<Frame, Error> {
        let start = Instant::now();
        let plan = scene.plan;
        self.gpu.check_size(plan.size)?;
        if let Some(calibration) = scene.calibration
            && !Rc::ptr_eq(&self.gpu, &calibration.table.0.image.gpu)
        {
            return Err(Error::ForeignTexture);
        }
        let format = scene.dest.format();
        if let Some(format) = format
            && matches!(scene.dest, Destination::Resolve { .. })
        {
            self.gpu.output.check(format, plan.size)?;
        }
        self.retire()?;
        let color = scene.dest.color();
        let identity = color
            .filter(|_| scene.audience == Audience::Display)
            .map(|color| Identity {
                linear: Linear {
                    epoch: plan.target.epoch,
                    output: plan.target.output,
                    generation: plan.target.generation,
                    color: color.with_temperature(Temperature::NEUTRAL),
                    revision: self.revision,
                },
                temperature: color.temperature(),
                magnification: scene.magnification,
                calibration: scene.calibration.map(|c| c.profile().clone()),
            });
        let full = scene.repaint;
        let compatible = scene.damage.is_some_and(|damage| {
            let slot = &damage.previous.slot;
            slot.identity
                .as_ref()
                .zip(identity.as_ref())
                .is_some_and(|(old, next)| old.linear == next.linear)
                && slot.target.size == plan.size
                && Rc::ptr_eq(&slot.target.gpu, &self.gpu)
        });
        scene.retain(compatible);
        // White point, view and profile changes invalidate the entire
        // packed image, not the linear pixels retained above.
        let repaint = if scene
            .damage
            .is_some_and(|d| d.previous.slot.identity == identity)
        {
            scene.packed_repaint()
        } else {
            crate::window::edges(full)
        };
        // Prefer a compatible slot when outputs use different sizes or paths.
        let matches = |f: &Flight| {
            f.reusable
                && f.slot.target.size == plan.size
                && f.slot.resolve.is_some() == color.is_some()
                && f.slot.readback.is_some() == plan.readback
                && f.slot.packed.as_ref().map(|p| p.format) == format
                && f.slot.blur.is_some() == scene.glass.is_some()
                && f.slot.audience == scene.audience
        };
        let mut idle = None;
        for (index, flight) in self.flights.iter().enumerate() {
            if !flight.pending && Rc::strong_count(&flight.slot) == 1 {
                idle = Some(index);
                if matches(flight) {
                    break;
                }
            }
        }
        let flight = if let Some(index) = idle {
            let f = &mut self.flights[index];
            if !matches(f) {
                f.slot = Rc::new(Slot::new(&self.gpu, &scene)?);
                f.reusable = true;
            }
            f
        } else {
            if self.flights.len() == MAX_FRAMES {
                return Err(Error::Busy);
            }
            self.flights.push(Flight {
                slot: Rc::new(Slot::new(&self.gpu, &scene)?),
                sources: Vec::new(),
                effect: None,
                hook: None,
                previous: None,
                pending: false,
                reusable: true,
            });
            self.flights.last_mut().expect("just inserted a frame slot")
        };
        if scene.glass.is_some() {
            flight.effect.clone_from(&self.effect);
        }
        if !scene.windows.is_empty() {
            flight.hook.clone_from(&self.hook);
        }
        flight.previous = scene.damage.map(|d| d.previous.clone());
        let result = flight.submit(scene, start, identity, repaint);
        if !flight.pending {
            // Ordinary errors leave the queue unchanged. Device loss during
            // submission is different: the driver may already own the work.
            flight.release();
        }
        result
    }
}

impl Flight {
    fn release(&mut self) {
        self.sources.clear();
        self.effect = None;
        self.hook = None;
        self.previous = None;
    }

    fn submit(
        &mut self,
        scene: Scene<'_>,
        start: Instant,
        identity: Option<Identity>,
        repaint: [i32; 4],
    ) -> Result<Frame, Error> {
        let plan = scene.plan;
        let slot = Rc::get_mut(&mut self.slot).expect("admission selected an idle, unpinned slot");
        slot.commits.clear();
        slot.identity = identity;
        let (size, behind) = scene.scratch(self.hook.as_ref().is_some_and(|h| h.backdrop));
        if size[0] != 0 {
            slot.reserve(size, behind)?;
        }
        let mut wait = 0;
        let gpu = &slot.target.gpu;
        for run in scene.runs(0..scene.len()) {
            let closing = run.window.is_some_and(crate::Window::closing);
            for layer in scene.layers(&run) {
                let Layer::Sample(draw, _) = layer else {
                    continue;
                };
                if closing && !draw.texture.is_owned() {
                    return Err(Error::InvalidLayout);
                }
                let texture = draw.texture;
                if !Rc::ptr_eq(gpu, &texture.0.image.gpu) {
                    return Err(Error::ForeignTexture);
                }
                if !self.sources.iter().any(|t| Rc::ptr_eq(&t.0, &texture.0)) {
                    if let Backing::DmaBuf { read, released, .. } = &texture.0.backing {
                        wait = wait.max(released.get());
                        let commit = read.commit();
                        if commit.epoch != plan.target.epoch {
                            return Err(Error::StaleCommit);
                        }
                        slot.commits.push(commit);
                    }
                    self.sources.push(texture.clone());
                }
            }
        }
        if let Some(calibration) = scene.calibration {
            // The private table cannot be a client draw. Track it like any
            // immutable upload, including its first barrier and fence.
            self.sources.push(calibration.table.clone());
        }
        let recording = Instant::now();
        let panel = self
            .effect
            .as_ref()
            .map_or(gpu.pipeline.panel, |effect| effect.handle);
        let hook = self.hook.as_ref().map_or(gpu.pipeline.window, |h| h.handle);
        slot.record(&scene, panel, hook, behind, &self.sources)?;
        let commands = [slot.cmd];
        // A FOREIGN_EXT release and the next acquire must be ordered even
        // on the same queue. Wait on the latest release among this frame's
        // inputs, not on disjoint draws. The GPU waits, never the session.
        let foreign = !slot.commits.is_empty();
        let next = gpu.released.get() + 1;
        let signals = [gpu.ownership, slot.signal];
        let values = [next, 0];
        let range = usize::from(!foreign)..1 + usize::from(gpu.export.is_some());
        let mut info = vk::SubmitInfo::default()
            .command_buffers(&commands)
            .signal_semaphores(&signals[range.clone()]);
        let waits = [wait];
        let mut timeline =
            vk::TimelineSemaphoreSubmitInfo::default().signal_semaphore_values(&values[range]);
        if wait != 0 {
            timeline = timeline.wait_semaphore_values(&waits);
            info = info
                .wait_semaphores(&signals[..1])
                .wait_dst_stage_mask(&[vk::PipelineStageFlags::ALL_COMMANDS]);
        }
        if foreign {
            info = info.push_next(&mut timeline);
        }
        let submitting = Instant::now();
        let thread = thread::current().id();
        // SAFETY: Exclusive queue and idle slot. Timeline waits target earlier
        // submissions; each signal increases the value in queue submission
        // order.
        let result = unsafe {
            gpu.raw.reset_fences(&[slot.fence])?;
            gpu.raw.queue_submit(gpu.queue, &[info], slot.fence)
        };
        self.pending = matches!(result, Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST));
        result?;
        if foreign {
            gpu.released.set(next);
        }
        for texture in &self.sources {
            match &texture.0.backing {
                Backing::Shm { uploaded } => uploaded.set(true),
                Backing::DmaBuf { released, .. } => released.set(next),
            }
        }
        // Export a separate binary signal: exporting the actual completion
        // fence as SYNC_FD would reset it. Keep the fence even on export
        // failure.
        let sync_file = if let Some(export) = &gpu.export {
            let info = vk::SemaphoreGetFdInfoKHR::default()
                .handle_type(SYNC)
                .semaphore(slot.signal);
            // SAFETY: A signal operation on this exportable semaphore is
            // pending or complete. A successful nonnegative fd transfers
            // ownership to us.
            match unsafe { export.get_semaphore_fd(&info) } {
                // SAFETY: Vulkan transferred the new descriptor on success.
                Ok(fd) if fd >= 0 => Some(unsafe { OwnedFd::from_raw_fd(fd) }),
                Ok(_) => None,
                Err(err @ vk::Result::ERROR_DEVICE_LOST) => return Err(err.into()),
                Err(_) => {
                    // An unexported signal must never be signalled a second
                    // time.
                    self.reusable = false;
                    None
                }
            }
        } else {
            None
        };
        let submitted = Instant::now();
        Ok(Frame {
            target: plan.target,
            deadline: plan.deadline,
            timings: Timings {
                thread,
                prepare: recording - start,
                record: submitting - recording,
                submit: submitted - submitting,
                submitted,
            },
            slot: Rc::clone(&self.slot),
            sync_file,
            repaint,
        })
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if !self.flights.iter().any(|flight| flight.pending) {
            return;
        }
        // SAFETY: Last queue owner. Only a successful drain or terminal device
        // loss can certify completion of all submitted commands at once.
        let drained = unsafe { self.gpu.raw.device_wait_idle() };
        if matches!(
            self.gpu.track(drained.map_err(Error::from)),
            Ok(()) | Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ) {
            return;
        }
        // A live device can fail a global wait (e.g. host OOM). Obtain proof
        // separately for each outstanding submission without allocating.
        for flight in self.flights.iter_mut().filter(|f| f.pending) {
            // SAFETY: The flight owns the submitted fence, which cannot be
            // reset.
            let result = unsafe {
                self.gpu
                    .raw
                    .wait_for_fences(&[flight.slot.fence], true, u64::MAX)
            };
            match self.gpu.track(result.map_err(Error::from)) {
                Ok(()) => flight.pending = false,
                Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST)) => return,
                Err(_) => {}
            }
        }
        // A later wait on this queue may have completed earlier work even if
        // its own wait failed. Keep all flights until the final status pass:
        // terminal device loss on any fence also resolves the remaining ones.
        for flight in self.flights.iter_mut().filter(|f| f.pending) {
            // SAFETY: Shutdown owns each still-submitted fence exclusively.
            let result = unsafe { self.gpu.raw.get_fence_status(flight.slot.fence) };
            match self.gpu.track(result.map_err(Error::from)) {
                Ok(true) => flight.pending = false,
                Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST)) => return,
                Ok(false) | Err(_) => {}
            }
        }
        for flight in self.flights.drain(..).filter(|f| f.pending) {
            // No remaining owner can retry retirement after Drop. Preserve
            // this unresolved flight and its leases rather than free in use.
            std::mem::forget(flight);
        }
    }
}

impl Slot {
    fn reserve(&mut self, size: [u32; 2], behind: bool) -> Result<(), Error> {
        let gpu = &self.target.gpu;
        for image in std::iter::once(&mut self.scratch).chain(behind.then_some(&mut self.backdrop))
        {
            if image
                .as_ref()
                .is_none_or(|i| i.size[0] < size[0] || i.size[1] < size[1])
            {
                let capacity =
                    std::array::from_fn(|k| size[k].next_multiple_of(64).min(self.target.size[k]));
                *image = Some(Image::target(gpu, capacity, WORKING, true)?);
            }
        }
        Ok(())
    }

    fn new(gpu: &Rc<Gpu>, scene: &Scene<'_>) -> Result<Self, Error> {
        let plan = scene.plan;
        let blur = if scene.glass.is_some() {
            let size = plan.size.map(|n| n.div_ceil(2));
            Some([
                Image::target(gpu, size, WORKING, true)?,
                Image::target(gpu, size, WORKING, true)?,
            ])
        } else {
            None
        };
        let target = match scene.dest {
            Destination::CopyXrgb => Image::target(gpu, plan.size, BYTES, false)?,
            Destination::Linear => Image::target(gpu, plan.size, WORKING, false)?,
            Destination::Resolve { .. } => Image::target(gpu, plan.size, WORKING, true)?,
        };
        let readback = plan.readback.then(|| Readback::new(&target)).transpose()?;
        let mut resolve = None;
        let packed = if let Some(format) = scene.dest.format() {
            if scene.dest.color().is_some() {
                resolve = Some(Image::target(gpu, plan.size, format.vk(), false)?);
            }
            let readback = Readback::new(resolve.as_ref().unwrap_or(&target))?;
            Some(Packed { format, readback })
        } else {
            None
        };
        let mut slot = Self {
            target,
            resolve,
            readback,
            packed,
            blur,
            audience: scene.audience,
            identity: None,
            scratch: None,
            backdrop: None,
            pool: vk::CommandPool::null(),
            cmd: vk::CommandBuffer::null(),
            queries: vk::QueryPool::null(),
            commits: Vec::new(),
            fence: vk::Fence::null(),
            signal: vk::Semaphore::null(),
        };
        let raw = &gpu.raw;
        let pool = vk::CommandPoolCreateInfo::default().queue_family_index(gpu.family);
        // SAFETY: Device owns the graphics queue family. Partial initialization
        // is covered by Slot::drop, including command buffers owned by its
        // pool.
        unsafe {
            slot.pool = raw.create_command_pool(&pool, None)?;
            let allocation = vk::CommandBufferAllocateInfo::default()
                .command_pool(slot.pool)
                .command_buffer_count(1);
            slot.cmd = raw.allocate_command_buffers(&allocation)?[0];
            slot.fence = raw.create_fence(&vk::FenceCreateInfo::default(), None)?;
            if gpu.export.is_some() {
                let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(SYNC);
                slot.signal = raw.create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                    None,
                )?;
            }
            if gpu.timestamp_bits != 0 {
                let queries = vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(slot.query_count());
                slot.queries = raw.create_query_pool(&queries, None)?;
            }
        }
        Ok(slot)
    }

    pub fn query_count(&self) -> u32 {
        2 + u32::from(self.packed.is_some())
    }

    fn ready(&self) -> Result<bool, Error> {
        let gpu = &self.target.gpu;
        gpu.alive()?;
        // SAFETY: The fence is pinned by this slot until completion.
        gpu.track(unsafe { gpu.raw.get_fence_status(self.fence) }.map_err(Error::from))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let raw = &self.target.gpu.raw;
        // SAFETY: Only idle, failed or drained slots reach their last
        // reference.
        unsafe {
            raw.destroy_command_pool(self.pool, None);
            raw.destroy_fence(self.fence, None);
            raw.destroy_semaphore(self.signal, None);
            raw.destroy_query_pool(self.queries, None);
        }
    }
}

impl Frame {
    /// Physical LTRB output damage after composition and display adjustment.
    pub fn repaint(&self) -> [i32; 4] {
        self.repaint
    }

    /// Working image of an ordinary display, never a capture or mirror.
    /// Publish history only after presentation. A linear
    /// readback instead transitions the image to transfer source layout.
    pub fn history(&self) -> Option<History> {
        (self.slot.identity.is_some() && self.slot.readback.is_none()).then(|| History {
            slot: Rc::clone(&self.slot),
        })
    }

    /// Imported reads used by this frame. Metadata does not extend the lifetime
    /// of the corresponding leases beyond GPU retirement.
    pub fn commits(&self) -> &[Commit] {
        &self.slot.commits
    }

    /// For readiness registration only. Always check the authoritative fence
    /// after wakeup; a binary semaphore can signal slightly earlier.
    pub fn sync_file(&self) -> Option<BorrowedFd<'_>> {
        self.sync_file.as_ref().map(AsFd::as_fd)
    }

    pub fn is_ready(&self) -> Result<bool, Error> {
        self.slot.ready()
    }

    pub fn size(&self) -> [u32; 2] {
        self.slot.target.size
    }

    /// The pinned offscreen image, not a scanout framebuffer. Composition
    /// uses RGBA16F. [`Renderer::copy_xrgb`] uses R8G8B8A8_UINT with channels
    /// in B, G, R, X order so readback yields XRGB8888 bytes.
    pub fn image(&self) -> vk::Image {
        self.slot.target.handle
    }

    /// Row-major pixels once the GPU is done, if requested by the plan.
    pub fn pixels(&self) -> Result<Option<&[[f16; 4]]>, Error> {
        let Some(readback) = &self.slot.readback else {
            return Ok(None);
        };
        if !self.is_ready()? {
            return Ok(None);
        }
        // SAFETY: This frame's Rc pins the slot past the returned borrow; the
        // submitted copy and host memory dependency have completed.
        Ok(Some(unsafe { readback.pixels() }))
    }

    /// Tightly packed, top-to-bottom SDR (B, G, R, 255), in sRGB or the
    /// display profile's codes. Returns `None` before completion or for
    /// frames submitted without an SDR target.
    pub fn xrgb8888(&self) -> Result<Option<&[u8]>, Error> {
        self.bytes(Format::Xrgb8888)
    }

    /// Top-to-bottom full-range BT.2020 PQ, little-endian XR30 with X=3.
    /// `None` until completion or if no HDR10 destination was requested.
    pub fn xrgb2101010(&self) -> Result<Option<&[u8]>, Error> {
        self.bytes(Format::Xrgb2101010)
    }

    fn bytes(&self, format: Format) -> Result<Option<&[u8]>, Error> {
        let Some(packed) = self.slot.packed.as_ref().filter(|p| p.format == format) else {
            return Ok(None);
        };
        if !self.is_ready()? {
            return Ok(None);
        }
        // SAFETY: This frame pins the completed four-byte transfer and
        // host dependency. Every [u8; 4] bit pattern is valid.
        Ok(Some(unsafe { packed.readback.pixels() }.as_flattened()))
    }

    /// Copy a completed SDR frame into a mapped XRGB8888 dumb buffer. Stride
    /// is in bytes; row padding is untouched. `false` means still pending.
    pub fn copy_xrgb8888(&self, dst: &mut [u8], stride: u32) -> Result<bool, Error> {
        self.copy(Format::Xrgb8888, dst, stride)
    }

    /// As [`Self::copy_xrgb8888`], for a 10-bit HDR10 destination.
    pub fn copy_xrgb2101010(&self, dst: &mut [u8], stride: u32) -> Result<bool, Error> {
        self.copy(Format::Xrgb2101010, dst, stride)
    }

    fn copy(&self, format: Format, dst: &mut [u8], stride: u32) -> Result<bool, Error> {
        if self.slot.packed.as_ref().map(|p| p.format) != Some(format) {
            return Err(Error::InvalidLayout);
        }
        let layout = Layout {
            size: self.size(),
            format,
            offset: 0,
            stride,
        };
        layout.validate(dst.len() as u64)?;
        let Some(src) = self.bytes(format)? else {
            return Ok(false);
        };
        let row = layout.size[0] as usize * 4;
        if stride as usize == row {
            dst[..src.len()].copy_from_slice(src);
        } else {
            for (out, pixels) in dst.chunks_mut(stride as usize).zip(src.chunks_exact(row)) {
                out[..row].copy_from_slice(pixels);
            }
        }
        Ok(true)
    }

    /// Nonblocking GPU time for the complete command buffer, if supported.
    pub fn gpu_time(&self) -> Result<Option<Duration>, Error> {
        Ok(self.gpu_times()?.map(|(total, _)| total))
    }

    /// Inclusive GPU time and the packed readback portion in one nonblocking
    /// query. `None` until completion or if timestamps are unsupported. The
    /// second value excludes any linear readback and is absent when there
    /// was no packed transfer to host memory.
    pub fn gpu_times(&self) -> Result<Option<(Duration, Option<Duration>)>, Error> {
        let gpu = &self.slot.target.gpu;
        if gpu.timestamp_bits == 0 || !self.is_ready()? {
            return Ok(None);
        }
        let mut ticks = [0_u64; 3];
        let count = self.slot.query_count() as usize;
        // SAFETY: All recorded queries finished before this slot's fence and
        // no reset can occur while this frame exists. No WAIT flag is used.
        let result = unsafe {
            gpu.raw.get_query_pool_results(
                self.slot.queries,
                0,
                &mut ticks[..count],
                vk::QueryResultFlags::TYPE_64,
            )
        };
        gpu.track(result.map_err(Error::from))?;
        let mask = u64::MAX >> (64 - gpu.timestamp_bits);
        let elapsed = |start| {
            let delta = ticks[count - 1].wrapping_sub(start) & mask;
            Duration::from_nanos(
                (delta as f64 * f64::from(gpu.limits.timestamp_period)).round() as u64,
            )
        };
        Ok(Some((
            elapsed(ticks[0]),
            (count == 3).then(|| elapsed(ticks[1])),
        )))
    }
}
