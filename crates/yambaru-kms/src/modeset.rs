use std::io;

use drm::buffer::DrmFourcc;
use drm::control::atomic::AtomicModeReq;
use drm::control::{
    AtomicCommitFlags as Flags, Device, PlaneType, ResourceHandle, ResourceHandles, crtc,
    framebuffer, plane, property,
};
use rustix::ioctl::{Opcode, Updater, ioctl, opcode};

use crate::card::{Card, Link};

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

    fn reset(&self, req: &mut AtomicModeReq, name: &str, value: u64) {
        if let Some((info, old)) = self.get(name)
            && info.mutable()
            && *old != value
        {
            req.add_raw_property(self.object.into(), info.handle(), value);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Route {
    pub crtc: crtc::Handle,
    pub plane: plane::Handle,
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

        let mut on = AtomicModeReq::new();
        let id = u64::from(u32::from(crtc));
        connector.set(&mut on, "CRTC_ID", id)?;
        connector.reset(&mut on, "Colorspace", 0);
        connector.reset(&mut on, "HDR_OUTPUT_METADATA", 0);
        connector.reset(&mut on, "max bpc", 8);
        controller.set(&mut on, "ACTIVE", 1)?;
        for name in ["DEGAMMA_LUT", "CTM", "GAMMA_LUT", "VRR_ENABLED"] {
            controller.reset(&mut on, name, 0);
        }
        // Don't inherit a hardware cursor or overlay from the previous master.
        for handle in card.plane_handles()? {
            if handle != plane.object && card.get_plane(handle)?.crtc() == Some(crtc) {
                let other = Properties::read(card, handle)?;
                other.set(&mut on, "CRTC_ID", 0)?;
                other.set(&mut on, "FB_ID", 0)?;
            }
        }
        let (width, height) = link.mode.size();
        for (name, value) in [
            ("CRTC_ID", id),
            ("FB_ID", u64::from(u32::from(initial))),
            ("SRC_X", 0),
            ("SRC_Y", 0),
            ("SRC_W", u64::from(width) << 16),
            ("SRC_H", u64::from(height) << 16),
            ("CRTC_X", 0),
            ("CRTC_Y", 0),
            ("CRTC_W", u64::from(width)),
            ("CRTC_H", u64::from(height)),
        ] {
            plane.set(&mut on, name, value)?;
        }
        let blob = card.create_property_blob(&link.mode)?;
        on.add_property(crtc, mode, blob);
        let result = card
            .atomic_commit(Flags::TEST_ONLY | Flags::ALLOW_MODESET, on.clone())
            .and_then(|()| card.atomic_commit(Flags::ALLOW_MODESET, on));
        // The kernel holds its own reference after a successful modeset.
        let _ = card.destroy_property_blob(blob.into());
        result?;
        Ok(Self { route, fb, off })
    }

    pub fn flip(&self, card: &Card, fb: framebuffer::Handle, cookie: u64) -> io::Result<()> {
        // drm-ffi's atomic_commit unconditionally zeros user_data. Keep the
        // exact same UAPI and pass a non-reused submission cookie instead.
        use drm_ffi::drm_mode_atomic as Atomic;
        const ATOMIC: Opcode = opcode::read_write::<Atomic>(b'd', 0xbc);
        let plane = u32::from(self.route.plane);
        let count = 1_u32;
        let property = u32::from(self.fb);
        let value = u64::from(u32::from(fb));
        let mut request = Atomic {
            flags: (Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT).bits(),
            count_objs: 1,
            objs_ptr: (&raw const plane) as u64,
            count_props_ptr: (&raw const count) as u64,
            props_ptr: (&raw const property) as u64,
            prop_values_ptr: (&raw const value) as u64,
            user_data: cookie,
            ..Default::default()
        };
        // SAFETY: DRM_IOCTL_MODE_ATOMIC takes drm_mode_atomic by reference.
        // The kernel copies all four one-element arrays before returning;
        // only the integer cookie, not a pointer, survives the ioctl.
        unsafe { ioctl(card, Updater::<ATOMIC, _>::new(&mut request))? };
        Ok(())
    }

    pub fn disable(&mut self, card: &Card) -> io::Result<()> {
        card.atomic_commit(Flags::ALLOW_MODESET, std::mem::take(&mut self.off))
    }
}
