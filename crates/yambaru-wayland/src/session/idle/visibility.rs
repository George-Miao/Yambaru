use wayland_server::Resource;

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
}
