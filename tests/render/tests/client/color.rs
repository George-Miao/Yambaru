use std::io;

use wayland_client::WEnum::Value;
use wayland_client::protocol::{wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_v1::WpColorManagementSurfaceV1;
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{
    self as manager, Feature, Primaries, RenderIntent, TransferFunction,
};
use wayland_protocols::wp::color_management::v1::client::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1;
use wayland_protocols::wp::color_management::v1::client::wp_image_description_v1::{
    self as image, WpImageDescriptionV1,
};
use wayland_protocols::wp::color_representation::v1::client::wp_color_representation_manager_v1 as representation;
use wayland_protocols::wp::color_representation::v1::client::wp_color_representation_surface_v1::{
    AlphaMode, Coefficients, Range, WpColorRepresentationSurfaceV1,
};

use super::{Buffer, Child, Client, Event, State};

#[derive(Default)]
pub(super) struct Capabilities {
    pub manager: Option<manager::WpColorManagerV1>,
    pub representation: Option<representation::WpColorRepresentationManagerV1>,
    parametric: bool,
    perceptual: bool,
    primaries: Vec<Primaries>,
    transfers: Vec<TransferFunction>,
    alpha: Vec<AlphaMode>,
    rgb: bool,
    xr30: bool,
    managed: bool,
    represented: bool,
}

pub struct Tags {
    surface: WpColorManagementSurfaceV1,
    representation: WpColorRepresentationSurfaceV1,
    srgb: WpImageDescriptionV1,
    pq: WpImageDescriptionV1,
}

impl Tags {
    pub fn srgb(&self) {
        self.surface
            .set_image_description(&self.srgb, RenderIntent::Perceptual);
    }

    pub fn pq(&self) {
        self.surface
            .set_image_description(&self.pq, RenderIntent::Perceptual);
    }

    pub fn clear(&self) {
        self.surface.unset_image_description();
    }
}

impl Drop for Tags {
    fn drop(&mut self) {
        self.surface.destroy();
        self.representation.destroy();
        self.srgb.destroy();
        self.pq.destroy();
    }
}

impl Client {
    /// Equal-width vertical neutral patches in little-endian XR30.
    pub fn patches<const N: usize>(&self, id: u32, codes: [u32; N]) -> Buffer {
        assert!(N > 0 && (super::SIDE as usize).is_multiple_of(N));
        assert!(self.state.colors.xr30, "no 10-bit SHM advertised");
        let buffer = self.shm_format(id, wl_shm::Format::Xrgb2101010);
        let pixels = codes.map(|n| {
            assert!(n < 1024);
            (0xc000_0000 | n << 20 | n << 10 | n).to_le_bytes()
        });
        buffer.rows(std::array::from_fn(|x| {
            pixels[x * N / super::SIDE as usize]
        }));
        buffer
    }

    pub fn translucent(&self, id: u32) -> Buffer {
        let buffer = self.shm_format(id, wl_shm::Format::Argb8888);
        buffer.paint([188, 188, 188, 128]);
        buffer
    }

    pub fn straight(&self, child: &Child) -> WpColorRepresentationSurfaceV1 {
        self.represent(&child.surface, AlphaMode::Straight)
    }

    fn represent(
        &self,
        surface: &wl_surface::WlSurface,
        alpha: AlphaMode,
    ) -> WpColorRepresentationSurfaceV1 {
        let caps = &self.state.colors;
        assert!(caps.represented && caps.rgb && caps.alpha.contains(&alpha));
        let object =
            caps.representation
                .as_ref()
                .unwrap()
                .get_surface(surface, &self.queue.handle(), ());
        object.set_coefficients_and_range(Coefficients::Identity, Range::Full);
        object.set_alpha_mode(alpha);
        object
    }

    pub(super) fn require_pq(&self) -> io::Result<()> {
        let caps = &self.state.colors;
        if !caps.xr30
            || !caps.managed
            || !caps.parametric
            || !caps.perceptual
            || !caps.primaries.contains(&Primaries::Bt2020)
            || !caps.transfers.contains(&TransferFunction::St2084Pq)
        {
            return Err(io::Error::other(
                "need XR30 SHM and parametric BT.2020/PQ with perceptual intent",
            ));
        }
        Ok(())
    }

    pub(super) fn tag_pq(&mut self) -> io::Result<WpColorManagementSurfaceV1> {
        self.require_pq()?;
        let (description, identity) =
            self.describe(Primaries::Bt2020, TransferFunction::St2084Pq)?;
        if identity.is_none() {
            description.destroy();
            return Err(io::Error::other("BT.2020/PQ image description rejected"));
        }
        let surface = self.state.colors.manager.as_ref().unwrap().get_surface(
            self.window.surface(),
            &self.queue.handle(),
            (),
        );
        surface.set_image_description(&description, RenderIntent::Perceptual);
        description.destroy();
        Ok(surface)
    }

    pub fn tags(&mut self) -> Tags {
        let caps = &self.state.colors;
        assert!(caps.managed && caps.parametric && caps.perceptual);
        let qh = self.queue.handle();
        let surface = caps
            .manager
            .as_ref()
            .unwrap()
            .get_surface(self.window.surface(), &qh, ());
        let representation =
            self.represent(self.window.surface(), AlphaMode::PremultipliedElectrical);
        let (srgb, s) = self
            .describe(Primaries::Srgb, TransferFunction::Srgb)
            .unwrap();
        let (pq, p) = self
            .describe(Primaries::Bt2020, TransferFunction::St2084Pq)
            .unwrap();
        assert_ne!(s.unwrap(), p.unwrap());
        // Individually advertised traits need not form a supported combination.
        let (bad, failed) = self
            .describe(Primaries::Srgb, TransferFunction::St2084Pq)
            .unwrap();
        assert_eq!(failed, None, "unsupported cross-pair accepted");
        bad.destroy();
        Tags {
            surface,
            representation,
            srgb,
            pq,
        }
    }

    fn describe(
        &mut self,
        primaries: Primaries,
        tf: TransferFunction,
    ) -> io::Result<(WpImageDescriptionV1, Option<u32>)> {
        let caps = &self.state.colors;
        assert!(caps.primaries.contains(&primaries) && caps.transfers.contains(&tf));
        let qh = self.queue.handle();
        let creator = caps
            .manager
            .as_ref()
            .unwrap()
            .create_parametric_creator(&qh, ());
        creator.set_primaries_named(primaries);
        creator.set_tf_named(tf);
        let description = creator.create(&qh, ());
        self.queue.flush().map_err(io::Error::other)?;
        let Event::Description(id, identity) =
            self.wait_for(|e| matches!(e, Event::Description(..)))?
        else {
            unreachable!()
        };
        assert_eq!(id, description.id().protocol_id());
        Ok((description, identity))
    }
}

impl Dispatch<manager::WpColorManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &manager::WpColorManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use manager::Event::*;
        let caps = &mut state.colors;
        assert!(!caps.managed);
        match event {
            SupportedFeature {
                feature: Value(Feature::Parametric),
            } => caps.parametric = true,
            SupportedIntent {
                render_intent: Value(RenderIntent::Perceptual),
            } => caps.perceptual = true,
            SupportedPrimariesNamed {
                primaries: Value(p),
            } => caps.primaries.push(p),
            SupportedTfNamed { tf: Value(tf) } => caps.transfers.push(tf),
            Done => caps.managed = true,
            _ => (),
        }
    }
}

