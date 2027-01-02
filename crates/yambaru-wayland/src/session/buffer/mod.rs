//! Keep three clocks separate: explicit wl_surface.commit, application of a
//! synchronized tree, and availability of a detached, immutable GPU texture.
//! Smithay owns the Pixman path. On the GPU path only our leases may release
//! a client buffer; the displayed texture and feedback have independent lives.

mod dmabuf;
mod fence;
mod geometry;
mod stack;
mod syncobj;
mod upload;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::poll_fn;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

pub(super) use dmabuf::shm_formats;
pub(super) use geometry::{
    bbox, geometry, has_explicit_geometry, mapped, prepare_projection, projected_geometry,
    projected_view, view,
};
use smithay::backend::renderer::utils::{SurfaceView, on_commit_buffer_handler};
use smithay::utils::{Logical, Rectangle, Transform};
use smithay::wayland::compositor::{
    BufferAssignment, Cacheable, Damage, RegionAttributes, SurfaceAttributes, SurfaceData,
    TraversalAction, with_states, with_surface_tree_downward,
};
pub(super) use stack::with_tree;
#[cfg(test)]
pub(super) use tests::{hold_acquire, plane};
use upload::{Content, Job, Releases};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::WpImageDescriptionInfoV1;
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_callback::WlCallback;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DisplayHandle, Resource, Weak};
use yambaru_color::Color;
use yambaru_render::lease::{Commit, Read};
use yambaru_render::{Layout, Renderer};

use super::input::Regions;
use super::presentation::{Feedback, Wake};
use super::{REFRESH, State, color, tearing};

#[derive(Default)]
pub(super) struct Buffers {
    gpu: Option<Box<Gpu>>,
    software_bound: bool,
}

/// The original client plane, not the tightly packed texture snapshot.
/// Keep the read until scanout has been replaced or disabled.
#[derive(Debug)]
pub(super) struct Plane {
    pub read: Read,
    pub layout: Layout,
}

struct Gpu {
    display: DisplayHandle,
    renderer: Renderer,
    epoch: u64,
    generation: u64,
    global: Option<GlobalId>,
    colors: Option<[GlobalId; 2]>,
    information: Vec<WpImageDescriptionInfoV1>,
    fences: Option<GlobalId>,
    timelines: syncobj::Timelines,
    releases: Rc<Releases>,
    surfaces: BTreeMap<u64, Weak<WlSurface>>,
    batches: BTreeMap<u64, Batch>,
    jobs: Vec<Job>,
}

/// A new commit without an attach gets a fresh feedback identity while
/// continuing to name the same immutable content.
#[derive(Clone)]
pub(super) struct Sample {
    pub commit: Commit,
    pub damage_base: Option<u64>,
    tearing: bool,
    pub feedback: Option<Feedback>,
    pub content: Rc<Content>,
    pub color: Color,
    pub damage: Rc<Vec<Damage>>,
    pub view: SurfaceView,
    pub scale: i32,
    pub transform: Transform,
    pub regions: Regions,
    pub opaque: Option<RegionAttributes>,
    pub geometry: Option<Rectangle<i32, Logical>>,
}

impl Sample {
    fn follows(&self, previous: &Self) -> bool {
        previous.commit.serial + 1 == self.commit.serial
            && previous.view == self.view
            && previous.transform == self.transform
            && previous.scale == self.scale
    }
}

/// Sendable marker follows Smithay's actual transaction, including the
/// implicit re-commit of synchronized children. The payload stays local.
#[derive(Default)]
struct Submitted(bool);

impl Cacheable for Submitted {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, current: &mut Self, _: &DisplayHandle) {
        current.0 |= self.0;
    }
}

struct Update {
    commit: Commit,
    tearing: bool,
    color: Color,
    damage: Vec<Damage>,
    content: Option<Rc<Content>>,
    feedback: Option<Feedback>,
    callbacks: Vec<WlCallback>,
}

struct Pending {
    root: u64,
    stack: stack::Stack,
    sample: Option<Sample>,
    callbacks: Vec<WlCallback>,
}

#[derive(Default)]
struct Slot {
    generation: u64,
    serial: u64,
    unchanged_since: Option<u64>,
    mapped_at: u64,
    attached: bool,
    stack: stack::Stack,
    queued: Option<Update>,
    pending: Option<Pending>,
    current: Option<Sample>,
}

