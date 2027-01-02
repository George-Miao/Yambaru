//! Front to back, shared by pixel composition and cursor targeting. A commit
//! does not replace these bounds until its presentation is confirmed.

use std::rc::Rc;
use std::time::Duration;

use smithay::desktop::{PopupManager, Space, Window};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{
    SurfaceAttributes, SurfaceData, TraversalAction, get_parent, with_states,
    with_surface_tree_downward,
};
use yambaru_core::control::{Lifetime, Role, Target};
use yambaru_core::presented::Hit;

use super::input::Regions;
use super::projected::Projection;
use super::workspaces::WorkspaceFrame;
use super::{State, buffer, cast, layer, lock};

type Location = Point<i32, Logical>;

pub(super) struct Layer {
    pub surface: WlSurface,
    pub bounds: Rectangle<i32, Logical>,
    pub(super) window: Window,
    pub(super) regions: Regions,
    paced_through: Option<u64>,
    pub output: Option<usize>,
    pub projection: Option<Projection>,
    pub(super) lifetime: Option<Lifetime>,

    // A painted preview stays inert until explicitly selected by the seat
    // or replaced by an owner frame. Election alone grants no input.
    pub(super) preview: bool,
}

pub(super) fn mapped_under(surface: &WlSurface, root: &WlSurface) -> bool {
    let mapped = |surface: &WlSurface| {
        surface.is_alive()
            && with_states(surface, |data| {
                super::subsurface::visible(data) && buffer::view(data).is_some()
            })
    };
    if !mapped(surface) {
        return false;
    }
    if surface == root {
        return true;
    }
    let mut parent = get_parent(surface);
    while let Some(surface) = parent {
        if !mapped(&surface) {
            return false;
        }
        if surface == *root {
            return true;
        }
        parent = get_parent(&surface);
    }
    false
}

impl Layer {
    pub fn current(&self, state: &State) -> bool {
        let Some(projection) = self.projection else {
            return true;
        };
        let Some(lab) = state.workspaces.as_ref() else {
            return false;
        };
        let target = projection.target;
        self.lifetime.is_some()
            && lab.scene.control().lifetime(target) == self.lifetime
            && lab.family(&self.window) == Some(target.placement.window)
    }

    pub(super) fn permits_input(&self, state: &State) -> bool {
        !self.preview
            || self
                .lifetime
                .is_some_and(|member| state.control().is_some_and(|c| c.selected(member)))
    }

    fn accepts(&self, state: &State, hit: Hit) -> bool {
        // A live preview can still request a transfer. A newly elected
        // owner cannot forward the same pixels as a client hit.
        (hit == Hit::Preview || self.permits_input(state)) && state.modal_allows(&self.window)
    }

    pub(super) fn hit_key(&self) -> impl PartialEq + '_ {
        (
            &self.surface,
            self.bounds,
            self.lifetime,
            self.preview,
            self.projection.map(|p| (p.target, p.fit, p.page, p.popup)),
        )
    }

    // Overview rearrangement follows the sampled body. A client may choose
    // a smaller input region, but that cannot expose another window's tile.
    pub(super) fn body(&self, point: Point<f64, Logical>) -> Option<Point<f64, Logical>> {
        let projection = self.projection?;
        if !projection.contains(point) {
            return None;
        }
        let local = self.local(point);
        (local.x >= 0.
            && local.y >= 0.
            && local.x < f64::from(self.bounds.size.w)
            && local.y < f64::from(self.bounds.size.h))
        .then_some(local)
    }

    // Passive drag layers still honor the input region, without granting
    // client input or issuing a serial.
    pub(super) fn contains(&self, point: Point<f64, Logical>) -> bool {
        self.body(point).is_some_and(|local| {
            self.regions
                .input
                .as_ref()
                .is_none_or(|region| region.contains(local.to_i32_floor()))
        })
    }

    pub fn local(&self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        match self.projection {
            Some(projection) => projection.local(self.bounds, point),
            None => point - self.bounds.loc.to_f64(),
        }
    }

    pub fn global(&self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        match self.projection {
            Some(projection) => projection.global(self.bounds, point),
            None => point + self.bounds.loc.to_f64(),
        }
    }
}

