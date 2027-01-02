use std::time::{Duration, Instant};
use std::{io, mem};

use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::pixman::Image;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Transform};
use smithay::wayland::compositor::{send_surface_state, with_states};
use smithay::wayland::fractional_scale::with_fractional_scale;
use yambaru_color::style::Role as Accent;
use yambaru_core::control::{Role, Target, View};
use yambaru_core::geometry::{Magnification, PixelRect, Point as Position, Rect, Size};
use yambaru_core::layout::{Expansion, Mode};
use yambaru_core::motion::{Event, Timing};
use yambaru_core::navigation::{Labels, Preview};
use yambaru_core::presented::{Fit, Submission};
use yambaru_core::scene::Scene;
use yambaru_core::{OutputId, Placement, WindowId, WorkspaceId, drag};

use super::super::ime::Popup;
use super::super::layer::Band;
use super::super::projected::{self, Projection};
use super::super::scene::{self, Layer, Queued};
use super::super::shell::{key, top};
use super::super::{Session, State, buffer};
use super::dialog::{Kind as DialogKind, Mark};
use super::indicators::Shelf;
use super::interaction::Interaction;
use super::motion::{Grid, Invalidation, Picture};
use super::preview::{Overview, Pass};
use super::{Displayed, Visual, Workspaces, magnification};

#[path = "status.rs"]
mod status;

// Dialogs and menus can extend past the fit, even when their root was
// culled. Anchor each accepted layer between the surrounding root tiles.
// The surface number only identifies a layer within this target and frame.
#[derive(PartialEq)]
struct PopupHit {
    remaining: usize,
    target: Target,
    surface: u32,
    start: Point<f64, Logical>,
    end: Point<f64, Logical>,
}

impl PopupHit {
    fn retired_at(&self, state: &State, point: Point<f64, Logical>) -> bool {
        if point.x < self.start.x
            || point.x >= self.end.x
            || point.y < self.start.y
            || point.y >= self.end.y
        {
            return false;
        }
        // Until pruning, defer to the live hit or its precise input mask.
        state
            .layers
            .iter()
            .find(|layer| {
                layer
                    .projection
                    .is_some_and(|p| p.popup && p.target == self.target)
                    && layer.surface.id().protocol_id() == self.surface
            })
            .is_none_or(|layer| !layer.current(state) && layer.contains(point))
    }
}

// A drag may use the confirmed projection for placement, never a queued
// guide. Canonical hits borrow State::layers. A displaced strip retains
// its own hit regions without publishing any of them to the client seat.
#[derive(Default)]
pub(super) struct Targets {
    head: Option<drag::Head>,
    pub(super) layout: Option<Mode>,
    has_tabs: bool,
    pub(super) fullscreen: Option<Target>,
    fullscreen_exposed: bool,
    pub(super) picker: Option<crate::session::cast::Mark>,
    pub(super) labels: Option<Labels>,
    pub(super) overview: Option<Box<Overview>>,
    pub(super) dialog: Option<Mark>,
    pub(super) numbered: bool,
    pub(super) tiles: Vec<(View, Fit, Option<drag::Tile>)>,
    pub(super) indicators: Vec<(Rect, drag::Indicator)>,
    pub(super) shelf: Option<Shelf>,
    pub(super) obstructions: Vec<Rect>,
    popups: Vec<PopupHit>,
    passive: Option<Vec<Layer>>,
}

impl Targets {
    fn invalidate_overview(&mut self) {
        self.labels = None;
        self.overview = None;
        self.numbered = false;
    }

    pub(super) fn is_passive(&self) -> bool {
        self.passive.is_some()
    }

    pub(super) fn passive(
        &mut self,
        scene: &Scene,
        pan: drag::Pan,
        views: &[View],
        layers: &[Layer],
    ) {
        for &view in views.iter().rev() {
            if let Some(fit) = layers
                .iter()
                .filter_map(|l| l.projection)
                .find(|p| !p.popup && p.target == view.target)
                .map(|p| p.fit)
            {
                self.tiles
                    .push((view, fit, drag::Tile::preview(scene, view, fit, pan)));
            }
        }
        self.passive = Some(Vec::new());
    }

    fn accepted(&mut self, layers: &[Layer]) {
        self.tiles.retain(|(view, ..)| {
            layers.iter().any(|layer| {
                layer
                    .projection
                    .is_some_and(|p| !p.popup && p.target == view.target)
            })
        });
        // Only the fullscreen tree itself can cover the shell. A visible
        // pin or popup is not evidence that the underlying root was drawn.
        self.fullscreen = self
            .fullscreen
            .filter(|root| self.tiles.iter().any(|(view, ..)| view.target == *root));
        let mut tiles = self.tiles.iter().peekable();
        for layer in layers {
            let Some(projection) = layer.projection else {
                continue;
            };
            if !projection.popup {
                tiles.next_if(|(view, ..)| view.target == projection.target);
                continue;
            }
            let (start, end) = projection.visible_bounds(layer.bounds);
            self.popups.push(PopupHit {
                remaining: tiles.len(),
                target: projection.target,
                surface: layer.surface.id().protocol_id(),
                start,
                end,
            });
            let start: Point<i32, Logical> = start.to_i32_floor();
            let end: Point<i32, Logical> = end.to_i32_ceil();
            if let Some(size) = Size::new(end.x.abs_diff(start.x), end.y.abs_diff(start.y)) {
                self.obstructions.push(Rect {
                    origin: Position {
                        x: start.x,
                        y: start.y,
                    },
                    size,
                });
            }
        }
    }

    fn hit(
        &self,
        point: Point<f64, Logical>,
        target: Option<Target>,
        blocked: bool,
    ) -> drag::Hit<'_> {
        let at = Position {
            x: point.x.floor() as i32,
            y: point.y.floor() as i32,
        };
        if let Some((_, indicator)) = self
            .indicators
            .iter()
            .find(|(bounds, _)| bounds.contains(at))
        {
            return drag::Hit::Indicator(indicator);
        }
        if blocked || self.obstructions.iter().any(|rect| rect.contains(at)) {
            return drag::Hit::Blocked;
        }
        let Some(target) = target else {
            return drag::Hit::Background;
        };
        self.tiles
            .iter()
            .find(|(view, ..)| view.target == target)
            .and_then(|(_, _, tile)| tile.as_ref())
            .map_or(drag::Hit::Blocked, drag::Hit::Window)
    }
}

// A tile leaving fullscreen stays above its neighbors until it reaches its
// slot. Real overlays keep their normal position above both projections.
fn paint_order(
    scene: &Scene,
    output: OutputId,
    returning: Option<Target>,
) -> impl Iterator<Item = View> + '_ {
    let overlay = |target: Target| {
        let placement = target.placement;
        scene.desktop().summoned() == Some(placement)
            || scene
                .layout(placement.workspace)
                .is_some_and(|layout| layout.always_on_top(placement.window))
    };
    let returning = returning.filter(|&target| !overlay(target));
    let mut raised = returning.and_then(|target| scene.control().view(target));
    let mut views = scene
        .views(output)
        .rev()
        .filter(move |v| Some(v.target) != returning)
        .peekable();
    std::iter::from_fn(move || {
        if raised.is_some() && !views.peek().is_some_and(|view| overlay(view.target)) {
            return raised.take();
        }
        views.next()
    })
}

