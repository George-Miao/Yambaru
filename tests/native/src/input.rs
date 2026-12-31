use std::io;

use serde::Serialize;
use wayland_client::protocol::wl_pointer::{Axis, AxisRelativeDirection, AxisSource};
use yambaru_harness::{ClientEvent, Surface, TabletEvent};

use crate::trace::{Client, Event, Trace};

const LEFT: u32 = 0x110;
const TEXT: &str = "01234567890123456789012345678901234567890123456789";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Observe,
    Select,
    Move,
    StaleMove,
    Drag,
    StaleDrag,
}

pub enum Request {
    Move(u32),
    Drag(u32),
}

#[derive(Default)]
pub struct Batch {
    pub size: Option<(i32, i32)>,
    pub request: Option<Request>,
}

pub struct Input {
    client: Client,
    devices: bool,
    pub mode: Mode,
    pub framed: bool,
    pub focused: bool,
    suggested: Option<(i32, i32)>,
    size: (i32, i32),
    caret: Option<usize>,
    anchor: Option<usize>,
    previous: Option<u32>,
}

impl Input {
    pub fn new(client: Client, devices: bool) -> Self {
        Self {
            client,
            devices,
            mode: Mode::Observe,
            framed: false,
            focused: false,
            suggested: None,
            size: (400, 320),
            caret: None,
            anchor: None,
            previous: None,
        }
    }

    pub fn handle(&mut self, events: &[ClientEvent], trace: &mut Trace) -> io::Result<Batch> {
        let mut batch = Batch::default();
        for &event in events {
            let record = match event {
                ClientEvent::Configure { width, height, .. } => {
                    // Initial output-size hints may recur on activation. Only a
                    // new explicit size after mapping overrides the fixture
                    // geometry.
                    let hint = (width, height);
                    if let Some(last) = self.suggested.replace(hint)
                        && last != hint
                        && width > 0
                        && height > 0
                    {
                        self.size = hint;
                    }
                    batch.size = Some(self.size);
                    continue;
                }
                ClientEvent::Close => return Err(io::Error::other("unexpected XDG close")),
                ClientEvent::Frame(id) => {
                    self.framed = true;
                    Event::Frame { id }
                }
                ClientEvent::KeyboardFocus(focused) => {
                    self.focused = focused;
                    if focused {
                        Event::KeyboardEnter
                    } else {
                        Event::KeyboardLeave
                    }
                }
                ClientEvent::EnterKey(key) => Event::EnterKey { key },
                ClientEvent::Key {
                    key,
                    pressed,
                    serial,
                    time,
                } => Event::Key {
                    key,
                    pressed,
                    serial,
                    time,
                },
                ClientEvent::PointerFocus(None) => {
                    self.caret = None;
                    self.anchor = None;
                    Event::PointerLeave
                }
                ClientEvent::PointerEnter { x, y } => {
                    self.caret = Some(column(x));
                    Event::PointerEnter { x, y }
                }
                ClientEvent::Motion { x, y } => {
                    self.caret = Some(column(x));
                    Event::Motion { x, y }
                }
                ClientEvent::Relative {
                    time_us,
                    delta: (dx, dy),
                    unaccelerated: (raw_dx, raw_dy),
                } => Event::Relative {
                    time_us,
                    dx,
                    dy,
                    raw_dx,
                    raw_dy,
                },
                ClientEvent::Button {
                    button,
                    pressed,
                    serial,
                    time,
                } => {
                    trace.emit(
                        self.client,
                        Event::Button {
                            button,
                            pressed,
                            serial,
                            time,
                        },
                    )?;
                    if button == LEFT && self.client == Client::A {
                        if pressed {
                            batch.request = self.press(serial)?;
                        } else if let (Some(anchor), Some(caret)) = (self.anchor.take(), self.caret)
                        {
                            let (start, end) = (anchor.min(caret), anchor.max(caret));
                            trace.emit(
                                Client::A,
                                Event::Selection {
                                    start,
                                    end,
                                    text: &TEXT[start..end],
                                },
                            )?;
                        }
                    }
                    continue;
                }
                _ if self.devices => {
                    let Some(record) = device(event) else {
                        continue;
                    };
                    record
                }
                _ => continue,
            };
            trace.emit(self.client, record)?;
        }
        Ok(batch)
    }

    fn press(&mut self, serial: u32) -> io::Result<Option<Request>> {
        let previous = self.previous.replace(serial);
        let stale =
            || previous.ok_or_else(|| io::Error::other("no earlier A press for stale serial"));
        let caret = self
            .caret
            .ok_or_else(|| io::Error::other("A press without pointer focus"))?;
        Ok(match self.mode {
            Mode::Observe => None,
            Mode::Select => {
                self.anchor = Some(caret);
                None
            }
            Mode::Move => Some(Request::Move(serial)),
            Mode::StaleMove => Some(Request::Move(stale()?)),
            Mode::Drag => Some(Request::Drag(serial)),
            Mode::StaleDrag => Some(Request::Drag(stale()?)),
        })
    }
}

