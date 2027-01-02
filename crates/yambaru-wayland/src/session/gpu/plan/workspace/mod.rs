//! One plan per real submission. Only a matching flip promotes the sampled
//! pose, immutable source copies and the renderer's prior working image.

use std::borrow::Cow;
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::reexports::pixman::Region32;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_color::{Calibration, Kind, Target as Destination};
use yambaru_core::geometry::Magnification;
use yambaru_kms::FlipMode;
use yambaru_render::{
    Damage, DisplayCalibration, Draw, Error, Format, Frame, History, Layout, Plan, Renderer,
    Target, Texture, Window, WindowScene,
};

use super::{
    Head, Image, Opacity, Pass, Pixels, Sample, Scene, Share, State, opaque_region, panel,
    union_rect,
};
use crate::session::cast;
use crate::session::workspaces::Hud;

mod damage;
mod layers;
mod pages;
mod primary;
mod privacy;

use layers::{Body, Fill};
pub(in crate::session::gpu) use privacy::Evidence;

#[derive(Default)]
enum Request {
    #[default]
    Idle,
    Pixels,
    Scene,
}

#[derive(Default)]
pub(in crate::session::gpu) struct Workspace {
    shown: Option<Receipt>,
    presented: Duration,
    pending: Option<Receipt>,
    rendering: Option<Receipt>,
    tick: Option<Instant>,
    barrier: Option<Instant>,
    request: Request,
    handoff: primary::Handoff,
    leaves: Vec<WlSurface>,
}

impl Workspace {
    pub fn request(&mut self, barrier: Option<Instant>) {
        self.barrier = barrier;
        self.request = Request::Scene;
    }

    pub fn request_pixels(&mut self, barrier: Option<Instant>) {
        if !self.waiting() {
            self.barrier = barrier;
            self.request = Request::Pixels;
        }
    }

    pub fn waiting(&self) -> bool {
        !matches!(self.request, Request::Idle)
    }

    pub fn pixels_only(&self) -> bool {
        matches!(self.request, Request::Pixels)
    }

    // An accepted flip or its prepared successor can already include the
    // erase. Do not keep replacing that successor because the cursor is
    // still visible in the older, confirmed picture.
    pub fn has_cursor(&self) -> bool {
        self.rendering
            .as_ref()
            .or(self.pending.as_ref())
            .or(self.shown.as_ref())
            .is_some_and(Receipt::has_cursor)
    }

    pub fn mirror_changed(&self, epoch: u64) -> bool {
        self.pending
            .as_ref()
            .or(self.shown.as_ref())
            .is_some_and(|receipt| receipt.mirror_epoch != epoch)
    }

    pub fn admitted(&mut self) {
        self.barrier = None;
        self.request = Request::Idle;
    }

    pub fn deadline(&self, queued: Option<Instant>, due: bool) -> Option<Instant> {
        // The configure cohort may gate a new plan, never a fence, KMS
        // retry or flip already in progress.
        let next = match (queued, self.barrier) {
            (Some(at), Some(barrier)) if due && !self.copy_requested() => Some(at.max(barrier)),
            _ => queued,
        };
        next.into_iter().chain(self.tick).min()
    }

    pub fn blocked(&self, now: Instant) -> bool {
        !self.copy_requested() && self.barrier.is_some_and(|at| at > now)
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        self.tick.take_if(|at| *at <= now).is_some()
    }

    pub fn reject(&mut self) {
        self.handoff = primary::Handoff::Idle;
        self.pending = None;
    }

    pub fn exchange(&mut self) {
        std::mem::swap(&mut self.pending, &mut self.rendering);
    }

    pub fn invalidate(&mut self) {
        for receipt in self
            .shown
            .iter_mut()
            .chain(&mut self.pending)
            .chain(&mut self.rendering)
        {
            receipt.current = false;
            receipt.history = None;
            receipt.pages.clear();
        }
    }

    pub fn confirm(&mut self, next: Option<Instant>, presented: Duration) {
        self.shown = self.pending.take();
        self.presented = presented;
        self.tick = next;
    }

