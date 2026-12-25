use std::io;

use serde::Serialize;
use yambaru_harness::ClientEvent;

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
    pub fn new(client: Client) -> Self {
        Self {
            client,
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

fn column(x: f64) -> usize {
    ((x / 8.0) as usize).min(TEXT.len())
}