type Local = RefCell<Slot>;

// The first applied commit of a mapping. A null commit followed by an
// immediate reattach must not restore the previous overlay's authority.
pub(super) fn mapping(data: &SurfaceData) -> Option<u64> {
    let slot = data.data_map.get::<Local>()?.borrow();
    slot.current.as_ref().map(|_| slot.mapped_at)
}

pub(super) fn regions(data: &SurfaceData) -> Regions {
    if let Some(slot) = data.data_map.get::<Local>()
        && let Some(sample) = &slot.borrow().current
    {
        return sample.regions.clone();
    }
    Regions::current(data)
}

/// A new commit can reuse the same content with a different hint.
pub(super) fn primary(data: &SurfaceData) -> Option<(Commit, bool)> {
    let slot = data.data_map.get::<Local>()?.borrow();
    let sample = slot.current.as_ref()?;
    Some((sample.commit, sample.tearing))
}

pub(super) fn sample(data: &SurfaceData) -> Option<Sample> {
    data.data_map.get::<Local>()?.borrow().current.clone()
}

/// Submission tokens are independent clones. Do not discard a newer update
/// after a previous frame's target disappears.
pub(super) fn discard(data: &SurfaceData, id: Commit) {
    if let Some(slot) = data.data_map.get::<Local>()
        && let Some(sample) = &mut slot.borrow_mut().current
        && sample.commit == id
    {
        sample.feedback = None;
    }
}

pub(super) fn discard_tree(root: &WlSurface) {
    with_surface_tree_downward(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, data, _| {
            if let Some(slot) = data.data_map.get::<Local>() {
                let mut slot = slot.borrow_mut();
                if let Some(sample) = &mut slot.current {
                    sample.feedback = None;
                }
                if let Some(pending) = &mut slot.pending
                    && let Some(sample) = &mut pending.sample
                {
                    sample.feedback = None;
                }
            }
        },
        |_, _, _| true,
    );
}

/// XDG validates previously committed attachments, not render visibility.
pub(super) fn attached(surface: &WlSurface) -> bool {
    with_states(surface, |data| {
        data.data_map
            .get::<Local>()
            .map_or_else(|| view(data).is_some(), |slot| slot.borrow().attached)
    })
}

impl Slot {
    fn publish(&mut self, mut sample: Option<Sample>) {
        if let Some(next) = &mut sample {
            if self.current.is_none() {
                self.mapped_at = next.commit.serial;
            }
            // A failed or coalesced commit can hide a different projection
            // or attachment. Only bridge an uninterrupted run of unchanged
            // views of the same immutable pixels.
            if !self.current.as_ref().is_some_and(|old| next.follows(old)) {
                self.unchanged_since = None;
            }
            if next.content.id == next.commit {
                next.damage_base = self.unchanged_since.replace(next.commit.serial);
            } else if !next.damage.is_empty() {
                self.unchanged_since = None;
            }
        }
        self.current = sample;
    }

    fn content(&self) -> Option<Rc<Content>> {
        if let Some(queued) = &self.queued {
            return queued.content.clone();
        }
        let sample = match &self.pending {
            Some(pending) => pending.sample.as_ref(),
            None => self.current.as_ref(),
        }?;
        Some(sample.content.clone())
    }

    fn apply(&mut self, root: u64, data: &SurfaceData) {
        let Some(mut update) = self.queued.take() else {
            return;
        };
        // A newer transaction can displace a batch that never became
        // drawable. Keep its invalidations but not its source description.
        if let Some(old) = self.pending.take() {
            let mut callbacks = old.callbacks;
            callbacks.append(&mut update.callbacks);
            update.callbacks = callbacks;
            if let Some(sample) = old.sample {
                let mut damage =
                    Rc::try_unwrap(sample.damage).expect("unpublished sample is private");
                damage.append(&mut update.damage);
                update.damage = damage;
            }
        }
        let callbacks = std::mem::take(&mut update.callbacks);
        let sample = geometry::build(data, update);
        self.pending = Some(Pending {
            root,
            stack: stack::Stack::default(),
            sample,
            callbacks,
        });
    }
}

/// An upload may fail for the root while synchronized descendants still
/// change. In that case keep the root's previous pixels and role state.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Root {
    Applied,
    Retained,
}