impl Workspaces {
    fn preview_for(&self, output: OutputId) -> Option<Preview> {
        self.navigation.preview().filter(|preview| {
            let (Preview::Pan { output: target, .. }
            | Preview::Switch { output: target, .. }
            | Preview::Overview { output: target, .. }) = preview;
            *target == output
        })
    }
}

impl State {
    // Only a confirmed root can enable adaptive refresh. A pending frame or
    // policy change can withdraw that evidence, but cannot supply it.
    pub(in crate::session) fn fullscreen_presented(&self, id: usize) -> bool {
        let Some(lab) = self.workspaces.as_ref() else {
            return false;
        };
        let Some(&(output, spec)) = lab.heads.get(&id) else {
            return false;
        };
        let Some(target) = lab
            .displayed
            .get(&output)
            .filter(|d| {
                d.targets.fullscreen_exposed
                    && d.targets.dialog.is_none()
                    && !d.targets.is_passive()
                    && d.preview.is_none()
            })
            .and_then(|d| d.targets.fullscreen)
        else {
            return false;
        };
        if !self.keyboard_active
            || self.locked()
            || lab.parked.contains(&output)
            || lab.preview_for(output).is_some()
            || lab.displayed_role(target) != Some(Role::Owner)
            || lab
                .scene
                .layout(target.placement.workspace)
                .and_then(|layout| layout.active_expansion())
                != Some((target.placement.window, Expansion::Fullscreen))
        {
            return false;
        }
        let Some(head) = self.heads.iter().find(|head| head.id == id) else {
            return false;
        };
        // Retirement may have removed the root while its pixels remain.
        self.layers
            .iter()
            .any(|layer| self.fullscreen_source(id, target, spec.area, layer))
            && !head.queued.withdrawn
            && head.queued.workspace.as_ref().is_none_or(|plan| {
                plan.targets.fullscreen == Some(target)
                    && !plan.passive()
                    && !plan.dialog()
                    && self.fullscreen_exposed(id, target, &head.queued)
            })
    }

    // Select the current root commit of the confirmed owner, never a
    // surviving child, a thumbnail or another placement of this client.
    pub(in crate::session) fn fullscreen_primary(
        &self,
        id: usize,
    ) -> Option<(yambaru_render::lease::Commit, bool)> {
        if !self.fullscreen_presented(id) {
            return None;
        }
        let lab = self.workspaces.as_ref()?;
        let (output, spec) = lab.heads[&id];
        let target = lab.displayed[&output].targets.fullscreen?;
        let root = self.layers.iter().find(|layer| {
            self.fullscreen_source(id, target, spec.area, layer)
                && layer.surface == *top(&layer.window).wl_surface()
        })?;
        if self.private_window(&root.window) {
            return None;
        }
        with_states(&root.surface, buffer::primary)
    }

    fn fullscreen_source(&self, id: usize, target: Target, area: Rect, layer: &Layer) -> bool {
        // A popup may outlive its root, and an animating tile may not yet
        // fill the output. Neither establishes a fullscreen source.
        layer.output == Some(id)
            && layer.projection.is_some_and(|p| {
                !p.popup
                    && p.target == target
                    && p.fit.translation().is_none()
                    && p.fit.slot() == area
            })
            && layer.current(self)
            && scene::mapped_under(&layer.surface, top(&layer.window).wl_surface())
    }

    fn fullscreen_exposed(&self, id: usize, target: Target, queued: &Queued) -> bool {
        let area = self.workspaces.as_ref().unwrap().heads[&id].1.area;
        !queued.withdrawn
            && !queued.shell.iter().any(|item| item.band() == Band::Above)
            && queued.layers.iter().enumerate().any(|(i, layer)| {
                self.fullscreen_source(id, target, area, layer)
                    && self.exposed(layer, &queued.layers[..i])
            })
    }

    // Unmap and a late flip can both prune a whole tree from State::layers
    // before its pixels disappear. The accepted fits remain front to back
    // until the next presentation. They can block a hit, never grant one.
    pub(in crate::session) fn retired_tile_at(
        &self,
        point: Point<f64, Logical>,
        behind: Option<Target>,
    ) -> bool {
        let Some(lab) = self.workspaces.as_ref() else {
            return false;
        };
        let output = behind.map(|target| target.output).or_else(|| {
            let output = self.space.output_under(point).next()?;
            let head = self.heads.iter().find(|head| head.output == *output)?;
            Some(lab.heads.get(&head.id)?.0)
        });
        let Some(targets) = output.and_then(|id| lab.displayed_targets(id)) else {
            return false;
        };
        if targets.is_passive() {
            return false;
        }
        let mut tiles = targets.tiles.iter();
        let mut popups = targets.popups.iter().peekable();
        loop {
            while let Some(popup) = popups.next_if(|p| p.remaining == tiles.len()) {
                if Some(popup.target) == behind {
                    return false;
                }
                if popup.retired_at(self, point) {
                    return true;
                }
            }
            let Some((view, fit, tile)) = tiles.next() else {
                return false;
            };
            let target = view.target;
            if Some(target) == behind {
                return false;
            }
            if !fit.contains(point.x, point.y) {
                continue;
            }
            let presented = tile.as_ref().and_then(drag::Tile::presented);
            if let Some((lifetime, ..)) = presented
                && lab.scene.control().lifetime(target) == Some(lifetime)
                && lab.members.contains_key(&target.placement.window)
            {
                continue;
            }
            // Before pruning, honor the tree's precise masks instead.
            let mut missing = true;
            for layer in self.layers.iter().filter(|layer| {
                layer
                    .projection
                    .is_some_and(|p| !p.popup && p.target == target)
            }) {
                missing = false;
                if !layer.current(self)
                    && match presented {
                        Some((_, Role::Preview, _)) => layer.body(point).is_some(),
                        _ => layer.contains(point),
                    }
                {
                    return true;
                }
            }
            if missing {
                return true;
            }
        }
    }