impl Dispatch<representation::WpColorRepresentationManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &representation::WpColorRepresentationManagerV1,
        event: representation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use representation::Event::*;
        let caps = &mut state.colors;
        assert!(!caps.represented);
        match event {
            SupportedAlphaMode {
                alpha_mode: Value(a),
            } => caps.alpha.push(a),
            SupportedCoefficientsAndRanges {
                coefficients: Value(Coefficients::Identity),
                range: Value(Range::Full),
            } => caps.rgb = true,
            Done => caps.represented = true,
            _ => (),
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for State {
    fn event(
        state: &mut Self,
        description: &WpImageDescriptionV1,
        event: image::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let identity = match event {
            image::Event::Ready { identity } if identity != 0 => Some(identity),
            image::Event::Failed {
                cause: Value(image::Cause::Unsupported),
                ..
            } => None,
            _ => panic!("unexpected image description event: {event:?}"),
        };
        state
            .events
            .push(Event::Description(description.id().protocol_id(), identity));
    }
}

impl Dispatch<wl_shm::WlShm, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_shm::WlShm,
        event: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_shm::Event::Format {
            format: Value(wl_shm::Format::Xrgb2101010),
        } = event
        {
            state.colors.xr30 = true;
        }
    }
}

delegate_noop!(State: WpImageDescriptionCreatorParamsV1);
delegate_noop!(State: WpColorManagementSurfaceV1);
delegate_noop!(State: WpColorRepresentationSurfaceV1);
