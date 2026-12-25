use std::io;

use drm::buffer::DrmFourcc;
use drm::control::atomic::AtomicModeReq;
use drm::control::{
    AtomicCommitFlags as Flags, Device, PlaneType, ResourceHandle, ResourceHandles, connector,
    crtc, framebuffer, plane, property,
};

use crate::atomic::{self, Request};
use crate::card::{Card, Link};
use crate::{SignalFailure, signal};

struct Properties<H> {
    object: H,
    values: Vec<(property::Info, u64)>,
}

impl<H: ResourceHandle> Properties<H> {
    fn read(card: &Card, object: H) -> io::Result<Self> {
        let values = card
            .get_properties(object)?
            .into_iter()
            .map(|(id, value)| Ok((card.get_property(id)?, value)))
            .collect::<io::Result<_>>()?;
        Ok(Self { object, values })
    }

    fn get(&self, name: &str) -> Option<&(property::Info, u64)> {
        self.values
            .iter()
            .find(|(info, _)| info.name().to_bytes() == name.as_bytes())
    }

    fn set(&self, req: &mut AtomicModeReq, name: &str, value: u64) -> io::Result<property::Handle> {
        let (info, _) = self.get(name).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, format!("missing DRM {name}"))
        })?;
        req.add_raw_property(self.object.into(), info.handle(), value);
        Ok(info.handle())
    }

    fn add(&self, req: &mut Request, name: &str, value: u64) -> io::Result<usize> {
        let (info, _) = self.get(name).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, format!("missing DRM {name}"))
        })?;
        Ok(req.add(self.object.into(), info.handle(), value))
    }

    fn optional(&self, req: &mut Request, name: &str, value: u64) -> Option<usize> {
        let (info, _) = self.get(name)?;
        info.mutable()
            .then(|| req.add(self.object.into(), info.handle(), value))
    }
}

fn bt2020(info: &property::Info) -> Option<u64> {
    let property::ValueType::Enum(values) = info.value_type() else {
        return None;
    };
    values
        .values()
        .1
        .iter()
        .find(|entry| entry.name() == c"BT2020_RGB")
        .map(|entry| entry.value())
}

struct Colors {
    space: Option<usize>,
    metadata: Option<usize>,
    depth: Option<usize>,
    sdr_depth: u64,
    hdr: Result<u64, SignalFailure>,
}

impl Colors {
    fn discover(
        connector: &Properties<connector::Handle>,
        on: &mut Request,
        off: &mut AtomicModeReq,
    ) -> io::Result<Self> {
        let range = connector
            .get("max bpc")
            .and_then(|(info, _)| match info.value_type() {
                property::ValueType::UnsignedRange(min, max) if min <= max => Some((*min, *max)),
                _ => None,
            });
        let sdr_depth = range.map_or(8, |(min, max)| 8_u64.clamp(min, max));
        let mut baseline = |name, value| -> io::Result<Option<usize>> {
            let index = connector.optional(on, name, value);
            if index.is_some() {
                connector.set(off, name, value)?;
            } else if name != "max bpc" && connector.get(name).is_some_and(|(_, old)| *old != value)
            {
                return Err(io::ErrorKind::Unsupported.into());
            }
            Ok(index)
        };
        let space = baseline("Colorspace", 0)?;
        let metadata = baseline("HDR_OUTPUT_METADATA", 0)?;
        let depth = baseline("max bpc", sdr_depth)?;
        let hdr = if metadata.is_none()
            || !connector
                .get("HDR_OUTPUT_METADATA")
                .is_some_and(|(info, _)| matches!(info.value_type(), property::ValueType::Blob))
        {
            Err(SignalFailure::HdrMetadata)
        } else if connector.get("max bpc").is_some()
            && (depth.is_none() || !range.is_some_and(|(min, max)| (min..=max).contains(&10)))
        {
            Err(SignalFailure::MaxBpc)
        } else {
            space
                .and_then(|_| {
                    connector
                        .get("Colorspace")
                        .and_then(|(info, _)| bt2020(info))
                })
                .ok_or(SignalFailure::Colorspace)
        };
        Ok(Self {
            space,
            metadata,
            depth,
            sdr_depth,
            hdr,
        })
    }

