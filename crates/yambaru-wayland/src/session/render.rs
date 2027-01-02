use std::io;
use std::rc::Rc;
use std::time::Instant;

pub(super) use outputs::Retired;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::{Element, Id, Kind};
use smithay::backend::renderer::pixman::{PixmanError, PixmanFrame, PixmanRenderer};
use smithay::backend::renderer::utils::draw_render_elements;
use smithay::backend::renderer::{Bind, Color32F, Frame, Renderer};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::pixman::{FormatCode, Image};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{Logical, Physical, Point, Rectangle, Transform};
use smithay::wayland::compositor::{send_surface_state, with_states};
use smithay::wayland::fractional_scale::with_fractional_scale;
use yambaru_core::geometry::Magnification;

use super::scene::Layer;
use super::{State, cast, layer};

pub(super) mod clock;
mod outputs;

/// Scene, pointer overlays and capture use upright pixels. Only wl_output
/// and the final copy to KMS address the untransformed physical mode.
pub(super) fn upright_mode(output: &Output) -> Option<Mode> {
    let mode = output.current_mode()?;
    Some(Mode {
        size: output.current_transform().transform_size(mode.size),
        ..mode
    })
}

#[derive(Default)]
pub(super) struct CursorPlacement {
    pub marker: Option<Point<i32, Physical>>,
    pub surface: Option<Point<f64, Logical>>,
}

pub(super) struct DrawnOverlays {
    elements: [Vec<WaylandSurfaceRenderElement<PixmanRenderer>>; 2],
    clip: Rectangle<i32, Physical>,
    scale: f64,
    cross: Option<Point<i32, Physical>>,
}

impl DrawnOverlays {
    // Repeat only the cursor that participated in this exact display draw,
    // never the drag icon or a later cursor commit.
    pub(super) fn paint_cursor(
        &self,
        renderer: &mut PixmanRenderer,
        image: &mut Image<'static, 'static>,
    ) -> Result<(), PixmanError> {
        let mut target = renderer.bind(image)?;
        let mut frame = renderer.render(&mut target, self.clip.size, Transform::Normal)?;
        if !self.elements[1].is_empty() {
            draw_render_elements::<PixmanRenderer, _, _>(
                &mut frame,
                self.scale,
                &self.elements[1],
                &[self.clip],
            )?;
        }
        if let Some(hot) = self.cross {
            cross(&mut frame, self.clip, hot)?;
        }
        let _ = frame.finish()?;
        Ok(())
    }

    pub fn contains(&self, surface: &wayland_server::protocol::wl_surface::WlSurface) -> bool {
        let id = Id::from_wayland_resource(surface);
        self.elements.iter().flatten().any(|element| {
            element.id() == &id && element.geometry(self.scale.into()).overlaps(self.clip)
        })
    }
}

pub(super) fn crosshair(hot: Point<i32, Physical>) -> [Rectangle<i32, Physical>; 2] {
    [(13, 3), (3, 13)]
        .map(|(w, h)| Rectangle::new(hot - Point::from((w / 2, h / 2)), (w, h).into()))
}

fn cross(
    frame: &mut PixmanFrame<'_, '_>,
    clip: Rectangle<i32, Physical>,
    hot: Point<i32, Physical>,
) -> Result<(), PixmanError> {
    for cross in crosshair(hot) {
        if let Some(rect) = clip.intersection(cross) {
            frame.clear(Color32F::new(1.0, 1.0, 1.0, 1.0), &[rect])?;
        }
    }
    Ok(())
}

pub(super) struct Head {
    pub id: usize,
    pub output: Output,
    pub clock: clock::Clock,
    pub software_retry: Option<Instant>,
    // New pixels at unchanged geometry do not supersede a prepared pose.
    pub repaint: bool,
    pub queued: super::scene::Queued,

    // Only the native GPU can render a successor behind an accepted flip.
    // Both receipts participate in surface retirement, neither in hit tests.
    pub following: super::scene::Queued,

    pub shell: Vec<Rc<layer::Surface>>,
    global: GlobalId,
}

pub(super) struct VirtualOutput {
    pub id: usize,
    pub head: Output,
    pub image: Image<'static, 'static>,
}

fn default_mode(size: (i32, i32)) -> Mode {
    Mode {
        size: size.into(),
        refresh: 60_000,
    }
}

impl State {
    pub(super) fn redraw_pending(&self) -> bool {
        self.dirty
            || self.cursor_dirty
            || self
                .workspaces
                .as_ref()
                .is_some_and(|lab| lab.motion_pending.is_some())
            || self.heads.iter().any(|head| head.repaint)
    }

