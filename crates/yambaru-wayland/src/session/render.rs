use std::io;

use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::element::{Element, Id, Kind};
use smithay::backend::renderer::pixman::{PixmanError, PixmanRenderer};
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

use super::State;
use super::scene::Layer;

pub(super) struct DrawnOverlays {
    elements: [Vec<WaylandSurfaceRenderElement<PixmanRenderer>>; 2],
    clip: Rectangle<i32, Physical>,
    scale: f64,
}

impl DrawnOverlays {
    pub fn contains(&self, surface: &wayland_server::protocol::wl_surface::WlSurface) -> bool {
        let id = Id::from_wayland_resource(surface);
        self.elements.iter().flatten().any(|element| {
            element.id() == &id && element.geometry(self.scale.into()).overlaps(self.clip)
        })
    }
}

pub(super) struct Head {
    pub id: usize,
    pub output: Output,
    pub queued: super::scene::Queued,
    global: GlobalId,
}

pub(super) struct VirtualOutput {
    pub id: usize,
    pub head: Output,
    pub image: Image<'static, 'static>,
}

impl State {
    pub(super) fn head(&mut self, id: usize) -> &mut Head {
        self.heads
            .iter_mut()
            .find(|head| head.id == id)
            .expect("connected output")
    }

    pub(super) fn virtual_output(
        &mut self,
        id: usize,
        x: i32,
        scale: f64,
        w: i32,
        h: i32,
    ) -> io::Result<VirtualOutput> {
        if w <= 0 || h <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid virtual output size",
            ));
        }
        let image = Image::new(FormatCode::X8R8G8B8, w as usize, h as usize, true)
            .map_err(io::Error::other)?;
        let head = self.output(id, (x, 0).into(), scale, (w, h));
        Ok(VirtualOutput { id, head, image })
    }

    pub(super) fn output(
        &mut self,
        id: usize,
        origin: Point<i32, Logical>,
        scale: f64,
        size: (i32, i32),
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
        let mode = Mode {
            size: size.into(),
            refresh: 60_000,
        };
        let output = self.map_output(id, output, origin, scale, mode);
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
    ) -> Output {
        output.change_current_state(
            Some(mode),
            None,
            Some(Scale::Fractional(scale)),
            Some(origin),
        );
        output.set_preferred(mode);
        self.space.map_output(&output, origin);
        self.heads.push(Head {
            id,
            output: output.clone(),
            queued: super::scene::Queued::default(),
            global: output.create_global::<Self>(&self.display),
        });
        output
    }

    pub(super) fn remove_output(&mut self, id: usize) {
        let Some(index) = self.heads.iter().position(|head| head.id == id) else {
            return;
        };
        let head = self.heads.remove(index);
        self.layers.retain(|layer| {
            if layer.output == Some(id) {
                head.output.leave(&layer.surface);
                false
            } else {
                true
            }
        });
        self.space.unmap_output(&head.output);
        self.space.refresh();
        self.display.remove_global::<Self>(head.global);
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
        let size = (image.width() as i32, image.height() as i32).into();
        let damage = [Rectangle::from_size(size)];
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
        let position = self.pointer.current_location() - output.current_location().to_f64();
        let icon_elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> = self
            .drag_icon()
            .map(|surface| {
                render_elements_from_surface_tree(
                    renderer,
                    surface,
                    (position + self.drag_icon_offset().to_f64())
                        .to_physical(scale)
                        .to_i32_round(),
                    scale,
                    1.0,
                    Kind::Unspecified,
                )
            })
            .unwrap_or_default();
        let cursor = self.visible_cursor();
        let cursor_elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> = match cursor {
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|attrs| attrs.lock().unwrap().hotspot)
                        .unwrap_or_default()
                });
                render_elements_from_surface_tree(
                    renderer,
                    surface,
                    (position - hotspot.to_f64())
                        .to_physical(scale)
                        .to_i32_round(),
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
        frame
            .clear(Color32F::new(0.05, 0.07, 0.09, 1.0), &damage)
            .map_err(io::Error::other)?;
        // A faulty SHM mapping is a client protocol error. Smithay reports it
        // to that client; never terminate the display along with the offender.
        for elements in [&elements, &icon_elements, &cursor_elements] {
            if elements.is_empty() {
                continue;
            }
            match draw_render_elements::<PixmanRenderer, _, _>(&mut frame, scale, elements, &damage)
            {
                Ok(_) | Err(PixmanError::BufferAccessError(_) | PixmanError::BufferDestroyed) => {}
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        if matches!(cursor, CursorImageStatus::Named(_)) {
            let hot = position.to_physical(scale).to_i32_round::<i32>();
            for (w, h) in [(13, 3), (3, 13)] {
                let cross = Rectangle::new(hot - Point::from((w / 2, h / 2)), (w, h).into());
                if let Some(rect) = damage[0].intersection(cross) {
                    frame
                        .clear(Color32F::new(1.0, 1.0, 1.0, 1.0), &[rect])
                        .map_err(io::Error::other)?;
                }
            }
        }
        // Pixman writes synchronously. The host owns this image again only
        // after finish; Smithay retains current source buffers across frames.
        let _ = frame.finish().map_err(io::Error::other)?;
        Ok(DrawnOverlays {
            elements: [icon_elements, cursor_elements],
            clip: damage[0],
            scale,
        })
    }

    pub(super) fn frame(&self, output: &Output) {
        let time = self.started.elapsed();
        for window in self.space.elements_for_output(output) {
            window.send_frame(output, time, None, |_, _| Some(output.clone()));
        }
        if self
            .space
            .output_under(self.pointer.current_location())
            .any(|o| o == output)
        {
            if let CursorImageStatus::Surface(surface) = self.visible_cursor() {
                send_frames_surface_tree(surface, output, time, None, |_, _| Some(output.clone()));
            }
            if let Some(icon) = self.drag_icon() {
                send_frames_surface_tree(icon, output, time, None, |_, _| Some(output.clone()));
            }
        }
    }
}
