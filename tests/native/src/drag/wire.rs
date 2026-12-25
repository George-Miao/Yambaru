use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};

// Drain a single dispatch batch in wire order so transfer failures propagate to
// the guest driver rather than being lost in infallible Dispatch callbacks.
#[derive(Default)]
pub(super) struct Inbox {
    pub manager: Option<WlDataDeviceManager>,
    pub events: Vec<Message>,
}

pub(super) enum Message {
    Device(wl_data_device::Event),
    Offer(WlDataOffer, wl_data_offer::Event),
    Source(WlDataSource, wl_data_source::Event),
}

delegate_noop!(Inbox: WlDataDeviceManager);

impl Dispatch<WlRegistry, ()> for Inbox {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_data_device_manager"
            && version >= 3
        {
            state.manager = Some(registry.bind(name, 3, qh, ()));
        }
    }
}

impl Dispatch<WlDataDevice, ()> for Inbox {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(Message::Device(event));
    }

    event_created_child!(Inbox, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
    ]);
}

impl Dispatch<WlDataSource, ()> for Inbox {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(Message::Source(source.clone(), event));
    }
}

impl Dispatch<WlDataOffer, ()> for Inbox {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(Message::Offer(offer.clone(), event));
    }
}
