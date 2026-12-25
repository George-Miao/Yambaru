use std::io;
use std::os::fd::AsFd;

use drm::buffer::DrmFourcc;
use drm::control::atomic::AtomicModeReq;
use drm::control::{
    AtomicCommitFlags as Flags, Device, PlaneType, ResourceHandle, ResourceHandles, crtc,
    framebuffer, plane, property,
};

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

fn primary(
    card: &Card,
    resources: &ResourceHandles,
    link: &Link,
) -> io::Result<(crtc::Handle, Properties<plane::Handle>)> {
    let mut crtcs = Vec::new();
    for &handle in link.connector.encoders() {
        let encoder = card.get_encoder(handle)?;
        crtcs.extend(resources.filter_crtcs(encoder.possible_crtcs()));
        if link.connector.current_encoder() == Some(handle)
            && let Some(crtc) = encoder.crtc()
        {
            crtcs.insert(0, crtc);
        }
    }
    let planes = card.plane_handles()?;
    for crtc in crtcs {
        for &handle in &planes {
            let plane = card.get_plane(handle)?;
            if !plane.formats().contains(&(DrmFourcc::Xrgb8888 as u32))
                || !resources
                    .filter_crtcs(plane.possible_crtcs())
                    .contains(&crtc)
                || plane.crtc().is_some_and(|active| active != crtc)
            {
                continue;
            }
            let props = Properties::read(card, handle)?;
            if props
                .get("type")
                .is_some_and(|(_, ty)| *ty == PlaneType::Primary as u64)
            {
                return Ok((crtc, props));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no compatible XRGB8888 primary plane",
    ))
}

pub(super) struct Modeset {
    pub crtc: crtc::Handle,
    plane: plane::Handle,
    fb: property::Handle,
    off: AtomicModeReq,
}

impl Modeset {
    pub fn enable(
        card: &Card,
        resources: &ResourceHandles,
        link: &Link,
        initial: framebuffer::Handle,
    ) -> io::Result<Self> {
        let (crtc, plane) = primary(card, resources, link)?;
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
        Ok(Self {
            crtc,
            plane: plane.object,
            fb,
            off,
        })
    }

    pub fn flip(&self, card: &Card, fb: framebuffer::Handle) -> io::Result<()> {
        // The steady-state request changes exactly one property. Pass fixed
        // arrays to drm-rs rather than allocating an AtomicModeReq per frame.
        drm_ffi::mode::atomic_commit(
            card.as_fd(),
            (Flags::NONBLOCK | Flags::PAGE_FLIP_EVENT).bits(),
            &mut [self.plane.into()],
            &mut [1],
            &mut [self.fb.into()],
            &mut [u64::from(u32::from(fb))],
        )
    }

    pub fn disable(&mut self, card: &Card) -> io::Result<()> {
        card.atomic_commit(Flags::ALLOW_MODESET, std::mem::take(&mut self.off))
    }
}