// Only one already mapped surface with no child stack may skip layout.
// A root still has role state to publish before the shell can decide.
pub(super) enum Publication {
    Role(Root),
    Pixels,
    /// A callback for exactly the preceding surface serial.
    Frame(u64),
}

impl Publication {
    pub(super) fn root(&self) -> Root {
        match self {
            Self::Role(root) => *root,
            Self::Pixels | Self::Frame(_) => Root::Applied,
        }
    }
}

fn same_region(a: &Option<RegionAttributes>, b: &Option<RegionAttributes>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let key = |(op, rect): &(_, _)| (std::mem::discriminant(op), *rect);
            a.rects.iter().map(key).eq(b.rects.iter().map(key))
        }
        _ => false,
    }
}

impl Pending {
    fn leaf(&self, slot: &Slot) -> Option<Publication> {
        let previous = slot.current.as_ref()?;
        let next = self.sample.as_ref()?;
        if !self.stack.is_empty()
            || !slot.stack.is_empty()
            || !next.follows(previous)
            || next.content.layout.size != previous.content.layout.size
            || next.content.layout.format != previous.content.layout.format
            || next.color != previous.color
            || next.geometry != previous.geometry
            || next.tearing != previous.tearing
            || !next.regions.same_constraint(&previous.regions)
            || !same_region(&next.regions.input, &previous.regions.input)
            || !same_region(&next.opaque, &previous.opaque)
        {
            return None;
        }
        if next.content.id == next.commit {
            return Some(Publication::Pixels);
        }
        // Never move presentation feedback or a new attachment onto a
        // frame sampled earlier. Only extend the pacing watermark.
        (!self.callbacks.is_empty()
            && next.damage.is_empty()
            && next.feedback.is_none()
            && Rc::ptr_eq(&next.content, &previous.content))
        .then_some(Publication::Frame(previous.commit.serial))
    }
}

struct Batch {
    root: Weak<WlSurface>,
    members: Vec<Weak<WlSurface>>,
}

impl Batch {
    fn visit(&self, root: u64, mut visit: impl FnMut(&Rc<Content>)) {
        for member in &self.members {
            if let Ok(surface) = member.upgrade() {
                with_states(&surface, |data| {
                    let slot = data.data_map.get::<Local>().unwrap().borrow();
                    if let Some(pending) = &slot.pending
                        && pending.root == root
                        && let Some(sample) = &pending.sample
                    {
                        visit(&sample.content);
                    }
                });
            }
        }
    }

    fn publish(self, root: u64) -> Publication {
        let single = self.members.len() == 1;
        let mut change = Publication::Role(Root::Applied);
        for member in self.members {
            let Ok(surface) = member.upgrade() else {
                continue;
            };
            with_states(&surface, |data| {
                let mut slot = data.data_map.get::<Local>().unwrap().borrow_mut();
                let Some(mut pending) = slot.pending.take_if(|pending| pending.root == root) else {
                    return;
                };
                if pending
                    .sample
                    .as_ref()
                    .is_some_and(|sample| sample.content.failed())
                {
                    if slot.generation == root {
                        change = Publication::Role(Root::Retained);
                    }
                } else {
                    if single
                        && slot.generation == root
                        && let Some(leaf) = pending.leaf(&slot)
                    {
                        change = leaf;
                    }
                    pending.stack.publish();
                    slot.stack = pending.stack;
                    slot.publish(pending.sample);
                }
                data.cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .append(&mut pending.callbacks);
            });
        }
        change
    }
}

impl Gpu {
    fn current(&self, id: Commit) -> bool {
        let Some(surface) = self
            .surfaces
            .get(&id.generation)
            .and_then(|s| s.upgrade().ok())
        else {
            return false;
        };
        with_states(&surface, |data| {
            let slot = data.data_map.get::<Local>().unwrap().borrow();
            slot.current
                .as_ref()
                .is_some_and(|sample| sample.commit == id)
        })
    }
}

impl Buffers {
    pub fn new(
        display: &DisplayHandle,
        epoch: u64,
        renderer: Renderer,
        device: Option<Rc<OwnedFd>>,
    ) -> Self {
        let global = dmabuf::register(display, &renderer);
        let fences = global.as_ref().map(|_| fence::register(display));
        let mut buffers = Self {
            software_bound: false,
            gpu: Some(Box::new(Gpu {
                display: display.clone(),
                renderer,
                epoch,
                generation: 0,
                global,
                colors: Some(color::register(display)),
                information: Vec::new(),
                fences,
                timelines: syncobj::Timelines::default(),
                releases: Rc::default(),
                surfaces: BTreeMap::new(),
                batches: BTreeMap::new(),
                jobs: Vec::new(),
            })),
        };
        buffers.set_device(display, device);
        buffers
    }

