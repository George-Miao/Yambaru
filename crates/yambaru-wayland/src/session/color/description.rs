use std::sync::Mutex;

use wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::{
    Primaries, TransferFunction as Transfer,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_params_v1::{
    Error, Request, WpImageDescriptionCreatorParamsV1 as Creator,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::{
    self as info, WpImageDescriptionInfoV1 as Information,
};
use wayland_protocols::wp::color_management::v1::server::wp_image_description_v1::{
    self as image, Cause, WpImageDescriptionV1 as ResourceImage,
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, New, Resource, WEnum};
use yambaru_color::{Color, Encoding, Kind, Target};

use super::State;

pub(super) const SUPPORTED: [(Primaries, Transfer); 2] = [
    (Primaries::Srgb, Transfer::Srgb),
    (Primaries::Bt2020, Transfer::St2084Pq),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Description {
    encoding: Encoding,
    peak: u16,
    cll: Option<u32>,
    fall: Option<u32>,
}

impl Description {
    pub const SDR: Self = Self {
        encoding: Encoding::Srgb,
        peak: 80,
        cll: None,
        fall: None,
    };

    fn pq(peak: u16) -> Self {
        Self {
            encoding: Encoding::Bt2020Pq,
            peak,
            cll: None,
            fall: None,
        }
    }

    pub fn output(target: Target) -> Self {
        match target.kind() {
            Kind::Hdr10 => Self::pq(target.peak() as u16),
            Kind::Sdr => Self::SDR,
            Kind::Capture => unreachable!("a capture destination is not a wl_output"),
        }
    }

    // Stable, non-zero v1 identities, independent of object lifetimes. Client
    // CLL/FALL are in 1..=10000 and imply default mastering luminance. Only
    // confirmed output records can have a non-default mastering peak.
    pub fn identity(self) -> u32 {
        let pq = u32::from(self.encoding == Encoding::Bt2020Pq);
        if self.cll.is_some() || self.fall.is_some() {
            return 1 << 31 | pq << 28 | self.cll.unwrap_or(0) << 14 | self.fall.unwrap_or(0);
        }
        (pq << 16) | u32::from(self.peak)
    }

    fn describe(self, info: &Information) {
        // CIE 1931 xy, scaled by 10^6. Luminances are nominal protocol
        // defaults; the SDR brightness policy is not a change of encoding.
        let (index, [rx, ry, gx, gy, bx, by], min, max, white) = match self.encoding {
            Encoding::Srgb => (
                0,
                [640000, 330000, 300000, 600000, 150000, 60000],
                2000,
                80,
                80,
            ),
            Encoding::Bt2020Pq => (
                1,
                [708000, 292000, 170000, 797000, 131000, 46000],
                50,
                10000,
                203,
            ),
        };
        let (primaries, transfer) = SUPPORTED[index];
        info.primaries(rx, ry, gx, gy, bx, by, 312700, 329000);
        info.primaries_named(primaries);
        info.tf_named(transfer);
        info.luminances(min, max, white);
        info.target_primaries(rx, ry, gx, gy, bx, by, 312700, 329000);
        info.target_luminance(min, u32::from(self.peak));
    }
}

#[derive(Default)]
pub(super) struct Image {
    ready: Option<Description>,
    observable: bool,
}

impl Image {
    pub fn source(&self) -> Option<Color> {
        self.ready.map(|description| match description.encoding {
            Encoding::Srgb => Color::SRGB,
            Encoding::Bt2020Pq => Color::PQ,
        })
    }

    pub fn create(
        init: &mut DataInit<'_, State>,
        resource: New<ResourceImage>,
        result: Result<Description, Cause>,
        observable: bool,
    ) {
        let image = init.init(
            resource,
            Self {
                ready: result.ok(),
                observable,
            },
        );
        match result {
            Ok(description) => image.ready(description.identity()),
            Err(cause) => image.failed(cause, format!("image description unavailable: {cause:?}")),
        }
    }
}

impl Dispatch<ResourceImage, Image> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ResourceImage,
        request: image::Request,
        image: &Image,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let image::Request::GetInformation { information } = request {
            let information = init.init(information, ());
            match image.ready {
                None => resource.post_error(image::Error::NotReady, "image description failed"),
                Some(_) if !image.observable => {
                    resource.post_error(image::Error::NoInformation, "client-created description")
                }
                Some(description) => {
                    description.describe(&information);
                    state.buffers.finish_information(information);
                }
            }
        }
    }
}

impl Dispatch<Information, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Information,
        _: info::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        unreachable!("image description information has only events")
    }
}

#[derive(Default)]
pub(super) struct Parameters {
    primaries: Option<Primaries>,
    transfer: Option<Transfer>,
    cll: Option<u32>,
    fall: Option<u32>,
}

impl Parameters {
    fn finish(&self) -> Result<Option<Description>, Error> {
        let (Some(primaries), Some(transfer)) = (self.primaries, self.transfer) else {
            return Err(Error::IncompleteSet);
        };
        let mut description = if transfer == Transfer::St2084Pq {
            Description::pq(10000)
        } else {
            Description::SDR
        };
        if self
            .fall
            .zip(self.cll)
            .is_some_and(|(fall, cll)| fall > cll)
            || [self.cll, self.fall]
                .into_iter()
                .flatten()
                .any(|level| level == 0 || level > u32::from(description.peak))
        {
            return Err(Error::InvalidLuminance);
        }
        description.cll = self.cll;
        description.fall = self.fall;
        Ok(SUPPORTED
            .contains(&(primaries, transfer))
            .then_some(description))
    }
}

fn set<T>(slot: &mut Option<T>, value: T) -> Result<(), Error> {
    if slot.is_some() {
        return Err(Error::AlreadySet);
    }
    *slot = Some(value);
    Ok(())
}

impl Dispatch<Creator, Mutex<Parameters>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        creator: &Creator,
        request: Request,
        parameters: &Mutex<Parameters>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let mut params = parameters.lock().unwrap();
        let result = match request {
            Request::SetTfNamed {
                tf: WEnum::Value(tf),
            } if SUPPORTED.iter().any(|&(_, name)| name == tf) => set(&mut params.transfer, tf),
            Request::SetTfNamed { .. } => Err(Error::InvalidTf),
            Request::SetPrimariesNamed {
                primaries: WEnum::Value(primaries),
            } if SUPPORTED.iter().any(|&(name, _)| name == primaries) => {
                set(&mut params.primaries, primaries)
            }
            Request::SetPrimariesNamed { .. } => Err(Error::InvalidPrimariesNamed),
            Request::SetMaxCll { max_cll } => set(&mut params.cll, max_cll),
            Request::SetMaxFall { max_fall } => set(&mut params.fall, max_fall),
            Request::Create { image_description } => match params.finish() {
                Ok(description) => {
                    Image::create(
                        init,
                        image_description,
                        description.ok_or(Cause::Unsupported),
                        false,
                    );
                    Ok(())
                }
                Err(error) => {
                    init.init(image_description, Image::default());
                    Err(error)
                }
            },
            _ => Err(Error::UnsupportedFeature),
        };
        if let Err(error) = result {
            creator.post_error(error, "invalid image description parameters");
        }
    }
}