// Pending layers participate in destruction, but never in hit testing. The
// callback prefixes remain in Smithay until a real flip: a discarded frame
// leaves them available to the replacement, including after a hotplug.
#[derive(Default)]
pub(super) struct Queued {
    pub layers: Vec<Layer>,
    pub shell: Vec<Rc<layer::Surface>>,
    pub key: Option<(u64, u64)>,
    pub rendering: Option<yambaru_render::Target>,
    pub workspace: Option<Box<WorkspaceFrame>>,

    // Bound at composition, not submission or vblank. Black has a lock
    // receipt too, but never a drawn surface or a frame grant.
    pub lock: Option<lock::Frame>,
    pub cast: Option<cast::Indicator>,

    pub drawn: Option<WlSurface>,
    pub(super) withdrawn: bool,
    callbacks: Vec<(WlSurface, WlCallback)>,
}

impl Queued {
    // Called only after the GPU compared visible surface commits (including
    // their input regions). A clipped ancestor may still move a child by
    // less than one output pixel. Publish its new local coordinates on a
    // real flip, just as for a callback whose new attachment failed.
    pub fn needs_surface_receipt(&self, state: &State, id: usize, passive: bool) -> bool {
        if !self.callbacks.is_empty() {
            return true;
        }
        if passive {
            return false;
        }
        let shown = state.layers.iter().filter(|layer| layer.output == Some(id));
        self.layers
            .iter()
            .map(Layer::hit_key)
            .ne(shown.map(Layer::hit_key))
    }

    pub fn discard(&mut self) {
        self.layers.clear();
        self.shell.clear();
        self.callbacks.clear();
        self.key = None;
        self.rendering = None;
        self.workspace = None;
        self.lock = None;
        self.cast = None;
        self.drawn = None;
        self.withdrawn = false;
    }

    // Once KMS accepts a buffer only a real flip or teardown can retire it.
    // Before that point, never submit pixels from a withdrawn role.
    pub fn revoked(&self) -> Option<yambaru_render::Target> {
        // The renderer resolves any admitted workspace ticket before
        // discarding the withdrawn scene and its callback prefixes.
        self.rendering.filter(|_| self.withdrawn)
    }

    pub(super) fn retire(&mut self, surface: &WlSurface) -> bool {
        let mut removed = self.drawn.as_ref() == Some(surface);
        self.layers.retain(|layer| {
            removed |= layer.surface == *surface;
            layer.surface != *surface
        });
        self.callbacks.retain(|(root, _)| {
            removed |= root == surface;
            root != surface
        });
        removed
    }

    pub fn retain_current(&mut self, state: &State, root: Option<&WlSurface>) {
        self.layers.retain(|layer| {
            if layer.current(state)
                && layer.surface.is_alive()
                && root.is_none_or(|root| mapped_under(&layer.surface, root))
            {
                return true;
            }
            self.callbacks.retain(|(root, _)| root != &layer.surface);
            false
        });
    }

    pub fn pace(&mut self, surface: &WlSurface, data: &SurfaceData) {
        if let Some(last) = last_callback(data) {
            self.callbacks.push((surface.clone(), last));
        }
    }

    pub(super) fn painted_panels(
        &mut self,
        above: &[Option<super::projected::Sample>],
        below: &[Option<super::projected::Sample>],
    ) {
        // The software path imports the backdrop first. Publish the same
        // front-to-back input and callback order as the GPU.
        self.shell.rotate_left(below.len());
        let mut drawn = above.iter().chain(below);
        self.shell.retain(|item| {
            if drawn.next().unwrap().is_none() {
                return false;
            }
            if let Some(last) = with_states(&item.surface, last_callback) {
                self.callbacks.push((item.surface.clone(), last));
            }
            true
        });
    }

    // A parent can reposition or restack its desynchronized descendants
    // without advancing any of their commit serials. Existing requests
    // still belong to this receipt, but new ones need the next placement.
    pub(super) fn invalidate_placement(&mut self, window: &Window) {
        for layer in &mut self.layers {
            if layer.window == *window {
                layer.paced_through = None;
            }
        }
    }

