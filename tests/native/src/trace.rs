use std::io::{self, Write};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::Serialize;

use crate::Mode;
use crate::gesture::Gesture;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum Client {
    A,
    B,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event<'a> {
    Commit {
        serial: u32,
        maximized: bool,
        fullscreen: bool,
        width: i32,
        height: i32,
        id: u64,
    },
    Frame {
        id: u64,
    },
    Ready,
    Mode {
        mode: Mode,
    },
    Synced,
    InputMethodManager {
        available: bool,
    },
    Keymap,
    EnterKey {
        key: u32,
    },
    RepeatInfo {
        rate: i32,
        delay: i32,
    },
    Modifiers {
        serial: u32,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    PointerVersion {
        version: u32,
    },
    AxisRelativeDirection {
        axis: &'static str,
        direction: &'static str,
    },
    AxisSource {
        source: &'static str,
    },
    AxisValue120 {
        axis: &'static str,
        value120: i32,
    },
    Axis {
        axis: &'static str,
        time: u32,
        value: f64,
    },
    AxisStop {
        axis: &'static str,
        time: u32,
    },
    AxisFrame,
    TouchCapability {
        present: bool,
    },
    TouchDown {
        serial: u32,
        time: u32,
        toplevel: bool,
        id: i32,
        x: f64,
        y: f64,
    },
    TouchMotion {
        time: u32,
        id: i32,
        x: f64,
        y: f64,
    },
    TouchUp {
        serial: u32,
        time: u32,
        id: i32,
    },
    TouchFrame,
    TouchCancel,
    TabletAdded,
    TabletDeviceReady,
    TabletRemoved,
    TabletToolAdded,
    TabletToolRemoved,
    TabletCapability {
        capability: u32,
    },
    TabletType {
        kind: u32,
    },
    TabletReady,
    TabletIn {
        toplevel: bool,
    },
    TabletOut,
    TabletDown,
    TabletUp,
    TabletMotion {
        x: f64,
        y: f64,
    },
    TabletPressure {
        value: u32,
    },
    TabletDistance {
        value: u32,
    },
    TabletTilt {
        x: f64,
        y: f64,
    },
    TabletRotation {
        degrees: f64,
    },
    TabletSlider {
        value: i32,
    },
    TabletWheel {
        degrees: f64,
        clicks: i32,
    },
    TabletButton {
        code: u32,
        down: bool,
    },
    TabletFrame {
        time: u32,
    },
    KeyboardEnter,
    KeyboardLeave,
    Key {
        key: u32,
        pressed: bool,
        serial: u32,
        time: u32,
    },
    PointerEnter {
        x: f64,
        y: f64,
    },
    PointerLeave,
    Gesture(Gesture),
    Button {
        button: u32,
        pressed: bool,
        serial: u32,
        time: u32,
    },
    Motion {
        x: f64,
        y: f64,
    },
    Relative {
        time_us: u64,
        dx: f64,
        dy: f64,
        raw_dx: f64,
        raw_dy: f64,
    },
    Selection {
        start: usize,
        end: usize,
        text: &'a str,
    },
    Move {
        serial: u32,
    },
    Drag {
        serial: u32,
    },
    DragEnter {
        x: f64,
        y: f64,
    },
    DragMotion {
        x: f64,
        y: f64,
        time: u32,
    },
    DragLeave,
    Accepted,
    Drop,
    DropPerformed,
    Sent,
    Payload {
        uri: &'a str,
    },
    Finished,
    Cancelled,
}

#[derive(Serialize)]
struct Record<'a> {
    seq: u32,
    client: Option<Client>,

    #[serde(flatten)]
    event: Event<'a>,
}

// One observation order across both connections, not a claim about input
// timestamps.
#[derive(Default)]
pub struct Trace {
    seq: u32,
}

impl Trace {
    pub fn emit(&mut self, client: impl Into<Option<Client>>, event: Event<'_>) -> io::Result<()> {
        if self.seq == 65_536 {
            return Err(io::Error::other("native client trace capacity exceeded"));
        }
        self.seq += 1;
        let record = Record {
            seq: self.seq,
            client: client.into(),
            event,
        };
        let mut out = io::stdout().lock();
        // This process is the sole writer to the driver's pipe. Each record
        // is shorter than PIPE_BUF, so wait once, then write the entire line.
        let mut fd = [PollFd::new(&out, PollFlags::OUT)];
        let timeout = Timespec {
            tv_sec: 5,
            tv_nsec: 0,
        };
        if poll(&mut fd, Some(&timeout))? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "blocked trace consumer",
            ));
        }
        serde_json::to_writer(&mut out, &record)?;
        out.write_all(b"\n")?;
        out.flush()
    }
}