    pub(super) fn accelerated(&self) -> bool {
        self.gpu.is_some()
    }

    fn gpu_mut(&mut self) -> &mut Gpu {
        self.gpu
            .as_deref_mut()
            .expect("the Vulkan target is active")
    }

    pub(super) fn check_releases(&self) -> io::Result<()> {
        self.gpu.as_ref().map_or(Ok(()), |gpu| gpu.releases.check())
    }

    pub fn renderer(&mut self) -> &mut Renderer {
        &mut self.gpu_mut().renderer
    }

    /// Only a timeline-capable device matching the active renderer is provided.
    /// Existing points retain their own DRM handle through hotplug and VT loss.
    pub fn set_device(&mut self, display: &DisplayHandle, device: Option<Rc<OwnedFd>>) {
        if let Some(gpu) = &mut self.gpu
            && gpu.global.is_some()
        {
            gpu.renderer
                .set_client_device(device.as_ref().map(|fd| fd.as_fd()));
            gpu.timelines.set_device(display, device);
        }
    }

    /// An early configure round trip needs no renderer. A committed SHM
    /// attachment pins Smithay, even before a synchronized parent flush.
    pub(super) fn software_bound(&self) -> bool {
        self.software_bound
    }

    /// Called exactly once for each explicit commit, never on tree flushes.
    pub fn stage(&mut self, surface: &WlSurface) -> bool {
        let Some(gpu) = &mut self.gpu else {
            if !self.software_bound {
                self.software_bound = with_states(surface, |data| {
                    matches!(
                        data.cached_state
                            .get::<SurfaceAttributes>()
                            .pending()
                            .buffer,
                        Some(BufferAssignment::NewBuffer(_))
                    )
                });
            }
            return true;
        };
        with_states(surface, |data| {
            let mut slot = data
                .data_map
                .get_or_insert(|| {
                    gpu.generation += 1;
                    gpu.surfaces.insert(gpu.generation, surface.downgrade());
                    RefCell::new(Slot {
                        generation: gpu.generation,
                        ..Slot::default()
                    })
                })
                .borrow_mut();
            slot.serial += 1;
            let commit = Commit {
                epoch: gpu.epoch,
                surface: u64::from(surface.id().protocol_id()),
                generation: slot.generation,
                serial: slot.serial,
            };
            let mut attrs = data.cached_state.get::<SurfaceAttributes>();
            let attrs = attrs.pending();
            let assignment = attrs.buffer.take();
            let attached = match assignment {
                Some(BufferAssignment::NewBuffer(_)) => true,
                Some(BufferAssignment::Removed) => false,
                None => slot.attached,
            };
            let Some(color) = color::commit(data, attached) else {
                return false;
            };
            let Ok(points) = syncobj::take(data, assignment.as_ref()) else {
                return false;
            };
            let Ok(fences) = fence::take(data, assignment.as_ref()) else {
                return false;
            };
            slot.attached = attached;
            let content = match assignment {
                Some(BufferAssignment::NewBuffer(buffer)) => {
                    gpu.releases
                        .attach(&gpu.renderer, commit, buffer, points, fences)
                }
                Some(BufferAssignment::Removed) => None,
                None => slot.content(),
            };
            let (mut callbacks, mut damage) = slot
                .queued
                .take()
                .map(|old| (old.callbacks, old.damage))
                .unwrap_or_default();
            callbacks.append(&mut attrs.frame_callbacks);
            damage.append(&mut attrs.damage);
            slot.queued = Some(Update {
                commit,
                tearing: tearing::requested(data),
                color,
                damage,
                content,
                callbacks,
                feedback: Feedback::capture(data),
            });
            data.cached_state.get::<Submitted>().pending().0 = true;
            true
        })
    }