    // The client committed only a request to draw again. The next flip
    // can pace it if that exact surface state was sampled. Keep the new
    // callback in Smithay until confirmation, including on cancellation.
    pub(super) fn extend_frame(&mut self, surface: &WlSurface, previous: u64) -> bool {
        if self.withdrawn
            || self.workspace.is_none()
            || (self.key.is_none() && self.rendering.is_none())
        {
            return false;
        }
        let Some(layer) = self
            .layers
            .iter_mut()
            .find(|layer| layer.surface == *surface && layer.paced_through == Some(previous))
        else {
            return false;
        };
        let last = with_states(surface, last_callback).expect("committed frame request");
        layer.paced_through = Some(previous + 1);
        if let Some((_, end)) = self.callbacks.iter_mut().find(|(s, _)| s == surface) {
            *end = last;
        } else {
            self.callbacks.push((surface.clone(), last));
        }
        true
    }

    pub fn pace_layers(&mut self, id: usize, control: Option<&yambaru_core::control::Control>) {
        for layer in &mut self.layers {
            layer.output = Some(id);
            if let (Some(projection), Some(control)) = (layer.projection, control) {
                layer.lifetime = control.lifetime(projection.target);
                layer.preview = control.role(projection.target) == Some(Role::Preview);
            }
            let request = with_states(&layer.surface, |data| {
                layer.paced_through = buffer::primary(data).map(|(commit, _)| commit.serial);
                last_callback(data)
            });
            if let Some(last) = request {
                self.callbacks.push((layer.surface.clone(), last));
            }
        }
    }

    pub fn present(&mut self, layers: &mut Vec<Layer>, id: usize, output: &Output, time: u32) {
        layers.retain(|layer| {
            if layer.output.is_some_and(|other| other != id) {
                return true;
            }
            if !self.layers.iter().any(|next| next.surface == layer.surface) {
                output.leave(&layer.surface);
            }
            false
        });
        for layer in &self.layers {
            output.enter(&layer.surface);
        }
        layers.append(&mut self.layers);
        self.finish_callbacks(time);
        self.key = None;
    }

    pub(super) fn finish_callbacks(&mut self, time: u32) {
        for (surface, last) in self.callbacks.drain(..) {
            complete(&surface, &last, time);
        }
    }

    pub fn overlays(&mut self, state: &State, drawn: &super::render::DrawnOverlays) {
        let mut overlay = |root| {
            overlay_callbacks(root, |surface, last| {
                if drawn.contains(surface) {
                    self.callbacks.push((surface.clone(), last));
                }
            });
        };
        if let CursorImageStatus::Surface(cursor) = state.visible_cursor() {
            overlay(cursor);
        }
        if let Some(icon) = state.drag_icon() {
            overlay(icon);
        }
    }
}

pub(super) fn last_callback(data: &SurfaceData) -> Option<WlCallback> {
    data.cached_state
        .get::<SurfaceAttributes>()
        .current()
        .frame_callbacks
        .last()
        .cloned()
}

fn overlay_callbacks(root: &WlSurface, mut pending: impl FnMut(&WlSurface, WlCallback)) {
    buffer::with_tree(
        root,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |surface, data, _| {
            if let Some(last) = last_callback(data) {
                pending(surface, last);
            }
        },
        |_, _, _| true,
    );
}

pub(super) fn complete(surface: &WlSurface, last: &WlCallback, time: u32) {
    if !surface.is_alive() || !last.is_alive() {
        return;
    }
    with_states(surface, |data| {
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let callbacks = &mut attrs.current().frame_callbacks;
        // Another head may already have drained any prefix, including all
        // of it. A count would then incorrectly grant a newer commit's frame.
        let Some(end) = callbacks.iter().position(|callback| callback == last) else {
            return;
        };
        for callback in callbacks.drain(..=end) {
            callback.done(time);
        }
    });
}

fn bounds(data: &SurfaceData, origin: &Location) -> Option<Rectangle<i32, Logical>> {
    if !super::subsurface::visible(data) {
        return None;
    }
    let view = buffer::view(data)?;
    Some(Rectangle::new(*origin + view.offset, view.dst))
}