    pub(super) fn with_drag_sample<R>(
        &mut self,
        at: Duration,
        x: f64,
        y: f64,
        f: impl FnOnce(&mut Scene, &mut Interaction, drag::Sample<'_>) -> R,
    ) -> Option<R> {
        if self.locked() {
            return None;
        }
        let point = Point::from((x, y));
        let output = self.space.output_under(point).next()?;
        let id = self.heads.iter().find(|head| head.output == *output)?.id;
        let lab = self.workspaces.as_deref()?;
        let output = lab.heads.get(&id)?.0;
        let shown = lab.displayed.get(&output)?;
        let current = shown.preview.is_none() && lab.shelf_current(output, &shown.targets);
        let layer = match &shown.targets.passive {
            Some(layers) => layers.iter().find(|layer| layer.contains(point)),
            None => self
                .layers
                .iter()
                .find(|layer| layer.output == Some(id) && layer.contains(point)),
        };
        // The modal leaf accepts ordinary presses, but no member of its
        // family is a shell drag destination, even on a displaced strip.
        let target = layer
            .filter(|layer| {
                layer.surface.is_alive()
                    && (shown.targets.is_passive() || layer.current(self))
                    && self.modal_for(&layer.window).is_none()
            })
            .and_then(|layer| layer.projection)
            .filter(|p| !p.popup)
            .map(|p| p.target);
        let blocked = layer.is_some() && target.is_none();
        let lab = self.workspaces.as_deref_mut()?;
        let targets = &lab.displayed.get(&output)?.targets;
        let head = targets.head.as_ref()?;
        let hit = if current {
            targets.hit(point, target, blocked)
        } else {
            drag::Hit::Blocked
        };
        Some(f(
            &mut lab.scene,
            &mut lab.interaction,
            drag::Sample {
                at,
                x,
                y,
                head,
                hit,
            },
        ))
    }
}

// A software render is only a plan. Admission turns visible plans into
// submitted frames or culls and adds exclusions for vanished placements.
// The output queue owns those exact tickets until flip, discard or unplug.
pub(in crate::session) struct WorkspaceFrame {
    pub(in crate::session) magnification: Magnification,
    pub(super) output: OutputId,
    workspace: WorkspaceId,
    pub(super) preview: Option<Preview>,
    pub(in crate::session) prediction: Option<Duration>,
    focus_revision: u64,
    opening_owner: bool,
    pub(super) targets: Targets,
    picture: Picture,
    departing: projected::Departing,
    pass: Pass,
    ghost: Vec<Layer>,
    work: Vec<(WindowId, Submission)>,
    methods: Vec<MethodFrame>,
}

// An input method shares the editor's projection but is never a seat
// target. Keep its actual output membership separate from the hit list.
pub(super) struct ShownMethod {
    pub(super) head: usize,
    output: Output,
    popup: Popup,
    layers: Vec<Layer>,
}

impl Drop for ShownMethod {
    fn drop(&mut self) {
        for layer in &self.layers {
            self.output.leave(&layer.surface);
        }
    }
}

struct MethodFrame {
    popup: Popup,
    local: Rectangle<i32, Logical>,
    target: Target,
    queued: Queued,
}

impl MethodFrame {
    fn plan(state: &State, layers: &[Layer], head: &Output) -> Vec<Self> {
        let mut popups = state.ime_popups().peekable();
        let Some(first) = popups.peek() else {
            return Vec::new();
        };
        let Some(target) = state.focused_target() else {
            return Vec::new();
        };
        let Some(parent) = layers.iter().find(|layer| {
            layer.surface == first.parent && layer.projection.is_some_and(|p| p.target == target)
        }) else {
            return Vec::new();
        };
        let Some(bounds) = state.space.output_geometry(head) else {
            return Vec::new();
        };
        let projection = Projection {
            popup: true,
            ..parent.projection.unwrap()
        };
        let start = parent.local(bounds.loc.to_f64()).to_i32_ceil::<i32>();
        let end = parent
            .local((bounds.loc + bounds.size.to_point()).to_f64())
            .to_i32_floor::<i32>();
        let location = parent.bounds.loc;
        let mut frames = Vec::with_capacity(1);
        // Newest first, growing away from the committed caret. Fit each
        // role independently, flipping above the line as space runs out.
        let cursor = first.cursor;
        let mut below = cursor.loc.y.saturating_add(cursor.size.h);
        let mut above = cursor.loc.y;
        for popup in popups {
            let size = with_states(&popup.surface, buffer::projected_view)
                .map(|view| view.dst)
                .unwrap_or_default();
            let x = cursor
                .loc
                .x
                .clamp(start.x, end.x.saturating_sub(size.w).max(start.x));
            let bottom = end.y.saturating_sub(size.h).max(start.y);
            let y = if below > bottom {
                above = above.saturating_sub(size.h).clamp(start.y, bottom);
                above
            } else {
                let y = below.max(start.y);
                below = y.saturating_add(size.h);
                y
            };
            let local = Rectangle::new(
                (
                    cursor.loc.x.saturating_sub(x),
                    cursor.loc.y.saturating_sub(y),
                )
                    .into(),
                cursor.size,
            );
            let origin = Point::from((location.x.saturating_add(x), location.y.saturating_add(y)));
            let mut queued = Queued::default();
            scene::tree(&mut queued.layers, &parent.window, &popup.surface, origin);
            for layer in &mut queued.layers {
                layer.projection = Some(projection);
            }
            frames.push(Self {
                popup,
                local,
                target,
                queued,
            });
        }
        frames
    }
}

impl WorkspaceFrame {
    pub(in crate::session) fn retire_method(&mut self, surface: &WlSurface) -> bool {
        self.methods
            .iter_mut()
            .any(|method| method.queued.retire(surface))
    }

    pub(in crate::session) fn passive(&self) -> bool {
        self.preview.is_some() || self.targets.is_passive()
    }

    pub(in crate::session) fn fullscreen(&self) -> bool {
        self.targets.fullscreen.is_some()
    }

    pub(in crate::session) fn picker(&self) -> Option<crate::session::cast::Mark> {
        self.targets.picker
    }

    pub(in crate::session) fn dialog(&self) -> bool {
        self.targets.dialog.is_some()
    }

    pub(super) fn help(&self) -> bool {
        self.targets
            .dialog
            .is_some_and(|mark| mark.kind == DialogKind::Help)
    }

    pub(super) fn key_mode(&self) -> bool {
        self.targets
            .dialog
            .is_some_and(|mark| mark.kind == DialogKind::Commands)
    }

    pub(super) fn show_dialog(&mut self) {
        self.targets
            .dialog
            .as_mut()
            .expect("planned dialog")
            .painted = true;
    }

    pub(in crate::session) fn accepted(&mut self, layers: &[Layer]) {
        self.targets.accepted(layers);
    }

    pub(in crate::session) fn active(&self) -> bool {
        self.picture.active()
    }

    // Sampling a continuing curve from the last confirmed picture is exact.
    // Retargeting it is not: the accepted pose must become the starting point.
    pub(in crate::session) fn continues(&self, state: &State) -> bool {
        let Some(lab) = state.workspaces.as_ref() else {
            return false;
        };
        let Some(shown) = lab.displayed.get(&self.output) else {
            return false;
        };
        // A resize reply can change the fitted body without changing the
        // layout. Only sample ahead on the same confirmed edge trajectory.
        if !self.picture.same_resizes(&shown.picture) {
            return false;
        }
        let accepted = self.targets.tiles.iter().map(|tile| tile.0);
        self.workspace == shown.workspace
            && lab.scene.desktop().active(self.output) == Some(self.workspace)
            && accepted
                .clone()
                .eq(shown.targets.tiles.iter().map(|tile| tile.0))
            && accepted.eq(lab.scene.views(self.output).rev())
    }

    pub(in crate::session) fn visuals(&self) -> &[Visual] {
        &self.picture.visuals
    }

    pub(in crate::session) fn departing_sample(
        &self,
        target: Target,
    ) -> Option<yambaru_core::motion::Sample> {
        self.picture.departing_sample(target)
    }

    pub(in crate::session) fn departing(&self) -> &projected::Departing {
        &self.departing
    }

    pub(in crate::session) fn damage(&self) -> &[PixelRect] {
        &self.picture.damage
    }

    /// Retire frozen visuals unless the renderer kept this exact lifetime.
    pub(in crate::session) fn retain_copies(
        &mut self,
        mut keep: impl FnMut(yambaru_core::control::Lifetime) -> bool,
    ) {
        self.picture
            .visuals
            .retain(|v| !v.frozen || keep(v.lifetime));
    }

    pub(in crate::session) fn ghost_layers(&self) -> &[Layer] {
        &self.ghost
    }