    /// Called after Smithay has applied the root and all synchronized children.
    /// None defers role handling until dispatch returns this root. A
    /// detach must take effect before the next client request.
    pub fn apply(&mut self, surface: &WlSurface) -> Option<Publication> {
        let Some(gpu) = &mut self.gpu else {
            on_commit_buffer_handler::<State>(surface);
            return Some(Publication::Role(Root::Applied));
        };
        let Some(root) = with_states(surface, |data| {
            data.data_map
                .get::<Local>()
                .map(|slot| slot.borrow().generation)
        }) else {
            return Some(Publication::Role(Root::Applied));
        };
        let mut deferred = false;
        let mut unmapped = false;
        let mut batch = Batch {
            root: surface.downgrade(),
            members: Vec::new(),
        };
        with_surface_tree_downward(
            surface,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |child, data, _| {
                let Some(slot) = data.data_map.get::<Local>() else {
                    return;
                };
                let mut slot = slot.borrow_mut();
                if std::mem::take(&mut data.cached_state.get::<Submitted>().current().0) {
                    slot.apply(root, data);
                }
                if let Some(pending) = &slot.pending
                    && pending.root == root
                {
                    if let Some(sample) = &pending.sample {
                        deferred |= sample.content.pending();
                    } else if child == surface {
                        unmapped = true;
                    }
                    batch.members.push(child.downgrade());
                }
            },
            |_, _, _| true,
        );
        for member in &batch.members {
            if let Ok(parent) = member.upgrade() {
                let stack = stack::Stack::capture(&parent);
                with_states(&parent, |data| {
                    let mut slot = data.data_map.get::<Local>().unwrap().borrow_mut();
                    slot.pending.as_mut().unwrap().stack = stack;
                });
            }
        }
        if deferred {
            if unmapped {
                with_states(surface, |data| {
                    data.data_map.get::<Local>().unwrap().borrow_mut().current = None;
                });
            }
            gpu.batches.insert(root, batch);
            unmapped.then_some(Publication::Role(Root::Applied))
        } else {
            gpu.batches.remove(&root);
            Some(batch.publish(root))
        }
    }

    pub fn unparented(&self, surface: &WlSurface) {
        if self.gpu.is_none() {
            return;
        }
        // A synchronized commit waiting for its parent can no longer apply.
        // Detach from issued jobs without dropping their renderer-owned Read.
        with_surface_tree_downward(
            surface,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |_, data, _| {
                if let Some(slot) = data.data_map.get::<Local>() {
                    let mut slot = slot.borrow_mut();
                    slot.queued = None;
                    slot.pending = None;
                    if let Some(sample) = &mut slot.current {
                        sample.feedback = None;
                    }
                }
            },
            |_, _, _| true,
        );
    }

    pub fn destroyed(&mut self, surface: &WlSurface) {
        self.unparented(surface);
        let Some(gpu) = &mut self.gpu else { return };
        color::forget(surface);
        with_states(surface, |data| {
            if let Some(slot) = data.data_map.get::<Local>() {
                let old = slot.take();
                gpu.surfaces.remove(&old.generation);
            }
        });
    }

    pub fn deadline(&self) -> Option<Instant> {
        let gpu = self.gpu.as_ref()?;
        let mut next = None;
        for (&root, batch) in &gpu.batches {
            batch.visit(root, |content| {
                if let Some(time) = content.deadline() {
                    next = Some(next.map_or(time, |old: Instant| old.min(time)));
                }
            });
        }
        next
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(gpu) = &self.gpu else {
            return Poll::Pending;
        };
        for job in &gpu.jobs {
            if job.poll_ready(cx).is_ready() {
                return Poll::Ready(Ok(()));
            }
        }
        if gpu.renderer.poll_copy_release(cx).is_ready() {
            return Poll::Ready(Ok(()));
        }
        let mut ready = Poll::Pending;
        for (&root, batch) in &gpu.batches {
            batch.visit(root, |content| {
                if ready.is_pending() {
                    ready = content.poll_ready(cx);
                }
            });
        }
        ready
    }

    // `done` destroys the new resource. The system backend installs child
    // data only after the constructor returns, so a destructor event inside
    // that callback would free its slot before initialization completes.
    pub(super) fn finish_information(&mut self, information: WpImageDescriptionInfoV1) {
        self.gpu_mut().information.push(information);
    }