fn device(event: ClientEvent) -> Option<Event<'static>> {
    Some(match event {
        ClientEvent::Keymap => Event::Keymap,
        ClientEvent::RepeatInfo { rate, delay } => Event::RepeatInfo { rate, delay },
        ClientEvent::Modifiers {
            serial,
            depressed,
            latched,
            locked,
            group,
        } => Event::Modifiers {
            serial,
            depressed,
            latched,
            locked,
            group,
        },
        ClientEvent::AxisSource(source) => Event::AxisSource {
            source: match source {
                AxisSource::Wheel => "wheel",
                AxisSource::Finger => "finger",
                AxisSource::Continuous => "continuous",
                AxisSource::WheelTilt => "wheel_tilt",
                _ => return None,
            },
        },
        ClientEvent::AxisRelativeDirection { axis, direction } => Event::AxisRelativeDirection {
            axis: axis_name(axis)?,
            direction: match direction {
                AxisRelativeDirection::Identical => "identical",
                AxisRelativeDirection::Inverted => "inverted",
                _ => return None,
            },
        },
        ClientEvent::AxisValue120 { axis, value120 } => Event::AxisValue120 {
            axis: axis_name(axis)?,
            value120,
        },
        ClientEvent::VerticalAxis { time, value } => Event::Axis {
            axis: "vertical",
            time,
            value,
        },
        ClientEvent::HorizontalAxis { time, value } => Event::Axis {
            axis: "horizontal",
            time,
            value,
        },
        ClientEvent::VerticalStop(time) => Event::AxisStop {
            axis: "vertical",
            time,
        },
        ClientEvent::HorizontalStop(time) => Event::AxisStop {
            axis: "horizontal",
            time,
        },
        ClientEvent::AxisFrame => Event::AxisFrame,
        ClientEvent::TouchCapability(present) => Event::TouchCapability { present },
        ClientEvent::TouchDown {
            serial,
            time,
            surface,
            id,
            x,
            y,
        } => Event::TouchDown {
            serial,
            time,
            toplevel: surface == Surface::Toplevel,
            id,
            x,
            y,
        },
        ClientEvent::TouchMotion { time, id, x, y } => Event::TouchMotion { time, id, x, y },
        ClientEvent::TouchUp { serial, time, id } => Event::TouchUp { serial, time, id },
        ClientEvent::TouchFrame => Event::TouchFrame,
        ClientEvent::TouchCancel => Event::TouchCancel,
        ClientEvent::Tablet(sample) => match sample {
            TabletEvent::TabletAdded => Event::TabletAdded,
            TabletEvent::TabletReady => Event::TabletDeviceReady,
            TabletEvent::TabletRemoved => Event::TabletRemoved,
            TabletEvent::ToolAdded => Event::TabletToolAdded,
            TabletEvent::ToolRemoved => Event::TabletToolRemoved,
            TabletEvent::Capability(capability) => Event::TabletCapability { capability },
            TabletEvent::Type(kind) => Event::TabletType { kind },
            TabletEvent::Ready => Event::TabletReady,
            TabletEvent::In { surface, .. } => Event::TabletIn {
                toplevel: surface == Surface::Toplevel,
            },
            TabletEvent::Out => Event::TabletOut,
            TabletEvent::Down(_) => Event::TabletDown,
            TabletEvent::Up => Event::TabletUp,
            TabletEvent::Motion { x, y } => Event::TabletMotion { x, y },
            TabletEvent::Pressure(value) => Event::TabletPressure { value },
            TabletEvent::Distance(value) => Event::TabletDistance { value },
            TabletEvent::Tilt { x, y } => Event::TabletTilt { x, y },
            TabletEvent::Rotation(degrees) => Event::TabletRotation { degrees },
            TabletEvent::Slider(value) => Event::TabletSlider { value },
            TabletEvent::Wheel { degrees, clicks } => Event::TabletWheel { degrees, clicks },
            TabletEvent::Button { code, down, .. } => Event::TabletButton { code, down },
            TabletEvent::Frame(time) => Event::TabletFrame { time },
        },
        _ => return None,
    })
}

fn axis_name(axis: Axis) -> Option<&'static str> {
    match axis {
        Axis::VerticalScroll => Some("vertical"),
        Axis::HorizontalScroll => Some("horizontal"),
        _ => None,
    }
}

fn column(x: f64) -> usize {
    ((x / 8.0) as usize).min(TEXT.len())
}
