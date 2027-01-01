use std::io;

use drm::buffer::DrmFourcc;
use drm::control::atomic::AtomicModeReq;
use drm::control::{
    AtomicCommitFlags as Flags, Device, Mode, PlaneType, ResourceHandle, ResourceHandles,
    connector, crtc, encoder, framebuffer, plane, property,
};

use crate::atomic::{self, Image, Request};
use crate::card::{Card, Link, gone};
use crate::scanout::denied;
use crate::{DirectFailure, FlipMode, SignalFailure, signal};

mod cleanup;

pub(super) use cleanup::clear_lease;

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
}

// Discovery supplies property identifiers and capabilities, never a request.
// The same builder owns each property name, its object, and its value.
trait Object<H: ResourceHandle> {
    fn handle(&self) -> H;
    fn lookup(&self, name: &str) -> Option<Field>;

    fn set(&self, req: &mut AtomicModeReq, name: &str, value: u64) -> io::Result<property::Handle> {
        let field = self.required(name)?;
        req.add_raw_property(self.handle().into(), field, value);
        Ok(field)
    }

    fn required(&self, name: &str) -> io::Result<property::Handle> {
        self.lookup(name).map(|field| field.id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, format!("missing DRM {name}"))
        })
    }

    fn add(&self, req: &mut Request, name: &str, value: u64) -> io::Result<usize> {
        Ok(req.add(self.handle().into(), self.required(name)?, value))
    }

    fn optional(&self, req: &mut Request, name: &str, value: u64) -> Option<usize> {
        let field = self.lookup(name)?;
        field
            .mutable
            .then(|| req.add(self.handle().into(), field.id, value))
    }
}

struct Field {
    id: property::Handle,
    mutable: bool,
    value: u64,
    kind: Kind,
}

impl Field {
    fn supports_vrr(&self) -> bool {
        self.mutable && matches!(self.kind, Kind::Range(0, 1..))
    }
}

enum Kind {
    Range(u64, u64),
    Blob,
    Bt2020(u64),
    Other,
}

impl<H: ResourceHandle> Object<H> for Properties<H> {
    fn handle(&self) -> H {
        self.object
    }