    pub(super) fn jump_cards(&self) -> impl Iterator<Item = (usize, Rect, bool)> + '_ {
        self.pass
            .cards
            .iter()
            .flatten()
            .enumerate()
            .filter_map(|(offset, &frame)| {
                let selected = self.targets.labels?.selected();
                let number = selected.saturating_sub(1).max(1) + offset;
                Some((number, frame, number == selected))
            })
    }

    pub(super) fn show_jumps(&mut self) {
        self.targets.numbered = true;
    }

    pub(in crate::session) fn cacheable(&self, projection: Projection) -> bool {
        projection.fit.translation().is_some()
            && (matches!(self.preview, Some(Preview::Switch { .. }))
                || self.picture.cacheable(projection.target))
    }

    pub(in crate::session) fn preview_fits(&self) -> &[(WorkspaceId, Fit)] {
        &self.pass.fits
    }

    pub(in crate::session) fn preview_fills(&self) -> &[(Rect, Color32F)] {
        &self.pass.fills
    }

    /// The renderer already compared its full draw list against the last
    /// confirmed image. Publish an otherwise identical frame only if input
    /// evidence or the ownership of that image would also change.
    pub(in crate::session) fn needs_receipt(&self, state: &State, layers: &[Layer]) -> bool {
        let lab = state.workspaces.as_ref().unwrap();
        let Some(shown) = lab.displayed.get(&self.output) else {
            return true;
        };
        let old = &shown.targets;
        let new = &self.targets;
        !self.damage().is_empty()
            || self.picture.has_departures() || shown.picture.has_departures()
            || !self.picture.same_strip(&shown.picture)
            || shown.magnification != self.magnification
            || shown.workspace != self.workspace
            || shown.focus_revision != self.focus_revision
            || (!self.passive() && (lab.pending_focus.is_some() || lab.followers.contains(&self.output)))
            || shown.preview != self.preview
            || old.is_passive() != new.is_passive()
            || old.head != new.head
            || old.layout != new.layout
            || old.fullscreen != new.fullscreen
            || old.picker != new.picker
            || old.dialog != new.dialog
            || old.labels != new.labels
            || old.numbered != new.numbered
            || match (&old.overview, &new.overview) {
                (Some(old), Some(new)) => !old.unchanged(new, &self.pass, layers),
                (None, None) => false,
                _ => true,
            }
            || old.tiles != new.tiles
            || old.popups != new.popups
            || old.indicators != new.indicators
            || old.obstructions != new.obstructions
            || old.shelf.is_some() != new.shelf.is_some()
            || !lab.shelf_current(self.output, old)
            || shown.picture.visuals.len() != self.visuals().len()
            // Drag evidence normally compares the role and lifetime as part
            // of `tiles`. Non-draggable projections still need a receipt if
            // ownership changes without any corresponding pixel damage.
            || (!self.passive()
                && new.tiles.iter().any(|(view, _, tile)| {
                    tile.is_none()
                        && lab.displayed_role(view.target) != lab.scene.control().role(view.target)
                }))
    }
}

impl State {
    pub(in crate::session) fn ime_layers(&self) -> impl Iterator<Item = &Layer> {
        self.workspaces
            .iter()
            .flat_map(|lab| &lab.methods)
            .flat_map(|shown| &shown.layers)
    }

    pub(in crate::session) fn retire_ime_surface(&mut self, surface: &WlSurface) {
        if let Some(lab) = &mut self.workspaces {
            for shown in &mut lab.methods {
                shown.layers.retain(|layer| layer.surface != *surface);
            }
        }
    }

    pub(in crate::session) fn ime_editor(&self, editor: &WlSurface) -> bool {
        self.activation_source(editor).is_some() && !self.workspace_keyboard_blocked()
    }

    pub(in crate::session) fn sync_ime_output(&mut self) {
        let Some(lab) = &mut self.workspaces else {
            return;
        };
        if lab.methods.is_empty() {
            return;
        }
        let mut methods = mem::take(&mut lab.methods);
        methods.retain(|shown| {
            self.ime_popups()
                .any(|current| current.same_activation(&shown.popup))
                && self.ime_editor(&shown.popup.parent)
        });
        self.workspaces.as_mut().unwrap().methods = methods;
    }

    fn confirm_methods(&mut self, head: usize, mut frames: Vec<MethodFrame>, time: u32) {
        frames.retain(|frame| {
            self.focused_target() == Some(frame.target) && self.ime_editor(&frame.popup.parent)
        });
        let lab = self.workspaces.as_mut().unwrap();
        lab.methods.retain(|shown| {
            let moves_here = frames
                .iter()
                .any(|frame| frame.popup.same_activation(&shown.popup));
            (shown.head == head) == moves_here
        });
        if frames.is_empty() {
            return;
        }
        let output = &self.heads.iter().find(|h| h.id == head).unwrap().output;
        let scale = output.current_scale();
        for mut frame in frames {
            // A newer caret does not unmap an already shown role. Wait for
            // the matching receipt before sending geometry or new grants.
            if !self.ime_popups().any(|popup| popup == frame.popup) {
                continue;
            }
            self.ime_rectangle(&frame.popup, frame.local);
            frame
                .queued
                .retain_current(self, Some(&frame.popup.surface));
            for layer in &frame.queued.layers {
                with_states(&layer.surface, |data| {
                    send_surface_state(
                        &layer.surface,
                        data,
                        scale.integer_scale(),
                        Transform::Normal,
                    );
                    with_fractional_scale(data, |state| {
                        state.set_preferred_scale(scale.fractional_scale())
                    });
                });
            }
            let methods = &mut self.workspaces.as_mut().unwrap().methods;
            let index = methods
                .iter()
                .position(|shown| frame.popup.same_activation(&shown.popup));
            let shown = if let Some(index) = index {
                &mut methods[index]
            } else {
                methods.push(ShownMethod {
                    head,
                    output: output.clone(),
                    popup: frame.popup,
                    layers: Vec::new(),
                });
                methods.last_mut().unwrap()
            };
            frame.queued.present(&mut shown.layers, head, output, time);
        }
    }

    pub(in crate::session) fn popup_bounds(
        &self,
        window: &Window,
    ) -> Option<Rectangle<i32, Logical>> {
        let lab = self.workspaces.as_ref()?;
        let owner = lab.scene.control().owner(lab.family(window)?)?;
        let layer = self.layers.iter().find(|layer| {
            layer.surface == *top(window).wl_surface()
                && layer.projection.is_some_and(|p| p.target == owner)
        })?;
        let head = self
            .heads
            .iter()
            .find(|head| Some(head.id) == layer.output)?;
        let output = self.space.output_geometry(&head.output)?;
        let start = layer.local(output.loc.to_f64()).to_i32_ceil();
        let end = layer
            .local((output.loc + output.size.to_point()).to_f64())
            .to_i32_floor();
        Some(Rectangle::new(
            start - buffer::projected_geometry(window).loc,
            (end - start).to_size(),
        ))
    }