pub(super) fn tree(layers: &mut Vec<Layer>, window: &Window, root: &WlSurface, origin: Location) {
    buffer::with_tree(
        root,
        origin,
        |_, data, origin| match bounds(data, origin) {
            Some(rect) => TraversalAction::DoChildren(rect.loc),
            None => TraversalAction::SkipChildren,
        },
        |surface, data, origin| {
            if let Some(bounds) = bounds(data, origin) {
                let regions = buffer::regions(data);
                layers.push(Layer {
                    surface: surface.clone(),
                    bounds,
                    window: window.clone(),
                    regions,
                    paced_through: None,
                    output: None,
                    projection: None,
                    lifetime: None,
                    preview: false,
                });
            }
        },
        |_, _, _| true,
    );
}

struct PopupOrder(u64);

pub(super) fn popup_trees(
    root: &WlSurface,
    origin: Location,
    mut visit: impl FnMut(&WlSurface, Location),
) {
    let mut popups: Vec<_> = PopupManager::popups_for_surface(root).collect();
    // A parent always predates its children. Smithay walks older
    // siblings first, but the newest popup must be above all of them.
    popups.sort_unstable_by_key(|(popup, _)| {
        with_states(popup.wl_surface(), |data| {
            data.data_map.get::<PopupOrder>().unwrap().0
        })
    });
    for (popup, location) in popups.into_iter().rev() {
        let offset = with_states(popup.wl_surface(), |data| {
            buffer::sample(data).map(|sample| sample.geometry.unwrap_or_default().loc)
        })
        .unwrap_or_else(|| popup.geometry().loc);
        visit(popup.wl_surface(), origin + location - offset);
    }
}

impl State {
    // Use the front-to-back receipt, not keyboard focus, input regions or
    // speculative geometry. Count a covered area conservatively even when a
    // foreground window may be translucent. Popups have their own clip.
    pub(super) fn exposed(&self, layer: &Layer, above: &[Layer]) -> bool {
        let Some(head) = self.heads.iter().find(|head| Some(head.id) == layer.output) else {
            return false;
        };
        let Some(mode) = super::render::upright_mode(&head.output) else {
            return false;
        };
        let screen = Rectangle::from_size(mode.size);
        let origin = head.output.current_location().to_f64();
        let scale = head.output.current_scale().fractional_scale();
        let grouped = self.scene_profile().is_some();
        let pixels = |item: &Layer| {
            let projection = item.projection?;
            let raster = if grouped {
                projection.grouped(item.bounds, origin, scale, screen, None)
            } else {
                projection.raster(item.bounds, origin, scale, screen, None)
            };
            raster.map(|raster| raster.visible)
        };
        let Some(area) = pixels(layer) else {
            return false;
        };
        let mut cover = above
            .iter()
            .filter(|other| other.output == layer.output)
            .filter_map(pixels)
            .filter(|rect| area.overlaps(*rect))
            .peekable();
        match cover.peek() {
            None => true,
            Some(rect) if rect.contains_rect(area) => false,
            Some(_) => !area.subtract_rects(cover).is_empty(),
        }
    }

    pub(super) fn has_callbacks(&self) -> bool {
        let pending = |data: &SurfaceData| {
            !data
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .is_empty()
        };
        if self
            .layers
            .iter()
            .chain(self.ime_layers())
            .any(|layer| with_states(&layer.surface, pending))
        {
            return true;
        }
        let CursorImageStatus::Surface(cursor) = self.visible_cursor() else {
            return false;
        };
        // Cursor surfaces are drawn separately from the window layers. The
        // frame grant covers their entire tree, not just the cursor root.
        let mut found = false;
        buffer::with_tree(
            cursor,
            (),
            |_, data, _| {
                if pending(data) {
                    found = true;
                    TraversalAction::Break
                } else {
                    TraversalAction::DoChildren(())
                }
            },
            |_, _, _| {},
            |_, _, _| true,
        );
        found
    }

    pub(super) fn track_order(&mut self, surface: &WlSurface) {
        self.popup_order += 1;
        with_states(surface, |data| {
            data.data_map
                .insert_if_missing(|| PopupOrder(self.popup_order))
        });
    }

    pub(super) fn icon_callbacks(&self) -> bool {
        let mut found = false;
        if let Some(icon) = self.drag_icon() {
            overlay_callbacks(icon, |_, _| found = true);
        }
        found
    }

    fn collect_layers(space: &Space<Window>, layers: &mut Vec<Layer>) {
        layers.clear();
        for window in space.elements().rev() {
            let origin = space.element_location(window).unwrap();
            Self::collect_window(layers, window, origin, None, true);
        }
    }