    #[cfg(feature = "test-input")]
    pub fn repaint(&self) -> Option<[i32; 4]> {
        Some(self.shown.as_ref()?.repaint)
    }
}

struct Upload {
    hud: Hud,
    texture: Texture,
}

impl Upload {
    fn draw(&self) -> Draw<'_> {
        Draw {
            overlay: true,
            ..Draw::new(&self.texture, self.hud.origin)
        }
    }
}

// Record the submitted display transform, not the configuration at flip time.
#[derive(PartialEq)]
struct Resolve {
    destination: Destination,
    calibration: Option<Calibration>,
}

impl Resolve {
    fn new(destination: Destination, calibration: Option<&DisplayCalibration>) -> Self {
        Self {
            destination,
            calibration: calibration.map(|prepared| prepared.profile().clone()),
        }
    }

    fn unadjusted(&self) -> bool {
        self.destination == Destination::SDR && self.calibration.is_none()
    }
}

struct Receipt {
    frame: u64,
    mirror_epoch: u64,
    scene: Scene,
    // Shell textures live only through the display submission. Keep only
    // the exact ordering, commit and destination for the next damage pass.
    shell: Image,
    below: usize,
    windows: Vec<Window>,
    pages: Vec<pages::Page>,
    bodies: Vec<Body>,
    fills: Vec<Fill>,
    hud: Option<Rc<Upload>>,
    dialog: bool,
    foreground: usize,
    cursor: usize,
    passive: bool,
    indicator: Option<(cast::Frame, Rc<Texture>)>,
    picker: Option<(cast::Mark, Rc<Texture>)>,
    clock: Option<f32>,
    history: Option<History>,
    direct: bool,
    resolve: Resolve,
    current: bool,
    #[cfg(feature = "test-input")]
    repaint: [i32; 4],
}

