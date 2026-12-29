use smithay::utils::Rectangle;
use wayland_server::Resource;

use super::super::scene::Layer;
use super::super::shell::mapped;
use super::{State, protocol};

impl State {
    pub(super) fn idle_inhibited(&self) -> bool {
        self.idle.presenting
            || self.idle.inhibitors != 0
                && self.layers.iter().enumerate().any(|(index, layer)| {
                    layer.surface.is_alive()
                        && protocol::inhibited(&layer.surface)
                        && mapped(&layer.surface)
                        && layer.current(self)
                        && layer.projection.is_some_and(|projection| {
                            self.visible_owner(&layer.window) == Some(projection.target.output)
                        })
                        && self.exposed(layer, &self.layers[..index])
                })
    }

    // Use the front-to-back receipt, not keyboard focus, input regions or
    // speculative geometry. Count a covered area conservatively even when a
    // foreground window may be translucent. Popups have their own clip.
    fn exposed(&self, layer: &Layer, above: &[Layer]) -> bool {
        let Some(head) = self.heads.iter().find(|head| Some(head.id) == layer.output) else {
            return false;
        };
        let Some(mode) = super::super::render::upright_mode(&head.output) else {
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
}
