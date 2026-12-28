use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1 as pinch, zwp_pointer_gesture_swipe_v1 as swipe,
};

// Drain a single dispatch batch in wire order so transfer failures propagate to
// the guest driver rather than being lost in infallible Dispatch callbacks.
#[derive(Default)]
pub(super) struct Inbox {
    pub manager: Option<WlDataDeviceManager>,
    pub gestures: Option<ZwpPointerGesturesV1>,
    pub events: Vec<Message>,
}

pub(super) enum Message {
    Swipe(swipe::Event),
    Pinch(pinch::Event),
    Device(wl_data_device::Event),
    Offer(WlDataOffer, wl_data_offer::Event),
    Source(WlDataSource, wl_data_source::Event),
}

delegate_noop!(Inbox: WlDataDeviceManager);
delegate_noop!(Inbox: ZwpPointerGesturesV1);

impl Dispatch<WlRegistry, bool> for Inbox {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        gestures: &bool,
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
            "wl_data_device_manager" if version >= 3 => {
                state.manager = Some(registry.bind(name, 3, qh, ()))
            }
            "zwp_pointer_gestures_v1" if *gestures => {
                state.gestures = Some(registry.bind(name, 1, qh, ()))
            }
            _ => {}
        }
    }
}

impl Dispatch<swipe::ZwpPointerGestureSwipeV1, ()> for Inbox {
    fn event(
        state: &mut Self,
        _: &swipe::ZwpPointerGestureSwipeV1,
        event: swipe::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(Message::Swipe(event));
    }
}

impl Dispatch<pinch::ZwpPointerGesturePinchV1, ()> for Inbox {
    fn event(
        state: &mut Self,
        _: &pinch::ZwpPointerGesturePinchV1,
        event: pinch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.push(Message::Pinch(event));
    }
}

impl Dispatch<WlDataDevice, ()> for Inbox {
    event_created_child!(Inbox, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
    ]);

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