    /// Report completed transactions, including retained roots whose
    /// pending role state must be discarded.
    pub fn dispatch(
        &mut self,
        mut planes: Option<&mut Vec<Plane>>,
    ) -> io::Result<Vec<(WlSurface, Publication)>> {
        let Some(gpu) = &mut self.gpu else {
            return Ok(Vec::new());
        };
        let first = planes.as_ref().map_or(0, |planes| planes.len());
        let result = Self::upload(gpu, planes.as_deref_mut());
        // A completed copy may still be waiting for a synchronized sibling,
        // or a newer commit may already be reusing its texture.
        if let Some(planes) = planes.as_deref_mut() {
            for index in (first..planes.len()).rev() {
                let id = planes[index].read.commit();
                if result.is_err() || !gpu.current(id) {
                    planes.swap_remove(index);
                }
            }
        }
        let changed = result?;
        if let Err(error) = gpu.releases.check() {
            if let Some(planes) = planes {
                planes.truncate(first)
            }
            return Err(error);
        }
        Ok(changed)
    }

    fn upload(
        gpu: &mut Gpu,
        mut planes: Option<&mut Vec<Plane>>,
    ) -> io::Result<Vec<(WlSurface, Publication)>> {
        let mut changed = Vec::new();
        for info in gpu.information.drain(..) {
            if info.is_alive() {
                info.done();
            }
        }
        // A failed read can finish reaping after its worker has returned.
        gpu.renderer.retire_copies();
        for index in (0..gpu.jobs.len()).rev() {
            if gpu.jobs[index].finished() {
                gpu.jobs
                    .swap_remove(index)
                    .finish(&gpu.renderer, planes.as_deref_mut())?;
            }
        }
        let mut result = Ok(());
        for (root, batch) in gpu.batches.extract_if(.., |&root, batch| {
            let mut complete = true;
            batch.visit(root, |content| {
                if result.is_ok() {
                    result = content.start(&gpu.renderer, &mut gpu.jobs, planes.is_some());
                }
                complete &= !content.pending();
            });
            complete
        }) {
            let surface = batch.root.upgrade();
            let change = batch.publish(root);
            if let Ok(surface) = surface {
                changed.push((surface, change));
            }
        }
        result?;
        Ok(changed)
    }

    /// Terminal shutdown: stop admissions, abandon unread commits, then join
    /// every issued copy. Cancelling this wait leaves all handles in place.
    pub async fn drain(&mut self) -> io::Result<()> {
        let Some(gpu) = &mut self.gpu else {
            return Ok(());
        };
        if let Some(global) = gpu.global.take() {
            gpu.display.disable_global::<State>(global);
        }
        if let Some(global) = gpu.fences.take() {
            gpu.display.disable_global::<State>(global);
        }
        if let Some(colors) = gpu.colors.take() {
            for global in colors {
                gpu.display.disable_global::<State>(global);
            }
        }
        gpu.renderer.set_client_device(None);
        gpu.timelines.set_device(&gpu.display, None);
        gpu.batches.clear();
        for surface in gpu
            .surfaces
            .values()
            .filter_map(|surface| surface.upgrade().ok())
        {
            with_states(&surface, |data| {
                drop(data.data_map.get::<Local>().unwrap().take())
            });
        }
        gpu.surfaces.clear();
        if gpu.jobs.is_empty() && gpu.renderer.retire_copies() == 0 {
            return gpu.releases.check();
        }
        let mut failure = None;
        // Retire reads independently of join results. A canceled transfer
        // may still be inside the driver, and one stalled importer must not
        // prevent another surface's confirmed release before the final flush.
        let retired = poll_fn(|cx| {
            loop {
                let pending = gpu.renderer.retire_copies();
                if let Some(index) = gpu
                    .jobs
                    .iter()
                    .position(|job| job.poll_ready(cx).is_ready())
                {
                    let job = gpu.jobs.swap_remove(index);
                    if let Err(error) = job.finish(&gpu.renderer, None) {
                        failure.get_or_insert(error);
                    }
                    continue;
                }
                if pending == 0 && gpu.jobs.is_empty() {
                    return Poll::Ready(());
                }
                std::task::ready!(gpu.renderer.poll_copy_release(cx));
            }
        });
        // On timeout the worker pins its device. Renderer teardown cannot
        // signal reuse for a read whose completion has not been established.
        if compio::time::timeout(Duration::from_secs(1), retired)
            .await
            .is_err()
        {
            gpu.renderer.cancel_transfers();
            gpu.jobs.clear();
            gpu.renderer.retire_copies();
            return Err(io::ErrorKind::TimedOut.into());
        }
        failure.map_or(Ok(()), Err).and(gpu.releases.check())
    }
}