    fn plan_workspace(
        &mut self,
        queued: &mut Queued,
        plan: &mut WorkspaceFrame,
        grid: Option<Grid>,
    ) {
        let grabbed = self.popup_owner().map(key);
        let focused = self.focused_target();
        let restoring = self.locked();
        let lab = self.workspaces.as_deref_mut().expect("workspace session");
        // Revocation removed every prior picture. Restored windows are not
        // new maps: a zero-opacity opening frame cannot restore seat targets.
        let mut profile = lab.profile;
        if restoring && let Some(profile) = &mut profile {
            profile.timing = Timing::REDUCED;
        }
        let output = plan.output;
        let spec = lab.heads.values().find(|(id, _)| *id == output).unwrap().1;
        if let Some(profile) = profile {
            if let Some(grid) = grid {
                plan.picture.switch(
                    lab,
                    output,
                    grid,
                    plan.workspace,
                    profile.timing,
                    &mut plan.departing,
                );
            }
            plan.picture.scroll(
                lab,
                output,
                spec.area,
                plan.workspace,
                profile.timing,
                &mut plan.departing,
            );
        }
        let control = lab.scene.control();
        let layout = lab.scene.layout(plan.workspace);
        let fullscreen = layout
            .and_then(|layout| layout.active_expansion())
            .and_then(|(window, kind)| {
                (kind == Expansion::Fullscreen).then_some(Target {
                    output,
                    placement: Placement {
                        window,
                        workspace: plan.workspace,
                    },
                })
            });
        let prior = lab
            .displayed
            .get(&output)
            .filter(|shown| shown.workspace == plan.workspace);
        let previous = prior.and_then(|shown| shown.targets.fullscreen);
        let pose = |picture: &Picture, lab: &Workspaces, view: View| {
            profile.map(|profile| picture.pose(lab, view, profile, fullscreen == Some(view.target)))
        };
        // Decide the temporary raise from this submission, including a late
        // reply that changes the landing shape after the old deadline.
        let mut returning = if fullscreen.is_none() {
            previous
                .or_else(|| prior?.picture.returning)
                .and_then(|target| control.view(target))
                .and_then(|view| pose(&plan.picture, lab, view).map(|pose| (view.target, pose)))
        } else {
            None
        };
        plan.picture.returning = returning
            .as_ref()
            .filter(|(_, p)| p.sample.event == Event::Expand)
            .map(|(t, _)| *t);
        for view in paint_order(&lab.scene, output, plan.picture.returning) {
            let target = view.target;
            let id = target.placement.window;
            let member = lab.members[&id];
            let pose = returning
                .take_if(|(t, _)| *t == target)
                .map(|(_, pose)| pose)
                .or_else(|| pose(&plan.picture, lab, view));
            let client = lab.clients.get_mut(&member).unwrap();
            let style = client.style.or(profile.map(|p| p.style));
            let surface = client.surface_mut().expect("independent toplevel");
            let mut viewport = view.clip;
            let mut offscreen = false;
            let frame = match (&pose, style) {
                (Some(pose), Some(style)) => {
                    let area = lab.scene.strip_viewport(target).unwrap_or(spec.area);
                    let (clip, sizing) = pose.projection(view, area);
                    viewport = clip;
                    surface.plan_with(control, target, |geometry, _| {
                        let local = Fit::posed(
                            geometry,
                            pose.sample.slot,
                            clip,
                            style.radius.into(),
                            sizing,
                        );
                        let projected = plan.picture.place(local);
                        offscreen = projected.is_none();
                        Some(projected.unwrap_or(local))
                    })
                }
                _ => surface.plan(control, target),
            }
            .expect("visible committed view");
            let fit = frame.fit();
            let owner = control.role(target) == Some(Role::Owner);
            let transparent =
                offscreen || pose.as_ref().is_some_and(|pose| pose.sample.opacity == 0.);
            // An expansion can outlive control. Only a mapped owner in
            // this ordinary frame can cover the output's stationary UI.
            if owner && !transparent && fullscreen == Some(target) {
                plan.targets.fullscreen = Some(target);
            }
            if let (Some(pose), Some(style)) = (pose, style) {
                let role = if !owner {
                    Accent::Preview
                } else if lab.urgent(id) {
                    Accent::Urgent
                } else if focused == Some(target) {
                    Accent::Active
                } else {
                    Accent::Inactive
                };
                plan.picture
                    .visuals
                    .push(pose.visual(fit, viewport, frame.commit(), role, style));
            }
            plan.targets.has_tabs |= view.tab.is_some();
            plan.targets
                .tiles
                .push((view, fit, drag::Tile::new(&lab.scene, view, &frame)));
            let geometry = frame.commit().geometry;
            let origin = Point::from((geometry.origin.x, geometry.origin.y));
            let root = &lab.clients[&member].window;
            let projection = Projection {
                target,
                fit,
                page: fit.translation().map(|by| by.area),
                style,
                popup: false,
            };
            if owner && !offscreen {
                // A late modal cannot cover or replace a live hard popup.
                if grabbed == Some(member) {
                    Self::collect_popups(&mut queued.layers, root, origin, Some(projection));
                }
                let foreground = grabbed
                    .filter(|&key| key != member)
                    .and_then(|key| lab.clients.get(&key))
                    .map(|client| &client.window)
                    .filter(|window| lab.family(window) == Some(id))
                    .or_else(|| lab.modal_leaf(&self.space, id));
                let siblings = self.space.elements().rev().filter(|window| {
                    key(window) != member
                        && lab.family(window) == Some(id)
                        && Some(*window) != foreground
                });
                for dialog in foreground.into_iter().chain(siblings) {
                    // Dialog geometry is centered in the parent's committed
                    // geometry and uses its exact displayed scale and origin.
                    let size = buffer::projected_geometry(dialog).size;
                    let offset = Point::from((
                        (geometry.size.width() as i32 - size.w) / 2,
                        (geometry.size.height() as i32 - size.h) / 2,
                    ));
                    Self::collect_window(
                        &mut queued.layers,
                        dialog,
                        origin + offset,
                        Some(Projection {
                            popup: true,
                            ..projection
                        }),
                        true,
                    );
                }
            }
            let menus = owner && grabbed != Some(member);
            if transparent {
                plan.opening_owner |= owner && !plan.picture.sliding();
                // An opening tree gets no input, callbacks or shelf tile on
                // the blank receipt. Its mapped menus have their own pixels.
                if menus && !offscreen {
                    Self::collect_popups(&mut queued.layers, root, origin, Some(projection));
                }
            } else {
                Self::collect_window(&mut queued.layers, root, origin, Some(projection), menus);
            }
            plan.work.push((id, frame.into()));
        }
        plan.picture.retain(
            lab,
            output,
            plan.targets.fullscreen,
            spec.area,
            &mut plan.departing,
        );
    }

    /// Stage one real GPU submission. Admission, failure and presentation
    /// share the same tickets with the synchronous software path below.
    pub(in crate::session) fn stage_workspace(&mut self, id: usize, queued: &mut Queued) {
        let mut plan = self.prepare_workspace(id, queued);
        let lab = self.workspaces.as_ref().unwrap();
        let spec = lab.heads[&id].1;
        if let Some(ghost) = self.drag_preview().and_then(|p| p.ghost)
            && ghost.intersection(spec.area).is_some()
            && let Some(source) = lab.scene.control().grab().and_then(|g| g.target())
        {
            lab.collect_passive(&mut plan.ghost, source, ghost, spec.area);
        }
        plan.picture.measure(
            lab.displayed.get(&plan.output).map(|d| &d.picture),
            spec,
            &queued.layers,
            Invalidation::Surface,
        );
        queued.workspace = Some(plan);
    }