    pub(super) fn collect_window(
        layers: &mut Vec<Layer>,
        window: &Window,
        origin: Location,
        projection: Option<Projection>,
        owner: bool,
    ) {
        if owner {
            Self::collect_popups(layers, window, origin, projection);
        }
        let root = window.toplevel().unwrap().wl_surface();
        let start = layers.len();
        let geometry = if projection.is_some() {
            buffer::projected_geometry(window)
        } else {
            buffer::geometry(window)
        };
        tree(layers, window, root, origin - geometry.loc);
        if projection.is_some() {
            for layer in &mut layers[start..] {
                layer.projection = projection;
            }
        }
    }

    pub(super) fn collect_popups(
        layers: &mut Vec<Layer>,
        window: &Window,
        origin: Location,
        projection: Option<Projection>,
    ) {
        let root = window.toplevel().unwrap().wl_surface();
        let start = layers.len();
        popup_trees(root, origin, |popup, position| {
            tree(layers, window, popup, position)
        });
        if let Some(projection) = projection {
            for layer in &mut layers[start..] {
                layer.projection = Some(Projection {
                    popup: true,
                    ..projection
                });
            }
        }
    }

    pub(super) fn publish(&mut self) {
        Self::collect_layers(&self.space, &mut self.layers);
        self.refocus();
    }

    pub(super) fn stage(&self, id: usize, bounds: Rectangle<i32, Logical>, queued: &mut Queued) {
        queued.discard();
        Self::collect_layers(&self.space, &mut queued.layers);
        queued.layers.retain(|layer| layer.bounds.overlaps(bounds));
        queued.pace_layers(id, None);
    }

    pub(super) fn revoke_scene(&mut self) {
        // Leave admitted work intact. Its owner must still retire the exact
        // tickets and leases, even though the scene can no longer publish.
        for layer in self.layers.drain(..) {
            if let Some(head) = self.heads.iter().find(|head| Some(head.id) == layer.output) {
                head.output.leave(&layer.surface);
            }
        }
        if let Some(lab) = &mut self.workspaces {
            lab.revoke_scene();
        }
        self.dirty = true;
    }

    pub(super) fn discard_scene(&mut self, id: usize) {
        // Unlike a declined submission, an invalidated flip may already
        // have replaced the physical image. Neither copy is authoritative.
        self.clear_mirror_paint(Some(id));
        self.reject_cast(id);
        if self.head(id).queued.workspace.is_some() {
            self.discard_workspace(id);
        }
        self.head(id).queued.discard();
    }

    pub(super) fn flipped(&mut self, generation: u64, frame: u64, time: Duration) -> bool {
        let Some(head) = self
            .heads
            .iter()
            .find(|head| head.queued.key == Some((generation, frame)))
        else {
            return false;
        };
        let published = self.confirm_scene(head.id, Some(time));
        if published && !self.locked() {
            self.refocus();
        }
        published
    }

    // Both a synchronous virtual presentation and a KMS flip consume the
    // painted receipt. A pre-transition KMS buffer can still reach scanout;
    // retire it without granting callbacks or swallowing the new repaint.
    pub(super) fn confirm_scene(&mut self, id: usize, stamp: Option<Duration>) -> bool {
        let index = self.heads.iter().position(|head| head.id == id).unwrap();
        let queued = &self.heads[index].queued;
        if self.workspaces.is_some()
            && (queued.lock != Some(self.lock_frame(id))
                || !self.cast_allows_flip(id, queued.cast)
                || !queued.shell_current(self))
        {
            self.invalidate_navigation(id);
            self.discard_scene(id);
            self.dirty = true;
            return false;
        }
        let queued = &mut self.heads[index].queued;
        let frame = queued.lock.take();
        let drawn = queued.drawn.take();
        let cast = queued.cast.take();
        let vblank = stamp.map(|time| time.as_millis() as u32);
        if queued.workspace.is_some() {
            self.confirm_workspace(id, vblank);
        } else {
            let time = vblank.unwrap_or_else(|| self.scene_time().as_millis() as u32);
            Self::replace_layers(&mut self.layers, &mut self.heads[index], time);
        }
        if let Some(frame) = frame {
            self.lock_presented(frame, drawn.as_ref());
        }
        if let Some(cast::Indicator::Active(frame)) = cast {
            self.cast_presented(frame);
        }
        // A local still, unlike a portal stream, has no sharing indicator.
        self.confirm_cast(id, stamp);
        true
    }

