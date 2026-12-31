//! Tablet-v2 objects are per seat binding, not per client. A newly bound
//! tool receives its description now, but no part of an earlier enter.

use smithay::input::Seat as InputSeat;
use smithay::utils::{SERIAL_COUNTER, Serial};
use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::{
    self as manager, ZwpTabletManagerV2 as Manager,
};
use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2 as seat;
pub(super) use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2 as Seat;
use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_tool_v2::{
    self as tool, ButtonState, Capability, Type, ZwpTabletToolV2 as Stylus,
};
use wayland_protocols::wp::tablet::zv2::server::zwp_tablet_v2::{
    self as tablet, ZwpTabletV2 as Pad,
};
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use super::{Device, Held, Pen, Position, State, Tablet, Tablets, Tip, Tool, Trigger};

pub(super) struct Binding {
    seat: Seat,
    tablet: Pad,
}

pub(super) struct Stream {
    tablet: Pad,
    tool: Stylus,
    pub entered: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Axes {
    pressure: bool,
    distance: bool,
    tilt: bool,
    rotation: bool,
    slider: bool,
    wheel: bool,
}

impl Tablets {
    pub(in crate::session) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<State, Manager, _>(1, ());
        Self::default()
    }

    pub(super) fn discover(
        &mut self,
        display: &DisplayHandle,
        id: u64,
        name: &str,
        sample: Tablet,
    ) {
        let device = match self.devices.iter_mut().find(|d| d.id == id) {
            Some(device) => device,
            None => {
                let mut device = Device {
                    id,
                    name: name.into(),
                    bindings: Vec::new(),
                    pens: Vec::new(),
                };
                for seat in &self.seats {
                    device.bind(display, seat);
                }
                self.devices.push(device);
                self.devices.last_mut().unwrap()
            }
        };
        if device.pens.iter().any(|p| p.kind == sample.tool) {
            return;
        }
        let axes = Axes {
            pressure: sample.pressure.is_some(),
            distance: sample.distance.is_some(),
            tilt: sample.tilt.is_some(),
            rotation: sample.rotation.is_some(),
            slider: sample.slider.is_some(),
            wheel: sample.wheel.is_some(),
        };
        let mut pen = Pen {
            kind: sample.tool,
            axes,
            streams: Vec::new(),
            proximity: None,
        };
        for binding in &device.bindings {
            pen.bind(display, binding);
        }
        device.pens.push(pen);
    }

    pub(in crate::session) fn remove(
        &mut self,
        device: u64,
        trigger: &mut Option<Trigger>,
    ) -> bool {
        let Some(index) = self.devices.iter().position(|d| d.id == device) else {
            return false;
        };
        let mut device = self.devices.swap_remove(index);
        for pen in &mut device.pens {
            pen.end(trigger);
        }
        for pen in device.pens {
            for stream in pen.streams {
                stream.tool.removed();
            }
        }
        for binding in device.bindings {
            binding.tablet.removed();
        }
        if self.selected.is_some_and(|(id, _)| id == device.id) {
            self.selected = None;
            return true;
        }
        false
    }
}

impl Device {
    fn bind(&mut self, display: &DisplayHandle, seat: &Seat) {
        let Some(client) = seat.client() else {
            return;
        };
        let Ok(tablet) = client.create_resource::<Pad, _, State>(display, seat.version(), ())
        else {
            return;
        };
        seat.tablet_added(&tablet);
        if !self.name.is_empty() {
            tablet.name(self.name.clone());
        }
        tablet.done();
        let binding = Binding {
            seat: seat.clone(),
            tablet,
        };
        for pen in &mut self.pens {
            pen.bind(display, &binding);
        }
        self.bindings.push(binding);
    }
}

impl Pen {
    fn bind(&mut self, display: &DisplayHandle, binding: &Binding) {
        let Some(client) = binding.seat.client() else {
            return;
        };
        let Ok(tool) =
            client.create_resource::<Stylus, _, State>(display, binding.seat.version(), ())
        else {
            return;
        };
        binding.seat.tool_added(&tool);
        tool._type(match self.kind {
            Tool::Pen => Type::Pen,
            Tool::Brush => Type::Brush,
            Tool::Eraser => Type::Eraser,
            Tool::Pencil => Type::Pencil,
            Tool::Airbrush => Type::Airbrush,
            Tool::Mouse => Type::Mouse,
            Tool::Lens => Type::Lens,
        });
        for (supported, capability) in [
            (self.axes.pressure, Capability::Pressure),
            (self.axes.distance, Capability::Distance),
            (self.axes.tilt, Capability::Tilt),
            (self.axes.rotation, Capability::Rotation),
            (self.axes.slider, Capability::Slider),
            (self.axes.wheel, Capability::Wheel),
        ] {
            if supported {
                tool.capability(capability);
            }
        }
        tool.done();
        self.streams.push(Stream {
            tablet: binding.tablet.clone(),
            tool,
            entered: false,
        });
    }