    fn prepare_workspace(&mut self, id: usize, queued: &mut Queued) -> Box<WorkspaceFrame> {
        queued.discard();
        let native = self.native && !self.scene_manual();
        let (mut at, prediction) = if native {
            let now = crate::session::render::clock::now();
            let slot = self.head(id).clock.target(now);
            (slot.unwrap_or(now), slot)
        } else {
            (self.scene_time(), None)
        };
        let lab = self.workspaces.as_ref().expect("workspace session");
        let output = lab.heads[&id].0;
        // Only compare times from the same clock. A fixture can switch
        // to manual time after mapping its first, unanimated picture.
        if native && let Some(shown) = lab.displayed.get(&output) {
            at = at.max(shown.picture.at);
        }
        let workspace = lab.scene.desktop().active(output).expect("connected head");
        let preview = lab.preview_for(output);
        let mut plan = Box::new(WorkspaceFrame {
            magnification: self.frame_magnification(id, output),
            output,
            workspace,
            preview,
            prediction,
            focus_revision: lab.focus_revision,
            opening_owner: false,
            picture: Picture::new(at, lab.profile.is_some()),
            pass: Pass::default(),
            departing: projected::Departing::default(),
            ghost: Vec::new(),
            targets: Targets {
                head: drag::Head::new(&lab.scene, output, lab.heads[&id].1),
                picker: self.picker_mark(id),
                dialog: lab.dialog_mark(output),
                layout: lab.scene.layout(workspace).map(|layout| layout.mode()),
                ..Targets::default()
            },
            work: Vec::new(),
            methods: Vec::new(),
        });
        let switching = matches!(preview, Some(Preview::Switch { .. }))
            || (lab.profile.is_some()
                && lab.displayed.get(&output).is_some_and(|shown| {
                    shown.workspace != workspace
                        || shown.picture.sliding()
                        || shown.picture.swipe_origin.is_some()
                }));
        let grid = if switching {
            let spec = lab.heads[&id].1;
            let head = self
                .heads
                .iter()
                .find(|h| h.id == id)
                .expect("connected output");
            super::super::render::upright_mode(&head.output)
                .and_then(|mode| Grid::new(spec.area, spec.scale, mode.size))
        } else {
            None
        };
        let passive = preview
            .and_then(|preview| lab.preview_pass(id, preview, grid, &mut plan.picture))
            .or_else(|| {
                plan.preview = None;
                self.drag_pass(id)
            });
        if let Some(mut pass) = passive {
            if matches!(plan.preview, Some(Preview::Overview { .. })) {
                plan.targets.labels = lab.navigation.labels();
                plan.targets.overview = Some(Box::new(Overview::prepare(&lab.scene, &pass)));
            }
            queued.layers = mem::take(&mut pass.layers);
            if let Some(pan) = pass.pan {
                plan.targets
                    .passive(&lab.scene, pan, &pass.views, &queued.layers);
            }
            if lab.profile.is_some() {
                if matches!(plan.preview, Some(Preview::Switch { .. })) {
                    plan.picture.remember_swipe(lab, &queued.layers);
                } else {
                    pass.track(&mut plan.picture);
                }
            }
            plan.pass = pass;
        } else {
            self.plan_workspace(queued, &mut plan, grid);
        }
        plan
    }

    pub(in crate::session) fn draw_workspace(
        &mut self,
        id: usize,
        renderer: &mut PixmanRenderer,
        head: &Output,
        image: &mut Image<'static, 'static>,
        queued: &mut Queued,
    ) -> io::Result<()> {
        let mut plan = self.prepare_workspace(id, queued);
        let cursor = self.output_cursor(head, plan.magnification);
        let mut cast = self.begin_cast(id, image, &queued.layers, plan.passive(), cursor.marker);
        let mut below = queued.sample_panels(
            self.layer_surfaces(id, Band::Below, false),
            head,
            renderer,
            image,
        )?;
        let lab = self.workspaces.as_mut().unwrap();
        if plan.passive() {
            projected::compose(
                renderer,
                head,
                image,
                &mut queued.layers,
                projected::Pass::Workspace(
                    &plan.pass.fits,
                    &plan.pass.fills,
                    lab.profile.is_some(),
                    &mut below,
                    None,
                ),
            )?;
            lab.canvases.remove(&plan.output);
        } else if lab.profile.is_some() {
            let prior = lab.displayed.get(&plan.output).map(|d| &d.picture);
            let visuals = plan.picture.software(prior);
            plan.picture.measure(
                prior,
                lab.heads[&id].1,
                &queued.layers,
                Invalidation::Window,
            );
            let scene = projected::Scene {
                visuals: &visuals,
                departing: &mut plan.departing,
                damage: &plan.picture.damage,
                backdrop: &mut below,
                cast: cast.as_mut(),
            };
            let live = lab.canvases.entry(plan.output).or_default().draw(
                renderer,
                head,
                image,
                &mut queued.layers,
                scene,
            )?;
            plan.picture.snapshots.extend(live);
        } else {
            projected::draw(
                renderer,
                head,
                image,
                &mut queued.layers,
                &mut below,
                cast.as_mut(),
            )?;
        }
        if plan.targets.labels.is_some() {
            self.draw_jumps(id, head, image, &mut plan)?;
        } else if plan.dialog() {
            plan.accepted(&queued.layers);
        } else if plan.preview.is_none() {
            plan.accepted(&queued.layers);
            if !plan.passive() {
                plan.methods = MethodFrame::plan(self, &queued.layers, head);
            }
            self.draw_foreground(id, renderer, head, image, &mut plan.targets)?;
            // Input methods stay below the cursor and outside the editor's
            // input/capture list. Pace only drawn nodes.
            for frame in plan.methods.iter_mut().rev() {
                if !frame.queued.layers.is_empty() {
                    projected::compose(
                        renderer,
                        head,
                        image,
                        &mut frame.queued.layers,
                        projected::Pass::Overlay(self.scene_profile().is_some()),
                    )?;
                    frame.queued.pace_layers(id, self.control());
                }
            }
        }
        let mut above = queued.sample_panels(
            self.layer_surfaces(id, Band::Above, plan.fullscreen()),
            head,
            renderer,
            image,
        )?;
        projected::front(
            renderer,
            head,
            image,
            &mut above,
            self.scene_profile().is_some(),
        )?;
        queued.painted_panels(&above, &below);
        if let Some(mark) = plan.picker() {
            self.draw_picker(mark, head, image)?;
        }
        let overlays = self.finish_layers(renderer, head, image, None, cursor)?;
        if !plan.passive() {
            queued.overlays(self, &overlays);
            queued.pace_layers(id, self.control());
        }
        if let Some(draft) = cast {
            self.stage_cast(draft, &overlays, renderer);
        }
        // Unbounded client cursor images must never obscure the selection.
        if plan.dialog() {
            self.draw_dialog(id, head, image, &mut plan)?;
        }
        // The retained desktop and any capture draft stay at native resolution.
        magnification::apply(image, plan.magnification);
        queued.workspace = Some(plan);
        Ok(())
    }

