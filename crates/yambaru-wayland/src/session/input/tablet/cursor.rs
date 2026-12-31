//! The pen image belongs to one tool resource and one proximity-in. Mouse
//! input can take the visible cursor back without moving either device.

use std::sync::Mutex;

use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus, CursorImageSurfaceData};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{SurfaceAttributes, give_role, with_states};
use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_tool_v2::{
    Error, ZwpTabletToolV2 as Stylus,
};
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_surface::WlSurface;

use super::Tablets;

struct Owner(ObjectId);

pub(super) struct Cursor {
    owner: Option<ObjectId>,
    pub image: CursorImageStatus,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            owner: None,
            image: CursorImageStatus::default_named(),
        }
    }
}

impl Cursor {
    pub(super) fn release(&mut self, tool: &Stylus) -> bool {
        if self.owner.as_ref() != Some(&tool.id()) {
            return false;
        }
        *self = Self::default();
        true
    }
}

impl Tablets {
    pub(super) fn set_cursor(
        &mut self,
        tool: &Stylus,
        serial: u32,
        surface: Option<WlSurface>,
        hotspot: (i32, i32),
    ) -> bool {
        let Some(active) = self
            .devices
            .iter_mut()
            .flat_map(|device| &mut device.pens)
            .find(|pen| pen.streams.iter().any(|s| s.owns(tool)))
            .and_then(|pen| pen.proximity.as_mut())
        else {
            return false;
        };
        let Some(focus) = active.focus.as_ref().filter(|f| f.serial == serial) else {
            return false;
        };
        let image = if let Some(surface) = surface {
            let fresh = give_role(&surface, "zwp_tablet_tool_v2_cursor").is_ok();
            let allowed = with_states(&surface, |data| {
                if fresh {
                    data.data_map.insert_if_missing(|| Owner(tool.id()));
                    data.data_map.insert_if_missing_threadsafe(|| {
                        Mutex::new(CursorImageAttributes {
                            hotspot: (0, 0).into(),
                        })
                    });
                } else if data
                    .data_map
                    .get::<Owner>()
                    .is_none_or(|o| o.0 != tool.id())
                {
                    return false;
                }
                let point = Point::<_, Logical>::from((
                    f64::from(hotspot.0) / focus.scale,
                    f64::from(hotspot.1) / focus.scale,
                ))
                .to_i32_round();
                data.data_map
                    .get::<CursorImageSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .hotspot = point;
                let mut attributes = data.cached_state.get::<SurfaceAttributes>();
                attributes.current().input_region = None;
                attributes.pending().input_region = None;
                true
            });
            if !allowed {
                tool.post_error(
                    Error::Role,
                    "surface is already assigned to a different role or tool",
                );
                return false;
            }
            CursorImageStatus::Surface(surface)
        } else {
            CursorImageStatus::Hidden
        };
        active.cursor = Cursor {
            owner: Some(tool.id()),
            image,
        };
        true
    }

    pub(in crate::session) fn drop_cursor(&mut self, surface: &WlSurface) {
        for device in &mut self.devices {
            for pen in &mut device.pens {
                if let Some(active) = &mut pen.proximity
                    && matches!(&active.cursor.image,CursorImageStatus::Surface(current) if current==surface)
                {
                    active.cursor = Cursor::default();
                }
            }
        }
    }

    pub(in crate::session) fn commit_cursor(&self, surface: &WlSurface) {
        if self.devices.is_empty() {
            return;
        }
        with_states(surface, |data| {
            if data.data_map.get::<Owner>().is_none() {
                return;
            }
            let mut attrs = data.cached_state.get::<SurfaceAttributes>();
            let current = attrs.current();
            current.input_region = None;
            if let Some(delta) = current.buffer_delta.take() {
                let mut image = data
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap();
                image.hotspot.x = image.hotspot.x.saturating_sub(delta.x);
                image.hotspot.y = image.hotspot.y.saturating_sub(delta.y);
            }
        });
    }
}