    fn lookup(&self, name: &str) -> Option<Field> {
        let (info, value) = self.get(name)?;
        let kind = match info.value_type() {
            property::ValueType::Boolean => Kind::Range(0, 1),
            property::ValueType::UnsignedRange(min, max) if min <= max => Kind::Range(*min, *max),
            property::ValueType::Blob => Kind::Blob,
            _ if name == "Colorspace" => bt2020(info).map_or(Kind::Other, Kind::Bt2020),
            _ => Kind::Other,
        };
        Some(Field {
            id: info.handle(),
            mutable: info.mutable(),
            value: *value,
            kind,
        })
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
        connector: &impl Object<connector::Handle>,
        on: &mut Request,
        off: &mut AtomicModeReq,
    ) -> io::Result<Self> {
        let colorspace = connector.lookup("Colorspace");
        let hdr_metadata = connector.lookup("HDR_OUTPUT_METADATA");
        let bpc = connector.lookup("max bpc");
        let range = bpc.as_ref().and_then(|field| match field.kind {
            Kind::Range(min, max) => Some((min, max)),
            _ => None,
        });
        let sdr_depth = range.map_or(8, |(min, max)| 8_u64.clamp(min, max));
        let id = connector.handle().into();
        let mut baseline = |field: &Option<Field>, value, required| -> io::Result<Option<usize>> {
            let Some(field) = field else { return Ok(None) };
            if !field.mutable {
                if required && field.value != value {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                return Ok(None);
            }
            off.add_raw_property(id, field.id, value);
            Ok(Some(on.add(id.into(), field.id, value)))
        };
        let space = baseline(&colorspace, 0, true)?;
        let metadata = baseline(&hdr_metadata, 0, true)?;
        let depth = baseline(&bpc, sdr_depth, false)?;
        let hdr = if metadata.is_none()
            || !hdr_metadata.is_some_and(|field| matches!(field.kind, Kind::Blob))
        {
            Err(SignalFailure::HdrMetadata)
        } else if bpc.is_some()
            && (depth.is_none() || !range.is_some_and(|(min, max)| (min..=max).contains(&10)))
        {
            Err(SignalFailure::MaxBpc)
        } else {
            match space.and(colorspace).map(|field| field.kind) {
                Some(Kind::Bt2020(value)) => Ok(value),
                _ => Err(SignalFailure::Colorspace),
            }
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
    // A candidate encoder, not proof of the driver's final encoder choice.
    pub encoder: encoder::Handle,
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
        connector: &connector::Info,
        usage: Usage,
    ) -> io::Result<Vec<Self>> {
        if usage == Usage::Lease
            && Properties::read(card, connector.handle())?
                .get("CRTC_ID")
                .is_none_or(|(_, value)| *value != 0)
        {
            return Ok(Vec::new());
        }
        let mut crtcs = Vec::new();
        for &handle in connector.encoders() {
            let encoder = card.get_encoder(handle)?;
            if usage == Usage::Lease && encoder.crtc().is_some() {
                continue;
            }
            for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                if usage == Usage::Lease || !crtcs.iter().any(|&(id, _)| id == crtc) {
                    crtcs.push((crtc, handle));
                }
            }
            if connector.current_encoder() == Some(handle)
                && let Some(crtc) = encoder.crtc()
                && let Some(index) = crtcs.iter().position(|&(id, _)| id == crtc)
            {
                crtcs.swap(0, index);
            }
        }
        if usage == Usage::Lease {
            // A disabled but still configured CRTC is not idle (e.g. DPMS).
            crtcs.retain(|&(crtc, _)| {
                Properties::read(card, crtc).is_ok_and(|props| {
                    ["ACTIVE", "MODE_ID"]
                        .iter()
                        .all(|name| props.get(name).is_some_and(|(_, value)| *value == 0))
                })
            });
        }
        let mut routes = Vec::new();
        for handle in card.plane_handles()? {
            let plane = card.get_plane(handle)?;
            match usage {
                Usage::Desktop if !plane.formats().contains(&(DrmFourcc::Xrgb8888 as u32)) => {
                    continue;
                }
                Usage::Lease if plane.crtc().is_some() || plane.framebuffer().is_some() => continue,
                _ => {}
            }
            let possible = resources.filter_crtcs(plane.possible_crtcs());
            let props = Properties::read(card, handle)?;
            if !props
                .get("type")
                .is_some_and(|(_, ty)| *ty == PlaneType::Primary as u64)
            {
                continue;
            }
            for &(crtc, encoder) in &crtcs {
                if possible.contains(&crtc) && plane.crtc().is_none_or(|active| active == crtc) {
                    routes.push(Self {
                        encoder,
                        crtc,
                        plane: handle,
                        xr30: plane.formats().contains(&(DrmFourcc::Xrgb2101010 as u32)),
                    });
                }
            }
        }
        routes.sort_by_key(|route| crtcs.first().is_some_and(|&(crtc, _)| route.crtc != crtc));
        Ok(routes)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Usage {
    Desktop,
    Lease,
}

#[derive(Clone, Copy)]
pub(super) enum Check {
    Signal(Option<u16>),
    Vrr(bool),
}

// A single CRTC query covers both checks. A color or route mismatch need
// not imply a refresh failure, nor vice versa. No baseline on FB-only flips.
pub(super) struct Readback {
    pub status: io::Result<()>,
    pub fixed: Option<bool>,
}

impl Readback {
    pub fn single(status: io::Result<()>) -> Self {
        Self {
            status,
            fixed: None,
        }
    }

    pub fn initial(self) -> io::Result<()> {
        self.status?;
        if self.fixed == Some(false) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

pub(super) struct Modeset {
    pub route: Route,
    active: property::Handle,
    vrr: Option<property::Handle>,
    pub vrr_capable: bool,
    pub in_fence: Option<property::Handle>,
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
        timing: Mode,
        initial: framebuffer::Handle,
    ) -> io::Result<Self> {
        let crtc = route.crtc;
        let plane = Properties::read(card, route.plane)?;
        let connector = Properties::read(card, link.connector.handle())?;
        let controller = Properties::read(card, crtc)?;
        let (mut modeset, mode_index) = Self::build(
            route,
            timing.size(),
            initial,
            link.vrr_capable,
            &connector,
            &controller,
            &plane,
        )?;
        // Do not inherit another master's cursor or overlay.
        for handle in card.plane_handles()? {
            if handle != route.plane && card.get_plane(handle)?.crtc() == Some(crtc) {
                let other = Properties::read(card, handle)?;
                other.add(&mut modeset.on, "CRTC_ID", 0)?;
                other.add(&mut modeset.on, "FB_ID", 0)?;
            }
        }
        let blob = card.create_property_blob(&timing)?;
        modeset.on.set(mode_index, blob.into());
        let result = modeset
            .on
            .commit(None, |request, flags, key| request.submit(card, flags, key));
        // The active CRTC holds its own reference until this mode is retired.
        let _ = card.destroy_property_blob(blob.into());
        result.map_err(|(_, error)| error)?;
        modeset.on.keep_primary();
        // Reject a mismatched route before publishing its geometry. The first
        // composed frame must still pass independent flip-time verification.
        let readback = modeset.verify(card, Check::Signal(None));
        // A mismatched refresh policy still rejects this output, but the
        // verified black framebuffer has already ended the client read.
        let replaced = readback.status.is_ok();
        if replaced {
            card.retired.replaced(&card.node, route);
        }
        if let Err(error) = readback.initial() {
            if modeset.disable(card).is_ok() && !replaced {
                card.retired.replaced(&card.node, route);
            }
            return Err(error);
        }
        Ok(modeset)
    }

    fn build(
        route: Route,
        (width, height): (u16, u16),
        initial: framebuffer::Handle,
        vrr_capable: bool,
        connector: &impl Object<connector::Handle>,
        controller: &impl Object<crtc::Handle>,
        plane: &impl Object<plane::Handle>,
    ) -> io::Result<(Self, usize)> {
        let crtc = route.crtc;
        let mut off = AtomicModeReq::new();
        connector.set(&mut off, "CRTC_ID", 0)?;
        let active = controller.set(&mut off, "ACTIVE", 0)?;
        let mode = controller.set(&mut off, "MODE_ID", 0)?;
        plane.set(&mut off, "CRTC_ID", 0)?;
        let fb = plane.set(&mut off, "FB_ID", 0)?;

        let mut on = Request::default();
        let id = u64::from(u32::from(crtc));
        connector.add(&mut on, "CRTC_ID", id)?;
        let colors = Colors::discover(connector, &mut on, &mut off)?;
        connector.optional(&mut on, "link-status", 0);
        on.add(crtc.into(), active, 1);
        let mode_index = on.add(crtc.into(), mode, 0);
        for name in ["DEGAMMA_LUT", "CTM", "GAMMA_LUT"] {
            controller.optional(&mut on, name, 0);
        }
        let field = controller.lookup("VRR_ENABLED");
        let vrr_capable = vrr_capable && field.as_ref().is_some_and(Field::supports_vrr);
        // Clear an inherited enable even on a connector that cannot use VRR.
        let vrr = match field {
            Some(field) if field.mutable => {
                on.add(crtc.into(), field.id, 0);
                off.add_raw_property(crtc.into(), field.id, 0);
                Some(field.id)
            }
            Some(field) if field.value != 0 => return Err(io::ErrorKind::Unsupported.into()),
            _ => None,
        };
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
        Ok((
            Self {
                route,
                active,
                vrr,
                vrr_capable,
                in_fence: plane
                    .lookup("IN_FENCE_FD")
                    .filter(|field| field.mutable)
                    .map(|field| field.id),
                fb,
                fb_index,
                connector: connector.handle(),
                colors,
                on,
                off,
            },
            mode_index,
        ))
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
        image: Image<'_>,
        cookie: u64,
        peak: Option<u16>,
    ) -> Result<(), (SignalFailure, io::Error)> {
        self.transaction(
            image,
            cookie,
            peak,
            |data| card.create_property_blob(data).map(u64::from),
            |request, flags, key| {
                let result = request.submit(card, flags, key);
                if result.as_ref().is_err_and(denied) {
                    card.revoke();
                }
                result
            },
            |blob| {
                if !card.revoked() {
                    let _ = card.destroy_property_blob(blob);
                }
            },
        )
    }

    // Only these three I/O operations depend on the DRM fd. Keep one blob
    // and the exact same property arrays live through both submissions.
    pub fn transaction(
        &mut self,
        image: Image<'_>,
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
        let previous = self.on.value(self.fb_index);
        let metadata = self
            .colors
            .metadata
            .map(|slot| self.on.value(slot))
            .filter(|&id| id != 0);
        self.on.set(self.fb_index, u64::from(u32::from(image.fb)));
        self.colors.apply(&mut self.on, blob);
        let result = self.on.present(image, cookie, submit);
        if result.is_err() {
            self.on.set(self.fb_index, previous);
            self.colors.apply(&mut self.on, metadata);
        }
        if let Some(blob) = blob {
            release(blob);
        }
        result
    }

    pub fn verify(&self, card: &Card, check: Check) -> Readback {
        let actual = match card.get_properties(self.route.crtc) {
            Ok(actual) => actual,
            Err(error) => return Readback::single(Err(error)),
        };
        let (properties, values) = actual.as_props_and_values();
        match check {
            Check::Signal(peak) => self.readback(
                peak,
                properties,
                values,
                |on| {
                    on.verify(card, self.connector)?;
                    on.verify(card, self.route.plane)
                },
                |blob| card.get_property_blob(blob),
            ),
            Check::Vrr(enabled) => Readback::single(self.verify_vrr(enabled, properties, values)),
        }
    }

    pub fn readback(
        &self,
        peak: Option<u16>,
        controller: &[property::Handle],
        values: &[u64],
        route: impl FnOnce(&Request) -> io::Result<()>,
        metadata: impl FnOnce(u64) -> io::Result<Vec<u8>>,
    ) -> Readback {
        let Readback { status, fixed } = self.controller(&self.on, controller, values);
        let status = (|| {
            status?;
            route(&self.on)?;
            if let Some(peak) = peak {
                let blob = self
                    .on
                    .value(self.colors.metadata.expect("negotiated HDR metadata"));
                if metadata(blob)? != signal::metadata(peak) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            Ok(())
        })();
        Readback { status, fixed }
    }

    pub fn controller(
        &self,
        request: &Request,
        properties: &[property::Handle],
        values: &[u64],
    ) -> Readback {
        Readback {
            status: request.compare_except(self.route.crtc.into(), properties, values, self.vrr),
            fixed: self
                .vrr
                .map(|_| self.verify_vrr(false, properties, values).is_ok()),
        }
    }

    pub fn verify_vrr(
        &self,
        enabled: bool,
        properties: &[property::Handle],
        values: &[u64],
    ) -> io::Result<()> {
        let property = self.vrr.expect("negotiated VRR");
        if !properties
            .iter()
            .zip(values)
            .any(|(&id, &value)| id == property && value == u64::from(enabled))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    pub fn flip(
        &mut self,
        image: Image<'_>,
        cookie: u64,
        change: Option<bool>,
        submit: impl FnMut(&atomic::Arrays<'_>, Flags, u64) -> io::Result<()>,
    ) -> Result<(), (SignalFailure, io::Error)> {
        // Leave the complete signal transaction's VRR baseline at zero:
        // waking or rolling back color must never inherit an enable.
        let vrr = change.map(|enabled| {
            (
                self.route.crtc.into(),
                self.vrr.expect("negotiated VRR"),
                enabled,
            )
        });
        atomic::flip(self.route.plane.into(), self.fb, image, vrr, cookie, submit)?;
        self.on.set(self.fb_index, u64::from(u32::from(image.fb)));
        Ok(())
    }

    // Test the exact FB-only flip, never allowing a modeset. `flip` updates
    // the retained request only after both ioctls have succeeded.
    pub fn direct(
        &mut self,
        fb: framebuffer::Handle,
        cookie: u64,
        mode: FlipMode,
        mut submit: impl FnMut(&atomic::Arrays<'_>, Flags, u64) -> io::Result<()>,
    ) -> Result<FlipMode, (DirectFailure, io::Error)> {
        let mut attempt = |mode| {
            let extra = match mode {
                FlipMode::Sync => Flags::empty(),
                FlipMode::Async => Flags::PAGE_FLIP_ASYNC,
            };
            let mut stage = DirectFailure::Test;
            self.flip(Image::ready(fb), cookie, None, |arrays, flags, key| {
                submit(arrays, Flags::TEST_ONLY | extra, key)?;
                stage = DirectFailure::Commit;
                submit(arrays, flags | extra, key)
            })
            .map(|()| mode)
            .map_err(|(_, error)| (stage, error))
        };
        // A driver may reject async even after TEST_ONLY. No event was
        // queued on failure: reuse the FB and cookie for one ordinary pair.
        match attempt(mode) {
            Err((_, ref e)) if mode == FlipMode::Async && !denied(e) && !gone(e) => {
                attempt(FlipMode::Sync)
            }
            result => result,
        }
    }

    /// Retain MODE_ID, the connector route and the covered front buffer.
    /// The next full transaction will enable scanout with a fresh framebuffer.
    pub fn standby(&self, request: &mut Request) {
        request.add(self.route.crtc.into(), self.active, 0);
        if let Some(vrr) = self.vrr {
            request.add(self.route.crtc.into(), vrr, 0);
        }
    }

    pub fn disable(&mut self, card: &Card) -> io::Result<()> {
        card.atomic_commit(Flags::ALLOW_MODESET, std::mem::take(&mut self.off))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use drm::control::from_u32;

    use super::*;

    struct Discovery<H>(H, u32, &'static [&'static str]);

    impl<H: ResourceHandle> Object<H> for Discovery<H> {
        fn handle(&self) -> H {
            self.0
        }

        fn lookup(&self, name: &str) -> Option<Field> {
            let offset = self.2.iter().position(|&field| field == name)?;
            let kind = match name {
                "max bpc" => Kind::Range(8, 12),
                "VRR_ENABLED" => Kind::Range(0, 1),
                "HDR_OUTPUT_METADATA" => Kind::Blob,
                "Colorspace" => Kind::Bt2020(9),
                _ => Kind::Other,
            };
            Some(Field {
                id: from_u32(self.1 + offset as u32).unwrap(),
                mutable: true,
                value: 0,
                kind,
            })
        }
    }

    pub(crate) fn panel(vrr_capable: bool) -> Modeset {
        let route = Route {
            encoder: from_u32(14).unwrap(),
            crtc: from_u32(12).unwrap(),
            plane: from_u32(13).unwrap(),
            xr30: true,
        };
        let connector = Discovery(
            from_u32(11).unwrap(),
            1,
            &[
                "CRTC_ID",
                "Colorspace",
                "HDR_OUTPUT_METADATA",
                "max bpc",
                "link-status",
            ],
        );
        let controller = Discovery(
            route.crtc,
            6,
            &[
                "ACTIVE",
                "MODE_ID",
                "DEGAMMA_LUT",
                "CTM",
                "GAMMA_LUT",
                "VRR_ENABLED",
            ],
        );
        let plane = Discovery(
            route.plane,
            12,
            &[
                "FB_ID",
                "CRTC_ID",
                "SRC_X",
                "SRC_Y",
                "SRC_W",
                "SRC_H",
                "CRTC_X",
                "CRTC_Y",
                "CRTC_W",
                "CRTC_H",
                "IN_FENCE_FD",
            ],
        );
        let (mut mode, slot) = Modeset::build(
            route,
            (1920, 1080),
            from_u32(40).unwrap(),
            vrr_capable,
            &connector,
            &controller,
            &plane,
        )
        .unwrap();
        mode.on.set(slot, 88);
        mode.on.keep_primary();
        mode
    }

    #[test]
    fn vrr_requires_a_writable_range_with_both_fixed_and_variable_values() {
        for (mutable, kind, expected) in [
            (true, Kind::Range(0, 1), true),
            (false, Kind::Range(0, 1), false),
            (true, Kind::Range(1, 1), false),
            (true, Kind::Range(0, 0), false),
            (true, Kind::Other, false),
        ] {
            let field = Field {
                id: from_u32(11).unwrap(),
                mutable,
                value: 0,
                kind,
            };
            assert_eq!(field.supports_vrr(), expected);
        }
        let mode = panel(true);
        assert!(
            mode.verify_vrr(true, &[from_u32(6).unwrap()], &[1])
                .is_err()
        );
    }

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