    pub(in crate::session) fn submit_workspace(&mut self, id: usize) {
        let mut queued = mem::take(&mut self.head(id).queued);
        let lab = self.workspaces.as_deref_mut().expect("workspace session");
        let plan = queued.workspace.as_mut().expect("drawn frame");
        if let Some(layers) = &mut plan.targets.passive {
            *layers = mem::take(&mut queued.layers);
        }
        if !plan.passive() {
            let control = lab.scene.control();
            for (window, work) in &mut plan.work {
                let Submission::Visible(frame) = *work else {
                    unreachable!()
                };
                let member = lab.members[window];
                let surface = lab.clients.get_mut(&member).unwrap().surface_mut().unwrap();
                if queued
                    .layers
                    .iter()
                    .any(|layer| layer.projection.is_some_and(|p| p.target == frame.target()))
                {
                    assert!(surface.submit(control, &frame));
                } else {
                    *work = surface
                        .submit_culled(control, &frame)
                        .expect("current cull")
                        .into();
                }
            }
            for (&window, member) in &lab.members {
                let surface = lab.clients.get_mut(member).unwrap().surface_mut().unwrap();
                if let Some(absent) = surface.submit_exclusion(control, plan.output) {
                    plan.work.push((window, absent.into()));
                }
            }
        }
        self.head(id).queued = queued;
    }

    // KMS reported a physical replacement with no usable scene receipt.
    // Do not run this on rejection before scanout: the old pixels and
    // input still agree in that case. Leave unrelated heads live.
    pub(in crate::session) fn withdraw_scanout(&mut self, id: usize) {
        self.dirty = true;
        self.absolute_output_lost(id);
        if !self.locked() {
            if self.workspaces.is_some() {
                self.retire_workspace_input(id);
                self.retire_workspace_focus(id);
            } else {
                self.retire_plain_capture(id);
            }
        }
        let head = self.heads.iter_mut().find(|head| head.id == id).unwrap();
        for panel in head.shell.drain(..) {
            head.output.leave(&panel.surface);
        }
        self.layers.retain(|layer| {
            if layer.output != Some(id) {
                return true;
            }
            head.output.leave(&layer.surface);
            false
        });
        if let Some(lab) = &mut self.workspaces {
            let output = lab.heads[&id].0;
            lab.canvases.remove(&output);
            lab.methods.retain(|shown| shown.head != id);
            if let Some(shown) = lab.displayed.remove(&output) {
                lab.withheld.insert(
                    output,
                    super::Withheld {
                        workspace: shown.workspace,
                        switches: shown.switches,
                        dialog: shown.targets.dialog.is_some(),
                    },
                );
            }
            self.reconcile_dialog();
        } else if self
            .focused()
            .is_some_and(|window| !self.layers.iter().any(|layer| layer.window == *window))
        {
            self.focus(None);
        }
        if !self.locked() {
            self.retire_hidden_panels(id);
            self.sync_layer_input();
            self.refocus();
        }
        self.sync_seat();
    }

    // KMS scanned out an image whose shell or privacy state was withdrawn.
    // The previous selection no longer proves what the user can see. A
    // failed submission, by contrast, leaves the displayed image intact.
    pub(in crate::session) fn invalidate_navigation(&mut self, id: usize) {
        // The failed receipt may describe pixels already scanned out. It
        // cannot authorize a row, but a clean frame must still replace it.
        let rejected = self
            .head(id)
            .queued
            .workspace
            .as_ref()
            .and_then(|plan| plan.targets.dialog);
        if let Some(lab) = &mut self.workspaces
            && let Some((output, _)) = lab.heads.get(&id)
            && let Some(shown) = lab.displayed.get_mut(output)
        {
            lab.input.retire_touch(id);
            lab.interaction.retire_click(*output);
            shown.targets.head = None;
            shown.targets.invalidate_overview();
            if let Some(mut mark) = rejected.or(shown.targets.dialog) {
                mark.painted = false;
                shown.targets.dialog = Some(mark);
            }
        }
    }

    pub(in crate::session) fn discard_workspace(&mut self, id: usize) {
        let plan = self
            .head(id)
            .queued
            .workspace
            .take()
            .expect("submitted frame");
        let lab = self.workspaces.as_mut().unwrap();
        lab.canvases.remove(&plan.output);
        // Discarding a pending first zoom can unblock a different head.
        self.dirty |= plan.magnification.shift() != 0;
        lab.resolve(*plan, false);
    }

    // A family tile may cross the seam before its centered modal or
    // remembered float. Check the actual window after publishing layers,
    // exactly as focus restoration will, before consuming its request.
    fn waiting_for_slide_owner(&self, output: OutputId) -> bool {
        let lab = self.workspaces.as_ref().unwrap();
        let Some(shown) = lab.displayed.get(&output).filter(|d| d.picture.sliding()) else {
            return false;
        };
        let control = lab.scene.control();
        if let Some(target) = lab
            .scene
            .desktop()
            .focused(shown.workspace)
            .and_then(|id| control.owner(id))
            && shown.picture.visuals.iter().any(|v| v.target == target)
        {
            return self.presented_window(target, None).is_none();
        }
        let owner = |target| control.role(target) == Some(Role::Owner);
        shown.picture.visuals.iter().any(|v| owner(v.target))
            && !shown.targets.tiles.iter().any(|(v, ..)| owner(v.target))
    }

