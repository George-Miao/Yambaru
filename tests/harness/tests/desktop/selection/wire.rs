use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;

use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1};

pub(super) const MIME: &str = "text/plain;charset=utf-8";

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Offer {
    Clipboard(WlDataOffer),
    Primary(ZwpPrimarySelectionOfferV1),
}

#[derive(Default, Debug, PartialEq)]
pub(super) struct Notices {
    pub clipboard: Vec<Option<Offer>>,
    pub primary: Vec<Option<Offer>>,
    pub sent: Vec<&'static str>,
    pub cancelled: Vec<&'static str>,
}

impl Notices {
    pub fn clipboard(&self) -> Offer {
        let [Some(offer)] = self.clipboard.as_slice() else {
            panic!("expected one clipboard offer: {self:?}");
        };
        offer.clone()
    }

    pub fn primary(&self) -> Offer {
        let [Some(offer)] = self.primary.as_slice() else {
            panic!("expected one primary offer: {self:?}");
        };
        offer.clone()
    }

    fn send(&mut self, text: &'static str, mime: &str, fd: OwnedFd) {
        assert_eq!(mime, MIME);
        File::from(fd).write_all(text.as_bytes()).unwrap();
        self.sent.push(text);
    }
}

#[derive(Default)]
pub(super) struct Wire {
    pub clipboard: Option<WlDataDeviceManager>,
    pub primary: Option<ZwpPrimarySelectionDeviceManagerV1>,
    pub notices: Notices,
    advertised: Option<Offer>,
}

delegate_noop!(Wire: WlDataDeviceManager);
delegate_noop!(Wire: ZwpPrimarySelectionDeviceManagerV1);

impl Dispatch<WlRegistry, ()> for Wire {
    fn event(
        wire: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_data_device_manager" => {
                wire.clipboard = Some(registry.bind(name, version.min(3), qh, ()))
            }
            "zwp_primary_selection_device_manager_v1" => {
                wire.primary = Some(registry.bind(name, 1, qh, ()))
            }
            "zwlr_data_control_manager_v1" | "ext_data_control_manager_v1" => {
                panic!("unprivileged client saw {interface}")
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for Wire {
    event_created_child!(Wire, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
    ]);

    fn event(
        wire: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            let offer = id.map(Offer::Clipboard);
            assert_eq!(wire.advertised.take(), offer);
            wire.notices.clipboard.push(offer);
        }
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, ()> for Wire {
    event_created_child!(Wire, ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ())
    ]);

    fn event(
        wire: &mut Self,
        _: &ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_device_v1::Event::Selection { id } = event {
            let offer = id.map(Offer::Primary);
            assert_eq!(wire.advertised.take(), offer);
            wire.notices.primary.push(offer);
        }
    }
}

impl Dispatch<WlDataOffer, ()> for Wire {
    fn event(
        wire: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            assert_eq!(mime_type, MIME);
            wire.advertised = Some(Offer::Clipboard(offer.clone()));
        }
    }
}

impl Dispatch<ZwpPrimarySelectionOfferV1, ()> for Wire {
    fn event(
        wire: &mut Self,
        offer: &ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            assert_eq!(mime_type, MIME);
            wire.advertised = Some(Offer::Primary(offer.clone()));
        }
    }
}

impl Dispatch<WlDataSource, &'static str> for Wire {
    fn event(
        wire: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        text: &&'static str,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                wire.notices.send(text, &mime_type, fd)
            }
            wl_data_source::Event::Cancelled => {
                wire.notices.cancelled.push(text);
                source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, &'static str> for Wire {
    fn event(
        wire: &mut Self,
        source: &ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        text: &&'static str,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { mime_type, fd } => {
                wire.notices.send(text, &mime_type, fd)
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
                wire.notices.cancelled.push(text);
                source.destroy();
            }
            _ => {}
        }
    }
}