enum Content<'a> {
    Display(
        &'a Scene,
        Magnification,
        Option<&'a yambaru_render::Scanout>,
    ),
    Capture(&'a [bool]),
    Shared(&'a [bool], Share<'a>, Cow<'a, [Window]>),
}

impl Head {
    pub(super) fn compose_workspace(
        &mut self,
        state: &mut State,
        target: Target,
        deadline: Instant,
        cursor: &Texture,
        clock: Option<f32>,
        display: super::Display<'_>,
    ) -> Result<(), Error> {
        let start = Instant::now();
        let offer = self.offer.take();
        let mut queued = std::mem::take(&mut state.head(self.id).queued);
        state.stage_workspace(self.id, &mut queued);
        queued.lock = Some(state.lock_frame(self.id));
        let grant = state.cast_frame(self.id);
        queued.cast = grant.map(cast::Indicator::Active);
        let mut scene = self.scene(false);
        let mut shell = self.scene(true);
        let calibration = self
            .calibration
            .as_ref()
            .filter(|_| self.destination.kind() == Kind::Sdr);
        let workspace = self.workspace.as_mut().unwrap();
        let previous = workspace.shown.as_ref();
        let origin = state
            .space
            .output_geometry(&self.output)
            .unwrap()
            .loc
            .to_f64();
        let plan = queued.workspace.as_deref_mut().unwrap();
        let passive = plan.passive();
        if passive {
            // Navigation previews do not enter surfaces or change output
            // preferences. Retain the canonical membership through the flip.
            shell.members = scene.members.take();
        }
        let mut solid = |prior: Option<&Rc<Texture>>, color: u32| -> Result<Rc<Texture>, Error> {
            if let Some(prior) = prior {
                return Ok(prior.clone());
            }
            Ok(Rc::new(state.buffers.renderer().upload(
                Layout {
                    size: [1, 1],
                    stride: 4,
                    offset: 0,
                    format: Format::Xrgb8888,
                },
                &color.to_le_bytes(),
            )?))
        };
        let indicator = if let Some(frame) = grant {
            let old = previous.and_then(|p| p.indicator.as_ref());
            Some((frame, solid(old.map(|(_, red)| red), 0xffff001f)?))
        } else {
            None
        };
        let picker = if let Some(mark) = plan.picker() {
            let old = previous.and_then(|p| p.picker.as_ref());
            Some((mark, solid(old.map(|(_, ink)| ink), cast::Mark::INK)?))
        } else {
            None
        };
        let mut next = Receipt {
            frame: target.frame,
            mirror_epoch: state.mirror_epoch(self.id),
            scene,
            shell: Image::default(),
            below: 0,
            windows: Vec::new(),
            pages: Vec::new(),
            bodies: Vec::new(),
            fills: Vec::new(),
            hud: None,
            dialog: plan.dialog(),
            foreground: 0,
            cursor: 0,
            passive,
            indicator,
            picker,
            clock,
            history: None,
            direct: false,
            resolve: Resolve::new(self.destination, calibration),
            current: true,
            #[cfg(feature = "test-input")]
            repaint: [0; 4],
        };
        next.layers(state, origin, plan, &mut queued.layers, previous)?;
        plan.retain_copies(|lifetime| next.bodies.iter().any(|body| body.lifetime == lifetime));
        plan.accepted(&queued.layers);
        if let Some(hud) = state.workspace_hud(self.id, &self.output, plan)? {
            next.hud = Some(match previous.and_then(|p| p.hud.as_ref()) {
                Some(prior) if prior.hud == hud => prior.clone(),
                _ => {
                    let layout = Layout {
                        size: hud.size,
                        stride: hud.stride,
                        offset: 0,
                        format: Format::Argb8888,
                    };
                    let texture = state.buffers.renderer().upload(layout, hud.pixels())?;
                    Rc::new(Upload { hud, texture })
                }
            });
        }
        // Only an accepted owner sample can hide ordinary top panels.
        if !state.locked() {
            if !passive {
                shell.members = next.scene.members.take();
            }
            shell.shell(state, self.id, origin, &mut queued);
            next.below = shell.overlays;
            if !passive {
                next.scene.members = shell.members.take();
            }
        }
        next.foreground = next.scene.samples.len();
        if !passive {
            queued.pace_layers(self.id, state.control());
        }
        next.cursor = Self::overlays(
            state,
            &mut next.scene,
            &mut queued,
            origin,
            true,
            Some(&mut workspace.leaves),
        );
        // Smithay locks the node and its ancestors during traversal. Resolve
        // the paths only after leaving those callbacks, in submitted order.
        let overlays = &next.scene.image.surfaces[next.foreground..];
        for ((commit, _), surface) in overlays.iter().zip(workspace.leaves.drain(..)) {
            self.members.track(commit.generation, &surface);
        }
        if next
            .scene
            .samples
            .iter()
            .chain(&shell.samples)
            .any(|sample| !sample.texture.is_owned())
        {
            // All client images must have left producer ownership before
            // publication. Never turn an import/lease into a close snapshot.
            return Err(Error::InvalidDmaBuf);
        }
        let plan = queued.workspace.as_ref().unwrap();
        // A permission interval starts with a real presentation, even if
        // the desktop and any sharing indicator look exactly as before.
        // While composing ahead, the exchanged receipt is the predecessor
        // for pixel repair only. Snapshots and policy still use `shown`.
        let prior = workspace.rendering.as_ref().or(previous).filter(|p| {
            p.current
                && p.mirror_epoch == next.mirror_epoch
                && p.indicator.as_ref().map(|(frame, _)| *frame) == grant
        });
        let rect = prior.and_then(|old| next.damage(old, plan.damage(), &shell.image));
        // A new commit may carry callbacks, feedback or input regions even
        // if it kept the old texture. It still needs a real presentation.
        if rect.is_none()
            && self.queue.submitted().is_none()
            && !self.scanout_requested
            // Display-only transforms need a resolve, not a redraw of the
            // linear image. Compare the last *presented* transforms.
            && prior.is_some_and(|old| {
                old.resolve == next.resolve
                    && old.scene.image.surfaces == next.scene.image.surfaces
            })
            && !plan.needs_receipt(state, &queued.layers)
            && !queued.needs_surface_receipt(state, self.id, passive)
        {
            self.queue.failed(target);
            queued.discard();
            state.head(self.id).queued = queued;
            return Ok(());
        }
        // A control-only transition still needs a real receipt. Reuse a
        // compatible working image without acquiring any invisible draw;
        // absent history or an invalidated target instead requires a rebuild.
        let damage = prior
            .and_then(|p| p.history.as_ref())
            .map(|previous| Damage {
                previous,
                rect: rect.unwrap_or([0; 4]),
            });
        let bands = (!shell.samples.is_empty()).then_some((&mut shell, next.foreground));
        let opaque_fills = next
            .fills
            .iter()
            .filter(|fill| fill.color[3] == 255)
            .map(|fill| fill.rect);
        let mut feedback =
            next.scene
                .visible_feedback(&next.windows, bands, opaque_fills, queued.cast.is_some());
        // Decide display codes independently of controller admission. The
        // first fullscreen frame, a refused plane and a switch back to
        // composition must all preserve the same opaque source codes.
        let source = if state.desktop()
            && self.output.current_transform() == smithay::utils::Transform::Normal
        {
            next.xrgb_source(&queued).and_then(|commit| {
                let texture = &next.scene.samples[0].texture;
                if state.buffers.renderer().supports_xrgb_copy(texture.size()) {
                    Ok((commit, texture))
                } else {
                    Err(crate::DirectReason::Layout)
                }
            })
        } else {
            Err(crate::DirectReason::Geometry)
        };
        let direct = if let Some(primary) = display.primary {
            self.queue.try_direct(target, deadline, &mut feedback, || {
                primary.controller.try_primary(target, || {
                    let (source, _) = source?;
                    // Only the rendered copy can apply the display view.
                    if plan.magnification.shift() != 0 {
                        return Err(crate::DirectReason::Geometry);
                    }
                    // Privacy changes the capture and plane permissions, not
                    // the source codes visible on the user's own monitor.
                    if next.scene.samples[0].private {
                        return Err(crate::DirectReason::Private);
                    }
                    if primary.capture {
                        return Err(crate::DirectReason::Capture);
                    }
                    let (_, hint) = state
                        .fullscreen_primary(self.id)
                        .filter(|(commit, _)| *commit == source)
                        .ok_or(crate::DirectReason::NotFullscreen)?;
                    let plane = offer
                        .filter(|o| o.commit == source && o.expires > start)
                        .ok_or(crate::DirectReason::NoBuffer)?
                        .plane
                        .ok_or(crate::DirectReason::Layout)?;
                    Ok((plane, hint))
                })
            })?
        } else {
            None
        };
        if direct.is_some() {
            // Only a KMS flip can complete this submission. Neither rendered
            // slot nor a retained damage history represents its pixels.
            next.direct = true;
            self.scanout_requested = false;
            queued.key = Some((target.generation, target.frame));
            #[cfg(feature = "test-input")]
            self.trace.direct(deadline);
        } else {
            let pass = Pass {
                target,
                deadline,
                destination: self.destination,
                cursor,
                calibration,
            };
            let cache = state.desktop() && !state.locked();
            let renderer = state.buffers.renderer();
            let frame = if let Ok((_, texture)) = source {
                if let Some(out) = display.scanout.filter(|out| out.supports_xrgb_copy()) {
                    renderer.copy_xrgb_scanout(
                        target,
                        deadline,
                        texture,
                        plan.magnification,
                        out,
                    )?
                } else {
                    renderer.copy_xrgb(target, deadline, texture, plan.magnification)?
                }
            } else {
                if cache {
                    next.prepare_pages(renderer, &pass, prior, display.scanout.is_some())?;
                }
                let damage = damage.and_then(|damage| next.page_damage(prior?, damage));
                next.render(
                    renderer,
                    pass,
                    damage,
                    Content::Display(&shell, plan.magnification, display.scanout),
                )?
            };
            next.history = frame.history();
            #[cfg(feature = "test-input")]
            {
                next.repaint = frame.repaint();
                self.trace.started(start);
            }
            self.queue.submit(frame, feedback)?;
            queued.rendering = Some(target);
        }
        next.shell = shell.image;
        // Keep the fallback interval until a matching KMS completion.
        // An accepted async flip has no nominal refresh floor.
        self.next = if direct == Some(FlipMode::Async) {
            start
        } else {
            start + self.refresh
        };
        if let Some(members) = next.scene.members.take() {
            self.members.queued = members;
        } else {
            self.members.retain_shown();
        }
        // No feedback ticket, input region or protocol object can escape
        // into the retained composition. The queue owns submitted tickets.
        for sample in &mut next.scene.samples {
            sample.feedback = None;
            sample.opaque = Opacity::Unknown;
        }
        workspace.pending = Some(next);
        workspace.tick = None;
        state.head(self.id).queued = queued;
        state.submit_workspace(self.id);
        Ok(())
    }
}

impl Receipt {
    fn has_cursor(&self) -> bool {
        self.scene.image.cross.is_some() || self.cursor != self.scene.samples.len()
    }

    fn cast_limit(&self) -> usize {
        if self.passive { 0 } else { self.scene.overlays }
    }

    fn render(
        &self,
        renderer: &mut Renderer,
        pass: Pass<'_>,
        damage: Option<Damage<'_>>,
        content: Content<'_>,
    ) -> Result<Frame, Error> {
        let scene = &self.scene;
        let mut windows = Cow::Borrowed(self.windows.as_slice());
        let (shell, denied, share, magnification, scanout) = match content {
            Content::Display(shell, view, out) => (Some(shell), None, None, view, out),
            Content::Capture(mask) => (None, Some(mask), None, Magnification::default(), None),
            Content::Shared(mask, share, groups) => {
                windows = groups;
                (
                    None,
                    Some(mask),
                    Some(share),
                    Magnification::default(),
                    None,
                )
            }
        };
        let count = shell.map_or(0, |s| s.samples.len());
        let mut draws = Vec::with_capacity(scene.samples.len() + self.fills.len() + count + 3);
        if let Some(shell) = shell {
            for i in 0..shell.overlays {
                draws.push(shell.draw(i, pass.cursor, false));
            }
        }
        if share.is_none() {
            for fill in &self.fills {
                draws.push(fill.draw());
            }
        }
        // Shared targets receive neither the navigation stack nor the
        // trailing ghost, drag icon or HUD. Only casts can request a cursor.
        let limit = if share.is_some() {
            self.cast_limit()
        } else {
            scene.samples.len()
        };
        let offset = draws.len();
        let mut omitted = false;
        let pages = self
            .pages
            .iter()
            .filter(|page| shell.is_some() && page.active());
        let mut runs = pages.clone().peekable();
        let mut collapsed = 0;
        let mut through = 0;
        for index in 0..=limit {
            if index < through {
                continue;
            }
            if index == self.foreground
                && let Some(shell) = shell
            {
                if self.picker.is_none()
                    && !self.dialog
                    && let Some(upload) = &self.hud
                {
                    draws.push(upload.draw());
                }
                for i in shell.overlays..shell.samples.len() {
                    draws.push(shell.draw(i, pass.cursor, false));
                }
            }
            if index < limit {
                if let Some(page) = runs.next_if(|page| page.starts_at(index)) {
                    draws.push(page.draw());
                    collapsed += page.groups();
                    through = page.end();
                    continue;
                }
                if denied.is_some() && scene.samples[index].kind.omitted(share) {
                    omitted = true;
                    continue;
                }
                draws.push(scene.draw(index, pass.cursor, denied.is_some_and(|mask| mask[index])));
            }
        }
        if share.is_some_and(Share::cursor) {
            for index in self.cursor..scene.samples.len() {
                if !denied.unwrap()[index] {
                    draws.push(scene.draw(index, pass.cursor, false));
                }
            }
        }
        if shell.is_some()
            && let Some((mark, ink)) = &self.picker
        {
            mark.outline(|rect, white| {
                draws.push(Draw {
                    size: [rect.size.w as u32, rect.size.h as u32],
                    overlay: true,
                    ..Draw::new(
                        if white { pass.cursor } else { ink },
                        [rect.loc.x, rect.loc.y],
                    )
                });
            });
            if let Some(upload) = &self.hud {
                draws.push(upload.draw());
            }
        }
        if share.is_none_or(Share::cursor) {
            scene.crosshair(&mut draws, pass.cursor);
        }
        // Keep the original cursor in captures; place only the display's
        // private dialog above client-controlled cursor surfaces.
        if shell.is_some()
            && self.dialog
            && let Some(upload) = &self.hud
        {
            draws.push(upload.draw());
        }
        let size = [scene.clip.size.w as u32, scene.clip.size.h as u32];
        if shell.is_some()
            && let Some((_, red)) = &self.indicator
        {
            cast::indicator(size, |[x, y, w, h], rgb| {
                let color = if rgb == 0xffffff {
                    pass.cursor
                } else {
                    red.as_ref()
                };
                draws.push(Draw {
                    size: [w, h],
                    overlay: true,
                    ..Draw::new(color, [x as i32, y as i32])
                });
            });
        }
        let plan = Plan {
            target: pass.target,
            deadline: pass.deadline,
            size,
            draws: &draws,
            cursor: None,
            readback: false,
        };
        // Evidence and masks use receipt indices. Only the renderer sees
        // the prefix, omitted snapshot groups and collapsed page runs.
        if collapsed != 0 && collapsed == self.windows.len() {
            windows = Cow::Borrowed(&[]);
        } else if offset != 0 || omitted || collapsed != 0 {
            let mut removed = 0;
            let mut runs = pages.peekable();
            let mut end = 0;
            windows.to_mut().retain_mut(|window| {
                if let Some(page) = runs.next_if(|page| page.starts_at(window.first)) {
                    removed += page.len() - 1;
                    end = page.end();
                }
                if window.first < end {
                    return false;
                }
                if omitted && scene.samples[window.first].kind.omitted(share) {
                    removed += window.count;
                    false
                } else {
                    window.first = window.first - removed + offset;
                    true
                }
            });
        }
        let scene = WindowScene {
            magnification,
            calibration: pass.calibration,
            panel: self
                .clock
                .filter(|_| share.is_none())
                .map(|time| panel(size, time)),
            windows: &windows,
            damage,
        };
        if matches!(share, Some(Share::Mirror(_))) {
            renderer.mirror(plan, pass.destination, 0, scene)
        } else if let Some(out) = scanout {
            renderer.windows_scanout(plan, pass.destination, 0, scene, out)
        } else {
            renderer.windows(plan, pass.destination, 0, scene)
        }
    }
}

// A translucent group cannot occlude feedback from the stack underneath it.
// Use the rectangular interior only: an antialiased corner never establishes
// opaque coverage, even if the submitted buffer is XRGB.
pub(super) fn occlude(
    covered: Region32,
    window: &Window,
    opacity: &Opacity,
    rect: Pixels,
) -> Region32 {
    if window.opacity < 1. || window.style.opacity != 255 {
        return covered;
    }
    let [l, t, r, b] = window.bounds;
    let radius = f32::from(window.style.radius) * window.scale;
    let mut interior = Region32::default();
    for [x, y, right, bottom] in [
        [l + radius, t, r - radius, b],
        [l, t + radius, r, b - radius],
    ] {
        let x = x.ceil() as i32;
        let y = y.ceil() as i32;
        let right = right.floor() as i32;
        let bottom = bottom.floor() as i32;
        if x < right && y < bottom {
            interior = interior.union_rect(x, y, right.abs_diff(x), bottom.abs_diff(y));
        }
    }
    let opaque = match opacity {
        Opacity::Full => union_rect(&Region32::default(), rect),
        Opacity::Region(region, size) => opaque_region(region, *size, rect),
        Opacity::Unknown => return covered,
    };
    covered.union(&opaque.intersect(&interior))
}