    fn forget(&mut self, tool: &Stylus, trigger: &mut Option<Trigger>) -> bool {
        let Some(active) = &mut self.proximity else {
            return false;
        };
        if !self.streams.iter().any(|s| s.entered) {
            active.revoke(trigger);
            return true;
        }
        active.cursor.release(tool)
    }
}

impl Stream {
    pub(super) fn owns(&self, resource: &Stylus) -> bool {
        self.entered && self.tool == *resource
    }

    pub(super) fn enter(&mut self, serial: u32, surface: &WlSurface) {
        if self.tablet.is_alive() && self.tool.id().same_client_as(&surface.id()) {
            self.entered = true;
            self.tool.proximity_in(serial, &self.tablet, surface);
        }
    }

    pub(super) fn report(
        &self,
        axes: &Axes,
        sample: Tablet,
        point: Position,
        scale: f64,
        serial: Option<Serial>,
    ) {
        let tool = &self.tool;
        tool.motion(point.x * scale, point.y * scale);
        if axes.pressure
            && let Some(p) = sample.pressure
        {
            tool.pressure((p * 65535.).round() as u32);
        }
        if axes.distance
            && let Some(d) = sample.distance
        {
            tool.distance((d * 65535.).round() as u32);
        }
        if axes.tilt
            && let Some((x, y)) = sample.tilt
        {
            tool.tilt(x, y);
        }
        if axes.rotation
            && let Some(degrees) = sample.rotation
        {
            tool.rotation(degrees);
        }
        if axes.slider
            && let Some(s) = sample.slider
        {
            tool.slider((s * 65535.).round() as i32);
        }
        if axes.wheel
            && let Some((degrees, clicks)) = sample.wheel
            && (degrees != 0. || clicks != 0)
        {
            tool.wheel(degrees, clicks);
        }
        match sample.phase {
            Tip::Down => tool.down(serial.unwrap().into()),
            Tip::Up => tool.up(),
            Tip::Button { code, down } => tool.button(
                serial.unwrap().into(),
                code,
                if down {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
            ),
            Tip::In | Tip::Motion => (),
            Tip::Out | Tip::Cancel => unreachable!(),
        }
        tool.frame(sample.time);
    }

    pub(super) fn leave(&mut self, held: &Held, time: u32) {
        if !self.entered {
            return;
        }
        self.entered = false;
        if held.down {
            self.tool.up();
        }
        for &button in &held.buttons {
            self.tool.button(
                SERIAL_COUNTER.next_serial().into(),
                button,
                ButtonState::Released,
            );
        }
        self.tool.proximity_out();
        self.tool.frame(time);
    }
}

impl GlobalDispatch<Manager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Manager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Manager,
        request: manager::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetTabletSeat { tablet_seat, seat } = request {
            let listener = init.init(tablet_seat, ());
            if InputSeat::<Self>::from_resource(&seat).as_ref() != Some(&state.seat) {
                return;
            }
            for device in &mut state.tablets.devices {
                device.bind(display, &listener);
            }
            state.tablets.seats.push(listener);
        }
    }
}

impl Dispatch<Seat, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Seat,
        _: seat::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _: ClientId, seat: &Seat, _: &()) {
        // Earlier tool and tablet resources outlive this listener.
        state.tablets.seats.retain(|existing| existing != seat);
    }
}

impl Dispatch<Pad, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Pad,
        _: tablet::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _: ClientId, tablet: &Pad, _: &()) {
        for device in &mut state.tablets.devices {
            device.bindings.retain(|b| b.tablet != *tablet);
            for pen in &mut device.pens {
                if let Some(tool) = &pen.proximity
                    && let Some(stream) = pen
                        .streams
                        .iter_mut()
                        .find(|s| s.tablet == *tablet && s.entered)
                {
                    stream.leave(&tool.held, tool.last.time);
                    let resource = stream.tool.clone();
                    state.dirty |= pen.forget(&resource, &mut state.trigger);
                }
            }
        }
    }
}

impl Dispatch<Stylus, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        tool: &Stylus,
        request: tool::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let tool::Request::SetCursor {
            serial,
            surface,
            hotspot_x,
            hotspot_y,
        } = request
        {
            state.sync_tablets();
            state.dirty |= state
                .tablets
                .set_cursor(tool, serial, surface, (hotspot_x, hotspot_y));
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, tool: &Stylus, _: &()) {
        for device in &mut state.tablets.devices {
            for pen in &mut device.pens {
                if let Some(i) = pen.streams.iter().position(|s| s.tool == *tool) {
                    if pen.streams.swap_remove(i).entered {
                        state.dirty |= pen.forget(tool, &mut state.trigger);
                    }
                    return;
                }
            }
        }
    }
}