    pub(in crate::session) fn confirm_workspace(&mut self, id: usize, vblank: Option<u32>) {
        let time = vblank.unwrap_or_else(|| self.scene_time().as_millis() as u32);
        let mut queued = mem::take(&mut self.head(id).queued);
        let mut plan = queued.workspace.take().expect("submitted frame");
        let methods = mem::take(&mut plan.methods);
        let publish = !plan.passive();
        let fullscreen = plan.fullscreen();
        // Removing a pin or an overlay retires its input layer immediately.
        // It cannot expose the pixels behind it until the reveal flips.
        plan.targets.fullscreen_exposed = plan
            .targets
            .fullscreen
            .is_some_and(|target| self.fullscreen_exposed(id, target, &queued));
        let output = plan.output;
        let revision = plan.focus_revision;
        let lab = self.workspaces.as_mut().unwrap();
        let opening_owner = plan.opening_owner;
        #[cfg(feature = "test-input")]
        if !self.native {
            lab.callback_clock = super::background::VirtualClock::accepted(vblank, lab.manual);
        }
        let refresh = lab.shelf_changed(output, &plan.targets);
        // Passive frames keep the canonical layers for input recovery, not
        // for presentation on a slower projector. Revoke once on entry, even
        // if the user exits overview before that projector's next flip.
        if !publish
            && !self.mirrors.is_empty()
            && lab
                .displayed
                .get(&output)
                .is_none_or(|old| old.preview.is_none() && !old.targets.is_passive())
        {
            self.mirrors.withdraw(id);
        }
        if let Some(old) = lab.displayed.get(&output)
            && old.magnification != plan.magnification
        {
            lab.input.retire_touch(id);
            // A sibling may have already drawn its unzoomed view while
            // waiting for this head to release the camera.
            self.dirty |= plan.magnification.shift() == 0 && lab.zoom != Default::default();
        }
        let cleared_dialog = !plan.dialog()
            && (lab.withheld.get(&output).is_some_and(|lost| lost.dialog)
                || lab
                    .displayed
                    .get(&output)
                    .is_some_and(|old| old.targets.dialog.is_some()));
        let picker = plan.picker();
        let swiping = lab.navigation.swipe_origin() == Some(plan.workspace);
        let align_insertion = publish
            && plan
                .targets
                .layout
                .is_some_and(|mode| mode.is_strip() || mode == Mode::Split)
            && lab.displayed.get(&output).is_none_or(|old| {
                old.workspace != plan.workspace
                    || old.targets.layout != plan.targets.layout
                    || old.targets.is_passive()
            });
        // Keep these layers in the pending queue through admission. An
        // unmap before the fence retires must still withdraw the image.
        if queued.withdrawn {
            // KMS already accepted the unpruned pixels. A disappearing
            // overlay must not make the tile behind it interactive.
            lab.interaction.retire_click(output);
            plan.targets.head = None;
            if plan.targets.overview.is_some() {
                lab.input.retire_touch(id);
                plan.targets.invalidate_overview();
            }
            self.dirty = true;
        } else if let Some(cards) = &mut plan.targets.overview {
            cards.present(&mut plan.pass, &mut queued.layers);
        }
        lab.resolve(*plan, true);
        // A queued frame can change the visible axis even after policy
        // has returned to the mode under which this swipe started.
        let cancel_swipe = swiping && lab.current_mode(output).is_none();
        let shell_changed = queued.present_shell(self.head(id));
        // An older queued image containing the outgoing owner cannot
        // stand in for the newer frame that actually replaces it.
        let outgoing = publish
            && self.focused().is_some_and(|window| {
                queued
                    .layers
                    .iter()
                    .any(|layer| layer.window == *window && !layer.current(self))
            });
        if publish {
            queued.retain_current(self, None);
            let head = self.heads.iter_mut().find(|head| head.id == id).unwrap();
            head.queued = queued;
            Self::replace_layers(&mut self.layers, head, time);
        } else {
            // Only stationary shell surfaces are paced in a passive pass.
            // Keep the canonical window layers until a real replacement.
            queued.finish_callbacks(time);
            queued.discard();
            self.head(id).queued = queued;
        }
        if shell_changed && !self.locked() {
            if fullscreen {
                self.retire_hidden_panels(id);
            }
            self.sync_layer_input();
        }
        if cancel_swipe {
            self.cancel_navigation();
        }
        if publish && !outgoing && !self.locked() && !self.layer_focused() {
            self.confirm_dialog(output);
            // The first opening sample has no client layer. It is not an
            // empty workspace: leave focus pending for the first visible
            // flip, subject to the same focus revision as any other flip.
            if !opening_owner && !self.waiting_for_slide_owner(output) {
                self.confirm_workspace_focus(output, revision);
            }
            // A second head can flip before the dialog clears here. Ask
            // for a new focus receipt now that the barrier is gone.
            if cleared_dialog && self.workspaces.as_ref().unwrap().pending_focus.is_some() {
                self.dirty = true;
            }
            // A late flip can hand the keyboard to a different tile. A
            // returning layout can retain it without a second keyboard.enter.
            if align_insertion
                && let Some(target) = self.focused_target().filter(|t| t.output == output)
                && self.focused().and_then(|w| self.visible_owner(w)) == Some(output)
            {
                let lab = self.workspaces.as_mut().unwrap();
                if lab.current_mode(output).is_some() {
                    let placement = target.placement;
                    lab.scene
                        .layout_mut(placement.workspace)
                        .unwrap()
                        .resume(placement.window);
                }
            }
        }
        self.sync_seat();
        self.confirm_methods(id, methods, time);
        self.confirm_click(output);
        // Hover uses the presented layers. A window can move under a
        // stationary pointer, or the prompt can be dismissed mid-flight.
        if (picker.is_some() || self.picking()) && picker != self.picker_mark(id) {
            self.dirty = true;
        }
        if refresh
            && !self.locked()
            && self.pointer_inside
            && self
                .space
                .output_under(self.pointer.current_location())
                .any(|output| {
                    self.heads
                        .iter()
                        .any(|head| head.id == id && head.output == *output)
                })
        {
            self.update_drag(Instant::now());
        }
    }
}

impl Workspaces {
    pub(in crate::session) fn revoke_scene(&mut self) {
        self.canvases.clear();
        self.displayed.clear();
        self.withheld.clear();
        self.dialog = None;
        self.pages.clear();
        self.ghost = None;
        self.methods.clear();
        self.background.pause();
        self.waiting.clear();
        self.cap = None;
    }

    fn resolve(&mut self, plan: WorkspaceFrame, presented: bool) {
        if presented
            && self.followers.contains(&plan.output)
            && !plan.passive()
            && self.scene.desktop().active(plan.output) == Some(plan.workspace)
        {
            self.followers.remove(&plan.output);
        }
        for (window, work) in plan.work {
            let Some(member) = self.members.get(&window) else {
                // Unmap or reparent retired this entire submission history.
                continue;
            };
            let surface = self.clients.get_mut(member).unwrap().surface_mut().unwrap();
            if presented {
                assert!(surface.present(work));
            } else {
                assert!(surface.discard(work));
            }
        }
        if presented {
            let prior = self
                .withheld
                .remove(&plan.output)
                .map(|prior| (prior.workspace, prior.switches))
                .or_else(|| {
                    self.displayed
                        .get(&plan.output)
                        .map(|prior| (prior.workspace, prior.switches))
                });
            let switches = prior.map_or(0, |(workspace, n)| {
                n + u64::from(workspace != plan.workspace)
            });
            self.displayed.insert(
                plan.output,
                Displayed {
                    magnification: plan.magnification,
                    picture: plan.picture,
                    focus_revision: plan.focus_revision,
                    targets: plan.targets,
                    workspace: plan.workspace,
                    preview: plan.preview,
                    switches,
                },
            );
        }
    }
}

impl Session {
    #[cfg(test)]
    pub(in crate::session) fn present_workspaces(&mut self) -> io::Result<()> {
        self.present_workspace_heads(true, Instant::now())
    }

    pub(in crate::session) fn present_workspace_heads(
        &mut self,
        all: bool,
        now: Instant,
    ) -> io::Result<()> {
        let state = &mut self.state;
        for output in &mut self.outputs {
            let id = output.id;
            if !all && !state.virtual_deadline(id).is_some_and(|time| time <= now) {
                continue;
            }
            state.draw_head(id, &mut self.renderer, &output.head, &mut output.image)?;
            if state.head(id).queued.workspace.is_some() {
                state.submit_workspace(id);
            }
            state.confirm_scene(id, None);
        }
        if all {
            state.workspace_admitted();
        }
        #[cfg(feature = "test-input")]
        {
            state.workspaces.as_mut().unwrap().frame += 1;
        }
        if !state.locked() {
            state.refocus();
        }
        Ok(())
    }

    /// Number of completed multi-head lab frames.
    #[cfg(feature = "test-input")]
    pub fn workspace_frame(&self) -> Option<u64> {
        Some(self.state.workspaces.as_ref()?.frame)
    }

    /// RGB from the actual headless image at physical pixel coordinates.
    #[cfg(feature = "test-input")]
    pub fn workspace_pixel(&self, head: usize, x: usize, y: usize) -> Option<[u8; 3]> {
        if self.state.virtual_display.is_some() {
            return None;
        }
        self.workspace_output(head)?;
        let image = &self.outputs.iter().find(|output| output.id == head)?.image;
        if x >= image.width() || y >= image.height() {
            return None;
        }
        let index = y * (image.stride() / size_of::<u32>()) + x;
        // SAFETY: VirtualOutput owns the native X8R8G8B8 allocation. The
        // coordinates are in bounds, stride is in bytes, and the shared
        // session borrow excludes the synchronous renderer for this read.
        let pixel = unsafe { *image.data().add(index) };
        let [_, red, green, blue] = pixel.to_be_bytes();
        Some([red, green, blue])
    }
}