    fn apply(&self, request: &mut Request, blob: Option<u64>) {
        let (space, depth) = if blob.is_some() {
            (self.hdr.expect("negotiated HDR properties"), 10)
        } else {
            (0, self.sdr_depth)
        };
        for (slot, value) in [
            (self.space, space),
            (self.metadata, blob.unwrap_or(0)),
            (self.depth, depth),
        ] {
            if let Some(index) = slot {
                request.set(index, value);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Route {
    pub crtc: crtc::Handle,
    pub plane: plane::Handle,
    xr30: bool,
}

impl Route {
    pub fn conflicts(self, other: Self) -> bool {
        self.crtc == other.crtc || self.plane == other.plane
    }

    pub fn available(
        card: &Card,
        resources: &ResourceHandles,
        link: &Link,
    ) -> io::Result<Vec<Self>> {
        let mut crtcs = Vec::new();
        for &handle in link.connector.encoders() {
            let encoder = card.get_encoder(handle)?;
            for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                if !crtcs.contains(&crtc) {
                    crtcs.push(crtc);
                }
            }
            if link.connector.current_encoder() == Some(handle)
                && let Some(crtc) = encoder.crtc()
                && let Some(index) = crtcs.iter().position(|&id| id == crtc)
            {
                crtcs.swap(0, index);
            }
        }
        let mut routes = Vec::new();
        for handle in card.plane_handles()? {
            let plane = card.get_plane(handle)?;
            if !plane.formats().contains(&(DrmFourcc::Xrgb8888 as u32)) {
                continue;
            }
            let possible = resources.filter_crtcs(plane.possible_crtcs());
            let props = Properties::read(card, handle)?;
            if !props
                .get("type")
                .is_some_and(|(_, ty)| *ty == PlaneType::Primary as u64)
            {
                continue;
            }
            for &crtc in &crtcs {
                if possible.contains(&crtc) && plane.crtc().is_none_or(|active| active == crtc) {
                    routes.push(Self {
                        crtc,
                        plane: handle,
                        xr30: plane.formats().contains(&(DrmFourcc::Xrgb2101010 as u32)),
                    });
                }
            }
        }
        routes.sort_by_key(|route| Some(&route.crtc) != crtcs.first());
        Ok(routes)
    }
}

pub(super) struct Modeset {
    pub route: Route,
    fb: property::Handle,
    fb_index: usize,
    connector: connector::Handle,
    colors: Colors,
    on: Request,
    off: AtomicModeReq,
}

impl Modeset {
    pub fn enable(
        card: &Card,
        route: Route,
        link: &Link,
        initial: framebuffer::Handle,
    ) -> io::Result<Self> {
        let crtc = route.crtc;
        let plane = Properties::read(card, route.plane)?;
        let connector = Properties::read(card, link.connector.handle())?;
        let controller = Properties::read(card, crtc)?;
        let mut off = AtomicModeReq::new();
        connector.set(&mut off, "CRTC_ID", 0)?;
        controller.set(&mut off, "ACTIVE", 0)?;
        let mode = controller.set(&mut off, "MODE_ID", 0)?;
        plane.set(&mut off, "CRTC_ID", 0)?;
        let fb = plane.set(&mut off, "FB_ID", 0)?;

        let mut on = Request::default();
        let id = u64::from(u32::from(crtc));
        connector.add(&mut on, "CRTC_ID", id)?;
        let colors = Colors::discover(&connector, &mut on, &mut off)?;
        connector.optional(&mut on, "link-status", 0);
        controller.add(&mut on, "ACTIVE", 1)?;
        let mode_index = on.add(crtc.into(), mode, 0);
        for name in ["DEGAMMA_LUT", "CTM", "GAMMA_LUT", "VRR_ENABLED"] {
            controller.optional(&mut on, name, 0);
        }
        let (width, height) = link.mode.size();
        let fb_index = on.add(route.plane.into(), fb, u64::from(u32::from(initial)));
        for (name, value) in [
            ("CRTC_ID", id),
            ("SRC_X", 0),
            ("SRC_Y", 0),
            ("SRC_W", u64::from(width) << 16),
            ("SRC_H", u64::from(height) << 16),
            ("CRTC_X", 0),
            ("CRTC_Y", 0),
            ("CRTC_W", u64::from(width)),
            ("CRTC_H", u64::from(height)),
        ] {
            plane.add(&mut on, name, value)?;
        }
        // Do not inherit another master's cursor or overlay.
        for handle in card.plane_handles()? {
            if handle != plane.object && card.get_plane(handle)?.crtc() == Some(crtc) {
                let other = Properties::read(card, handle)?;
                other.add(&mut on, "CRTC_ID", 0)?;
                other.add(&mut on, "FB_ID", 0)?;
            }
        }
        let blob = card.create_property_blob(&link.mode)?;
        on.set(mode_index, blob.into());
        let result = on.commit(None, |request, flags, key| request.submit(card, flags, key));
        // The active CRTC holds its own reference until this mode is retired.
        let _ = card.destroy_property_blob(blob.into());
        result.map_err(|(_, error)| error)?;
        on.keep_primary();
        Ok(Self {
            route,
            fb,
            fb_index,
            connector: connector.object,
            colors,
            on,
            off,
        })
    }

    pub fn hdr(&self) -> Result<(), SignalFailure> {
        if !self.route.xr30 {
            return Err(SignalFailure::Plane);
        }
        self.colors.hdr.map(|_| ())
    }

    pub fn transition(
        &mut self,
        card: &Card,
        fb: framebuffer::Handle,
        cookie: u64,
        peak: Option<u16>,
    ) -> Result<(), (SignalFailure, io::Error)> {
        self.transaction(
            fb,
            cookie,
            peak,
            |data| card.create_property_blob(data).map(u64::from),
            |request, flags, key| request.submit(card, flags, key),
            |blob| {
                let _ = card.destroy_property_blob(blob);
            },
        )
    }

    // Only these three I/O operations depend on the DRM fd. Keep one blob
    // and the exact same property arrays live through both submissions.
    pub fn transaction(
        &mut self,
        fb: framebuffer::Handle,
        cookie: u64,
        peak: Option<u16>,
        create: impl FnOnce(&[u8; 32]) -> io::Result<u64>,
        submit: impl FnMut(&atomic::Arrays<'_>, Flags, u64) -> io::Result<()>,
        release: impl FnOnce(u64),
    ) -> Result<(), (SignalFailure, io::Error)> {
        let blob = peak
            .map(|nits| create(&signal::metadata(nits)))
            .transpose()
            .map_err(|e| (SignalFailure::Allocation, e))?;
        self.on.set(self.fb_index, u64::from(u32::from(fb)));
        self.colors.apply(&mut self.on, blob);
        let result = self.on.commit(Some(cookie), submit);
        if let Some(blob) = blob {
            release(blob);
        }
        result
    }

    pub fn verify(&self, card: &Card, peak: Option<u16>) -> io::Result<()> {
        self.readback(
            peak,
            |on| {
                on.verify(card, self.connector)?;
                on.verify(card, self.route.crtc)?;
                on.verify(card, self.route.plane)
            },
            |blob| card.get_property_blob(blob),
        )
    }

    pub fn readback(
        &self,
        peak: Option<u16>,
        properties: impl FnOnce(&Request) -> io::Result<()>,
        metadata: impl FnOnce(u64) -> io::Result<Vec<u8>>,
    ) -> io::Result<()> {
        properties(&self.on)?;
        if let Some(peak) = peak {
            let blob = self
                .on
                .value(self.colors.metadata.expect("negotiated HDR metadata"));
            if metadata(blob)? != signal::metadata(peak) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }

    pub fn flip(&mut self, card: &Card, fb: framebuffer::Handle, cookie: u64) -> io::Result<()> {
        atomic::flip(card, self.route.plane.into(), self.fb, fb.into(), cookie)?;
        self.on.set(self.fb_index, u64::from(u32::from(fb)));
        Ok(())
    }

    pub fn disable(&mut self, card: &Card) -> io::Result<()> {
        card.atomic_commit(Flags::ALLOW_MODESET, std::mem::take(&mut self.off))
    }

    // Snapshot immediately after a 1920x1080 SDR modeset. As in production
    // the retained mode blob and geometry are not regenerated on transition.
    #[cfg(test)]
    pub fn panel() -> Self {
        use drm::control::from_u32;

        let prop = |n| from_u32::<property::Handle>(n).unwrap();
        let mut on = Request::default();
        on.add(11, prop(1), 12);
        let colors = Colors {
            space: Some(on.add(11, prop(2), 0)),
            metadata: Some(on.add(11, prop(3), 0)),
            depth: Some(on.add(11, prop(4), 8)),
            sdr_depth: 8,
            hdr: Ok(9),
        };
        on.add(11, prop(5), 0);
        on.add(12, prop(6), 1);
        on.add(12, prop(7), 88);
        for n in 8..=11 {
            on.add(12, prop(n), 0);
        }
        let fb_index = on.add(13, prop(12), 40);
        for (n, value) in [12, 0, 0, 1920 << 16, 1080 << 16, 0, 0, 1920, 1080]
            .into_iter()
            .enumerate()
        {
            on.add(13, prop(13 + n as u32), value);
        }
        Self {
            route: Route {
                crtc: from_u32(12).unwrap(),
                plane: from_u32(13).unwrap(),
                xr30: true,
            },
            fb: prop(12),
            fb_index,
            connector: from_u32(11).unwrap(),
            colors,
            on,
            off: AtomicModeReq::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_clears_metadata_and_reinstates_the_sdr_constraint_even_without_a_depth_property() {
        for depth in [None, Some(8), Some(10)] {
            let prop = |n| drm::control::from_u32::<property::Handle>(n).unwrap();
            let mut request = Request::default();
            let route = request.add(11, prop(1), 12);
            let colors = Colors {
                space: Some(request.add(11, prop(2), 0)),
                metadata: Some(request.add(11, prop(3), 0)),
                depth: depth.map(|value| request.add(11, prop(4), value)),
                sdr_depth: depth.unwrap_or(8),
                hdr: Ok(9),
            };
            let fb = request.add(13, prop(5), 44);
            colors.apply(&mut request, Some(106));
            assert_eq!(request.value(1), 9);
            assert_eq!(request.value(2), 106);
            if let Some(slot) = colors.depth {
                assert_eq!(request.value(slot), 10);
            }
            request.set(fb, 45);
            colors.apply(&mut request, None);
            assert_eq!(request.value(route), 12);
            assert_eq!(request.value(1), 0);
            assert_eq!(request.value(2), 0);
            assert_eq!(colors.depth.map(|slot| request.value(slot)), depth);
            assert_eq!(request.value(fb), 45);
        }
    }
}