    pub(super) fn replace_layers(layers: &mut Vec<Layer>, head: &mut super::Head, time: u32) {
        head.queued.present(layers, head.id, &head.output, time);
    }

    fn hit(&self, location: Point<f64, Logical>) -> Option<(&Layer, Hit)> {
        self.front(location)
            .filter(|(layer, hit)| layer.accepts(self, *hit))
    }

    pub(super) fn blocked_hit(&self, location: Point<f64, Logical>) -> bool {
        self.front(location)
            .is_some_and(|(layer, hit)| !layer.accepts(self, hit))
    }

    pub(super) fn front(&self, location: Point<f64, Logical>) -> Option<(&Layer, Hit)> {
        if self.locked() || self.navigation_blocked() {
            return None;
        }
        let output = self.space.output_under(location).next()?;
        let head = self.heads.iter().find(|head| head.output == *output)?;
        if self.awaiting_group_frame(head.id) {
            return None;
        }
        let (layer, hit) = self.layers.iter().find_map(|layer| {
            if layer.output.is_some_and(|id| id != head.id) || !layer.surface.is_alive() {
                return None;
            }
            let hit = if let Some(projection) = layer.projection {
                if !layer.current(self) {
                    return None;
                }
                projection.hit(layer.bounds, location, self.control()?)?
            } else {
                if !layer.bounds.to_f64().contains(location) {
                    return None;
                }
                let local = layer.local(location);
                Hit::Owner {
                    x: local.x,
                    y: local.y,
                }
            };
            if let Hit::Owner { x, y } = hit
                && layer.permits_input(self)
                && layer.regions.input.as_ref().is_some_and(|region| {
                    !region.contains(Point::<f64, Logical>::from((x, y)).to_i32_floor())
                })
            {
                return None;
            }
            Some((layer, hit))
        })?;
        if let Some(projection) = layer.projection
            && self.retired_tile_at(location, Some(projection.target))
        {
            return None;
        }
        Some((layer, hit))
    }

    pub(super) fn layer_at(&self, location: Point<f64, Logical>) -> Option<&Layer> {
        let (layer, hit) = self.hit(location)?;
        matches!(hit, Hit::Owner { .. }).then_some(layer)
    }

    pub(super) fn workspace_target_at(&self, location: Point<f64, Logical>) -> Option<Target> {
        Some(self.hit(location)?.0.projection?.target)
    }

    pub(super) fn window_at(&self, location: Point<f64, Logical>) -> Option<Window> {
        self.layer_at(location).map(|layer| layer.window.clone())
    }

    pub(super) fn retire_window(&mut self, window: &Window) {
        self.layers.retain(|layer| {
            if layer.window != *window {
                return true;
            }
            for head in &self.heads {
                head.output.leave(&layer.surface);
            }
            false
        });
        for head in &mut self.heads {
            for queued in [&mut head.queued, &mut head.following] {
                queued.layers.retain(|layer| {
                    if layer.window != *window {
                        return true;
                    }
                    queued.withdrawn = true;
                    queued
                        .callbacks
                        .retain(|(surface, _)| surface != &layer.surface);
                    false
                });
            }
        }
    }

    pub(super) fn retire_tree(&mut self, root: &WlSurface) {
        self.retire_press(root);
        // Protocol destruction unmaps the whole tree immediately, even while
        // the last image is still awaiting replacement on the next vblank.
        with_surface_tree_downward(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, _, _| {
                self.layers.retain(|layer| layer.surface != *surface);
                self.retire_ime_surface(surface);
                for head in &mut self.heads {
                    head.output.leave(surface);
                    for queued in [&mut head.queued, &mut head.following] {
                        queued.withdrawn |= queued.retire(surface);
                        if let Some(frame) = queued.workspace.as_mut() {
                            queued.withdrawn |= frame.retire_method(surface);
                        }
                    }
                }
            },
            |_, _, _| true,
        );
    }
}