    pub(super) fn head(&mut self, id: usize) -> &mut Head {
        self.heads
            .iter_mut()
            .find(|head| head.id == id)
            .expect("connected output")
    }

    pub(super) fn headless_output(&mut self, id: usize) -> io::Result<VirtualOutput> {
        match id {
            0 => self.virtual_output(0, 0, 1.0, 640, 480),
            1 => self.virtual_output(1, 640, 1.5, 960, 720),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown virtual head",
            )),
        }
    }

    pub(super) fn virtual_output(
        &mut self,
        id: usize,
        x: i32,
        scale: f64,
        w: i32,
        h: i32,
    ) -> io::Result<VirtualOutput> {
        self.virtual_output_mode(id, x, scale, default_mode((w, h)))
    }

    pub(super) fn virtual_output_mode(
        &mut self,
        id: usize,
        x: i32,
        scale: f64,
        mode: Mode,
    ) -> io::Result<VirtualOutput> {
        let (w, h) = (mode.size.w, mode.size.h);
        if w <= 0 || h <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid virtual output size",
            ));
        }
        let image = Image::new(FormatCode::X8R8G8B8, w as usize, h as usize, true)
            .map_err(io::Error::other)?;
        let head = self.output_mode(id, (x, 0).into(), scale, mode);
        Ok(VirtualOutput { id, head, image })
    }

    pub(super) fn output(
        &mut self,
        id: usize,
        origin: Point<i32, Logical>,
        scale: f64,
        size: (i32, i32),
    ) -> Output {
        self.output_mode(id, origin, scale, default_mode(size))
    }

    pub(super) fn output_mode(
        &mut self,
        id: usize,
        origin: Point<i32, Logical>,
        scale: f64,
        mode: Mode,
    ) -> Output {
        let output = Output::new(
            format!("Yambaru-{id}"),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Yambaru".into(),
                model: "Virtual".into(),
            },
        );
        let output = self.map_output(id, output, origin, scale, mode, Transform::Normal);
        if self.native {
            self.rehome_scanouts();
        }
        output
    }

    pub(super) fn map_output(
        &mut self,
        id: usize,
        output: Output,
        origin: Point<i32, Logical>,
        scale: f64,
        mode: Mode,
        transform: Transform,
    ) -> Output {
        self.stop_sharing();
        output.change_current_state(
            Some(mode),
            Some(transform),
            Some(Scale::Fractional(scale)),
            Some(origin),
        );
        output.set_preferred(mode);
        self.space.map_output(&output, origin);
        self.heads.push(Head {
            id,
            output: output.clone(),
            clock: clock::Clock::new(mode.refresh),
            software_retry: None,
            repaint: false,
            queued: super::scene::Queued::default(),
            following: super::scene::Queued::default(),
            shell: Vec::new(),
            global: output.create_global::<Self>(&self.display),
        });
        self.lock_outputs();
        self.layer_outputs();
        output
    }

    fn retire_workspace_targets(&mut self, id: usize) {
        // Native already cancels the entire seat when its last confirmed
        // scanout vanishes. Virtual sessions have no such outer owner.
        if self.workspaces.is_none()
            || (self.native
                && !self
                    .heads
                    .iter()
                    .any(|head| head.id != id && self.workspace_status(head.id).is_some()))
        {
            return;
        }
        self.cancel_dialog();
        self.retire_workspace_input(id);
        self.retire_workspace_focus(id);
    }

    pub(super) fn remove_output(&mut self, id: usize) {
        let Some(index) = self.heads.iter().position(|head| head.id == id) else {
            return;
        };
        self.stop_sharing();
        self.cancel_corner();
        self.absolute_output_lost(id);
        self.retire_workspace_targets(id);
        let head = self.heads.remove(index);
        for item in head.shell {
            head.output.leave(&item.surface);
        }
        self.lock_outputs();
        self.layer_outputs();
        self.layers.retain(|layer| {
            if layer.output == Some(id) {
                head.output.leave(&layer.surface);
                false
            } else {
                true
            }
        });
        self.space.unmap_output(&head.output);
        self.retired
            .withdraw(&self.display, head.global, Instant::now());
        if let Some(lab) = &mut self.workspaces {
            lab.disconnect(id);
            if self.idle.presenting && !self.desktop_visible() {
                self.set_presenting(false);
            }
            self.sync_data_control();
            self.reconcile_navigation();
            self.dirty = true;
            self.refocus();
            return;
        }
        self.space.refresh();
        let fallback = self
            .space
            .outputs()
            .next()
            .and_then(|head| self.space.output_geometry(head));
        if !self.native
            && let Some(fallback) = fallback.map(|bounds| bounds.loc)
        {
            for (window, origin) in &mut self.windows {
                if self.space.output_under(origin.to_f64()).next().is_none() {
                    *origin = fallback;
                    if self.space.element_location(window).is_some() {
                        self.space.map_element(window.clone(), fallback, false);
                    }
                }
            }
        }
        self.dirty = true;
        self.refresh();
        self.refocus();
    }

    pub(super) fn refresh(&mut self) {
        self.popups.cleanup();
        if self.workspaces.is_some() {
            // Space tracks stacking, not workspace visibility. Refreshing it
            // would send enter/leave for the unprojected window positions.
            return;
        }
        self.space.refresh();
        for window in self.space.elements() {
            let Some(origin) = self.space.element_location(window) else {
                continue;
            };
            if let Some(head) = self
                .space
                .output_under(origin.to_f64())
                .next()
                .or_else(|| self.space.outputs().next())
            {
                let scale = head.current_scale();
                window.with_surfaces(|surface, data| {
                    send_surface_state(surface, data, scale.integer_scale(), Transform::Normal);
                    with_fractional_scale(data, |state| {
                        state.set_preferred_scale(scale.fractional_scale())
                    });
                });
            }
        }
    }

    pub(super) fn draw_head(
        &mut self,
        id: usize,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &mut Image<'static, 'static>,
    ) -> io::Result<()> {
        let frame = self.lock_frame(id);
        let mut queued = std::mem::take(&mut self.head(id).queued);
        if frame.covering() {
            self.draw_lock(id, renderer, image, &mut queued)?;
        } else if self.workspaces.is_some() {
            self.draw_workspace(id, renderer, output, image, &mut queued)?;
            if let Some(frame) = self.cast_frame(id) {
                cast::paint::mark(image)?;
                queued.cast = Some(cast::Indicator::Active(frame));
            }
        } else {
            self.stage(
                id,
                self.space.output_geometry(output).expect("mapped scanout"),
                &mut queued,
            );
            let drawn = self.draw_layers(renderer, output, image, &queued.layers)?;
            queued.overlays(self, &drawn);
        }
        queued.lock = Some(frame);
        self.head(id).queued = queued;
        Ok(())
    }

    pub(super) fn draw(
        &self,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &mut Image<'static, 'static>,
    ) -> io::Result<()> {
        self.draw_layers(renderer, output, image, &self.layers)
            .map(drop)
    }

    pub(super) fn draw_layers(
        &self,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &mut Image<'static, 'static>,
        layers: &[Layer],
    ) -> io::Result<DrawnOverlays> {
        let scale = output.current_scale().fractional_scale();
        let bounds = self.space.output_geometry(output).expect("mapped output");
        let mut elements = Vec::new();
        for layer in layers.iter().filter(|layer| layer.bounds.overlaps(bounds)) {
            let location = (layer.bounds.loc - bounds.loc).to_f64().to_physical(scale);
            match with_states(&layer.surface, |data| {
                WaylandSurfaceRenderElement::from_surface(
                    renderer,
                    &layer.surface,
                    data,
                    location,
                    1.0,
                    Kind::Unspecified,
                )
            }) {
                Ok(Some(element)) => elements.push(element),
                Ok(None)
                | Err(PixmanError::BufferAccessError(_) | PixmanError::BufferDestroyed) => {}
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        self.finish_layers(
            renderer,
            output,
            image,
            Some(&elements),
            self.output_cursor(output, Magnification::default()),
        )
    }

    pub(super) fn output_cursor(&self, output: &Output, view: Magnification) -> CursorPlacement {
        self.place_cursor(
            output.current_location().to_f64(),
            output.current_scale().fractional_scale(),
            view,
        )
    }

    pub(super) fn place_cursor(
        &self,
        origin: Point<f64, Logical>,
        scale: f64,
        view: Magnification,
    ) -> CursorPlacement {
        let Some(location) = self.cursor_for_frame(origin, view) else {
            return CursorPlacement::default();
        };
        let zoomed = view.shift() != 0;
        let pointer = location - origin;
        let physical = pointer.to_physical(scale);
        // Rounding a hit just inside a tile to its neighbor can put the
        // hotspot a whole magnified texel across the boundary. Keep regular
        // 1x rasterization and never change the coordinates sent to clients.
        let hot = if zoomed {
            physical.to_i32_floor()
        } else {
            physical.to_i32_round()
        };
        let cursor = self.visible_cursor();
        let surface = if let CursorImageStatus::Surface(surface) = cursor {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|attrs| attrs.lock().unwrap().hotspot)
                    .unwrap_or_default()
            })
            .to_f64();
            Some(if zoomed {
                (hot - hotspot.to_physical(scale).to_i32_round())
                    .to_f64()
                    .to_logical(scale)
            } else {
                pointer - hotspot
            })
        } else {
            None
        };
        CursorPlacement {
            marker: matches!(cursor, CursorImageStatus::Named(_)).then_some(hot),
            surface,
        }
    }

    // None preserves an already rendered projected scene under the overlays.
    pub(super) fn finish_layers(
        &self,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &mut Image<'static, 'static>,
        elements: Option<&[WaylandSurfaceRenderElement<PixmanRenderer>]>,
        placement: CursorPlacement,
    ) -> io::Result<DrawnOverlays> {
        let marker = placement.marker;
        let size = (image.width() as i32, image.height() as i32).into();
        let damage = [Rectangle::from_size(size)];
        let scale = output.current_scale().fractional_scale();
        let origin = output.current_location().to_f64();
        let icon_elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> = self
            .drag_icon()
            .map(|surface| {
                render_elements_from_surface_tree(
                    renderer,
                    surface,
                    (self.pointer.current_location() - origin + self.drag_icon_offset().to_f64())
                        .to_physical(scale)
                        .to_i32_round(),
                    scale,
                    1.0,
                    Kind::Unspecified,
                )
            })
            .unwrap_or_default();
        let cursor = self.visible_cursor();
        let mut cursor_elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> =
            match (cursor, placement.surface) {
                (CursorImageStatus::Surface(surface), Some(location)) => {
                    render_elements_from_surface_tree(
                        renderer,
                        surface,
                        location.to_physical(scale).to_i32_round(),
                        scale,
                        1.0,
                        Kind::Cursor,
                    )
                }
                _ => Vec::new(),
            };
        let mut target = renderer.bind(image).map_err(io::Error::other)?;
        let mut frame = renderer
            .render(&mut target, size, Transform::Normal)
            .map_err(io::Error::other)?;
        if elements.is_some() {
            frame
                .clear(Color32F::new(0.05, 0.07, 0.09, 1.0), &damage)
                .map_err(io::Error::other)?;
        }
        // A faulty SHM mapping is a client protocol error. Smithay reports it
        // to that client; never terminate the display along with the offender.
        let mut cursor_failed = false;
        for (elements, cursor) in [
            (elements.unwrap_or_default(), false),
            (&icon_elements[..], false),
            (&cursor_elements[..], true),
        ] {
            if elements.is_empty() {
                continue;
            }
            match draw_render_elements::<PixmanRenderer, _, _>(&mut frame, scale, elements, &damage)
            {
                Ok(_) => {}
                Err(PixmanError::BufferAccessError(_) | PixmanError::BufferDestroyed) => {
                    cursor_failed |= cursor
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        if cursor_failed {
            cursor_elements.clear();
        }
        if let Some(hot) = marker {
            cross(&mut frame, damage[0], hot).map_err(io::Error::other)?;
        }
        // Pixman writes synchronously. The host owns this image again only
        // after finish; Smithay retains current source buffers across frames.
        let _ = frame.finish().map_err(io::Error::other)?;
        Ok(DrawnOverlays {
            elements: [icon_elements, cursor_elements],
            clip: damage[0],
            scale,
            cross: marker,
        })
    }

    pub(super) fn frame(&self, output: &Output) {
        let time = self.started.elapsed();
        for window in self.space.elements_for_output(output) {
            window.send_frame(output, time, None, |_, _| Some(output.clone()));
        }
        if let CursorImageStatus::Surface(surface) = self.visible_cursor()
            && self
                .space
                .output_under(self.cursor_position())
                .any(|o| o == output)
        {
            send_frames_surface_tree(surface, output, time, None, |_, _| Some(output.clone()));
        }
        if let Some(icon) = self.drag_icon()
            && self
                .space
                .output_under(self.pointer.current_location())
                .any(|o| o == output)
        {
            send_frames_surface_tree(icon, output, time, None, |_, _| Some(output.clone()));
        }
    }
}
