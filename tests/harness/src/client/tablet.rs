use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_manager_v2::ZwpTabletManagerV2;
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_seat_v2::{
    self as seat, ZwpTabletSeatV2,
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::{
    ButtonState, Event, ZwpTabletToolV2,
};
use wayland_protocols::wp::tablet::zv2::client::zwp_tablet_v2::{self as tablet, ZwpTabletV2};

use super::{ClientEvent, Surface, Window, XdgClient};

/// Tablet-v2 wire values. Serials belong to Wayland input events, never
/// hardware.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabletEvent {
    TabletAdded,
    TabletReady,
    TabletRemoved,
    ToolAdded,
    ToolRemoved,
    Capability(u32),
    Type(u32),
    Ready,
    In { serial: u32, surface: Surface },
    Out,
    Down(u32),
    Up,
    Motion { x: f64, y: f64 },
    Pressure(u32),
    Distance(u32),
    Tilt { x: f64, y: f64 },
    Rotation(f64),
    Slider(i32),
    Wheel { degrees: f64, clicks: i32 },
    Button { serial: u32, code: u32, down: bool },
    Frame(u32),
}

#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) manager: Option<ZwpTabletManagerV2>,
    pub(super) initial_seat: Option<ZwpTabletSeatV2>,
    focus: Vec<(u32, ZwpTabletToolV2)>,
}

impl XdgClient {
    /// Subscribe on this queue. One binding is made automatically at connect.
    pub fn bind_tablet_seat(&self) -> Option<ZwpTabletSeatV2> {
        let manager = self.window.tablet.manager.as_ref()?;
        Some(manager.get_tablet_seat(self.seat()?, &self.queue.handle(), ()))
    }

    /// Stop the initial subscription without releasing its tablets or tools.
    pub fn release_tablet_seat(&mut self) {
        if let Some(seat) = self.window.tablet.initial_seat.take() {
            seat.destroy();
        }
    }

    /// Look up the tool of a still-current proximity-in for set_cursor.
    pub fn tablet_tool(&self, serial: u32) -> Option<&ZwpTabletToolV2> {
        self.window
            .tablet
            .focus
            .iter()
            .find_map(|(enter, tool)| (*enter == serial).then_some(tool))
    }

    /// Unassigned surface for a cursor, separate from the XDG surface tree.
    pub fn cursor_surface(&self) -> WlSurface {
        self.compositor.create_surface(&self.queue.handle(), ())
    }
}

delegate_noop!(Window: ignore WlSurface);
delegate_noop!(Window: ZwpTabletManagerV2);

impl Dispatch<ZwpTabletSeatV2, ()> for Window {
    event_created_child!(Window, ZwpTabletSeatV2, [
        seat::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
        seat::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, ())
    ]);

    fn event(
        window: &mut Self,
        _: &ZwpTabletSeatV2,
        event: seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            seat::Event::TabletAdded { .. } => TabletEvent::TabletAdded,
            seat::Event::ToolAdded { .. } => TabletEvent::ToolAdded,
            _ => return,
        };
        window.events.push(ClientEvent::Tablet(event));
    }
}

impl Dispatch<ZwpTabletV2, ()> for Window {
    fn event(
        window: &mut Self,
        tablet: &ZwpTabletV2,
        event: tablet::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            tablet::Event::Done => TabletEvent::TabletReady,
            tablet::Event::Removed => {
                tablet.destroy();
                TabletEvent::TabletRemoved
            }
            _ => return,
        };
        window.events.push(ClientEvent::Tablet(event));
    }
}

impl Dispatch<ZwpTabletToolV2, ()> for Window {
    fn event(
        window: &mut Self,
        tool: &ZwpTabletToolV2,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            Event::Type { tool_type } => TabletEvent::Type(tool_type.into()),
            Event::Capability { capability } => TabletEvent::Capability(capability.into()),
            Event::Done => TabletEvent::Ready,
            Event::Removed => {
                tool.destroy();
                TabletEvent::ToolRemoved
            }
            Event::ProximityIn {
                serial, surface, ..
            } => {
                let Some(surface) = surface.data::<Surface>().copied() else {
                    return;
                };
                window.tablet.focus.push((serial, tool.clone()));
                TabletEvent::In { serial, surface }
            }
            Event::ProximityOut => {
                window.tablet.focus.retain(|(_, active)| active != tool);
                TabletEvent::Out
            }
            Event::Down { serial } => TabletEvent::Down(serial),
            Event::Up => TabletEvent::Up,
            Event::Motion { x, y } => TabletEvent::Motion { x, y },
            Event::Pressure { pressure } => TabletEvent::Pressure(pressure),
            Event::Distance { distance } => TabletEvent::Distance(distance),
            Event::Tilt { tilt_x, tilt_y } => TabletEvent::Tilt {
                x: tilt_x,
                y: tilt_y,
            },
            Event::Rotation { degrees } => TabletEvent::Rotation(degrees),
            Event::Slider { position } => TabletEvent::Slider(position),
            Event::Wheel { degrees, clicks } => TabletEvent::Wheel { degrees, clicks },
            Event::Button {
                serial,
                button,
                state: WEnum::Value(state),
            } => TabletEvent::Button {
                serial,
                code: button,
                down: state == ButtonState::Pressed,
            },
            Event::Frame { time } => TabletEvent::Frame(time),
            _ => return,
        };
        window.events.push(ClientEvent::Tablet(event));
    }
}
