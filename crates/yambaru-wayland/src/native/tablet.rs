use std::ffi::OsStr;

use input::event::pointer::ButtonState;
use input::event::tablet_tool::{
    ProximityState, TabletToolEvent, TabletToolEventTrait, TabletToolType, TipState,
};
use input::{Device, DeviceCapability};

use super::Config;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabletTarget {
    Output(String),
    ActiveOutput,
    FocusedWindow,
}

/// A missing target allows only the single-display default. A named output
/// remains explicit even when unavailable.
#[derive(Clone, Copy)]
pub struct TabletInfo<'a> {
    pub name: &'a str,
    pub target: Option<&'a TabletTarget>,
}

/// Identity is local to one connection and tool kind, never a hardware ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tool {
    Pen,
    Eraser,
    Brush,
    Pencil,
    Airbrush,
    Mouse,
    Lens,
}

impl Tool {
    fn decode(kind: TabletToolType) -> Option<Self> {
        Some(match kind {
            TabletToolType::Pen => Self::Pen,
            TabletToolType::Eraser => Self::Eraser,
            TabletToolType::Brush => Self::Brush,
            TabletToolType::Pencil => Self::Pencil,
            TabletToolType::Airbrush => Self::Airbrush,
            TabletToolType::Mouse => Self::Mouse,
            TabletToolType::Lens => Self::Lens,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tip {
    In,
    Motion,
    Down,
    Up,
    Button { code: u32, down: bool },
    Out,
    Cancel,
}

/// Normalized physical position before the output transform. Each supported
/// axis carries its current value, even on tip and button edges. Wheel is the
/// delta for this report only. Out and Cancel carry no usable axes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tablet {
    pub tool: Tool,
    pub phase: Tip,
    pub position: (f64, f64),
    pub time: u32,
    pub pressure: Option<f64>,
    pub distance: Option<f64>,
    pub tilt: Option<(f64, f64)>,
    pub rotation: Option<f64>,
    pub slider: Option<f64>,
    pub wheel: Option<(f64, i32)>,
}

impl Tablet {
    pub(super) fn decode(event: TabletToolEvent) -> Option<Self> {
        let device = event.tool();
        let tool = Tool::decode(device.tool_type()?)?;
        let time = event.time();
        let phase = match &event {
            TabletToolEvent::Proximity(e) => match e.proximity_state() {
                ProximityState::In => Tip::In,
                // Libinput leaves all axes undefined on proximity-out.
                ProximityState::Out => return Some(Self::terminal(tool, time, Tip::Out)),
            },
            TabletToolEvent::Axis(_) => Tip::Motion,
            TabletToolEvent::Tip(e) => match e.tip_state() {
                TipState::Down => Tip::Down,
                TipState::Up => Tip::Up,
            },
            TabletToolEvent::Button(e) => Tip::Button {
                code: e.button(),
                down: e.button_state() == ButtonState::Pressed,
            },
            _ => return None,
        };
        let wheel = if !device.has_wheel() {
            None
        } else if event.wheel_has_changed() {
            // input 0.10 widens libinput's signed integer click count.
            Some((event.wheel_delta(), event.wheel_delta_discrete() as i32))
        } else {
            Some((0.0, 0))
        };
        let sample = Self {
            tool,
            phase,
            position: (event.x_transformed(1), event.y_transformed(1)),
            time,
            pressure: device.has_pressure().then(|| event.pressure()),
            distance: device.has_distance().then(|| event.distance()),
            tilt: device.has_tilt().then(|| (event.tilt_x(), event.tilt_y())),
            rotation: device.has_rotation().then(|| event.rotation()),
            slider: device.has_slider().then(|| event.slider_position()),
            wheel,
        };
        Some(sample.checked())
    }

    fn checked(mut self) -> Self {
        // Libinput can legitimately see a tool beyond the advertised
        // active area. Preserve physical proximity for finite coordinates;
        // the session withholds those reports instead of clamping them.
        let (x, y) = self.position;
        if !x.is_finite()
            || !y.is_finite()
            || !self.pressure.is_none_or(f64::is_finite)
            || !self.distance.is_none_or(f64::is_finite)
            || !self.slider.is_none_or(f64::is_finite)
            || !self.rotation.is_none_or(f64::is_finite)
            || self
                .tilt
                .is_some_and(|(x, y)| !x.is_finite() || !y.is_finite())
            || self.wheel.is_some_and(|(degrees, _)| !degrees.is_finite())
        {
            return self.cancel();
        }
        self.pressure = self.pressure.map(|p| p.clamp(0.0, 1.0));
        self.distance = self.distance.map(|d| d.clamp(0.0, 1.0));
        self.slider = self.slider.map(|s| s.clamp(-1.0, 1.0));
        self
    }

    pub(super) fn cancel(self) -> Self {
        Self::terminal(self.tool, self.time, Tip::Cancel)
    }

    fn terminal(tool: Tool, time: u32, phase: Tip) -> Self {
        Self {
            tool,
            phase,
            position: (0.0, 0.0),
            time,
            pressure: None,
            distance: None,
            tilt: None,
            rotation: None,
            slider: None,
            wheel: None,
        }
    }
}

pub(super) struct Digitizer {
    path: Option<String>,
    name: String,
    hardware: Option<TabletTarget>,
}

impl Digitizer {
    pub(super) fn probe(device: &Device) -> Option<Self> {
        if !device.has_capability(DeviceCapability::TabletTool) {
            return None;
        }
        // SAFETY: The device belongs to this input's udev context.
        let udev = unsafe { device.udev_device() };
        Some(Self {
            path: udev
                .as_ref()
                .and_then(|dev| dev.property_value("ID_PATH"))
                .and_then(OsStr::to_str)
                .map(str::to_owned),
            name: device.name().into_owned(),
            hardware: device
                .output_name()
                .map(|name| TabletTarget::Output(name.into_owned())),
        })
    }

    pub(super) fn info<'a>(&'a self, config: &'a Config) -> TabletInfo<'a> {
        let target = self
            .path
            .as_ref()
            .and_then(|path| config.tablets.get(path))
            .or_else(|| config.tablets.get(&self.name))
            .or(self.hardware.as_ref());
        TabletInfo {
            name: &self.name,
            target,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::Queue;
    use crate::native::seat::Seat;

    #[test]
    fn inversion_and_tablet_mice_remain_distinct_tool_kinds() {
        assert_eq!(Tool::decode(TabletToolType::Pen), Some(Tool::Pen));
        assert_eq!(Tool::decode(TabletToolType::Eraser), Some(Tool::Eraser));
        assert_eq!(Tool::decode(TabletToolType::Mouse), Some(Tool::Mouse));
        assert_eq!(Tool::decode(TabletToolType::Totem), None);
    }

    #[test]
    fn normalized_limits_keep_real_edges_and_cancel_corrupt_reports() {
        let sample = Tablet {
            tool: Tool::Eraser,
            phase: Tip::Down,
            position: (0.0, 1.0),
            time: 42,
            pressure: Some(1.01),
            distance: Some(-0.1),
            tilt: Some((-12.5, 9.25)),
            rotation: Some(90.0),
            slider: Some(-1.1),
            wheel: Some((-15.0, -1)),
        };
        assert_eq!(
            sample.checked(),
            Tablet {
                pressure: Some(1.0),
                distance: Some(0.0),
                slider: Some(-1.0),
                ..sample
            }
        );
        for position in [(-0.01, 0.5), (0.3, 1.01)] {
            let hover = Tablet {
                phase: Tip::In,
                position,
                ..sample
            }
            .checked();
            assert_eq!(hover.phase, Tip::In);
            assert_eq!(hover.position, position);
        }
        for bad in [
            Tablet {
                position: (0.5, f64::INFINITY),
                ..sample
            },
            Tablet {
                position: (f64::NAN, 0.5),
                ..sample
            },
            Tablet {
                pressure: Some(f64::INFINITY),
                ..sample
            },
            Tablet {
                distance: Some(f64::NAN),
                ..sample
            },
            Tablet {
                tilt: Some((1.0, f64::NEG_INFINITY)),
                ..sample
            },
            Tablet {
                rotation: Some(f64::NAN),
                ..sample
            },
            Tablet {
                slider: Some(f64::NAN),
                ..sample
            },
            Tablet {
                wheel: Some((f64::NAN, 0)),
                ..sample
            },
        ] {
            let cancelled = bad.checked();
            assert_eq!(cancelled.phase, Tip::Cancel);
            assert_eq!(cancelled.tool, Tool::Eraser);
            assert_eq!(cancelled.time, 42);
            assert_eq!(cancelled.pressure, None);
            assert_eq!(cancelled.wheel, None);
        }
    }

    #[test]
    fn exact_path_wins_over_name_on_reload_without_touchscreen_fallback() {
        let mut tablet = Digitizer {
            path: Some("port-1".into()),
            name: "Pen Display".into(),
            hardware: Some(TabletTarget::Output("DP-1".into())),
        };
        let mut config = Config::default();
        config.touchscreens.insert("port-1".into(), "DP-2".into());
        config
            .tablets
            .insert("Pen Display".into(), TabletTarget::ActiveOutput);
        let mut seat = Seat::new(config.clone());
        config
            .tablets
            .insert("port-1".into(), TabletTarget::FocusedWindow);
        seat.reload(config.clone(), Queue::Pending).unwrap();
        assert_eq!(
            tablet.info(&seat.applied).target,
            Some(&TabletTarget::ActiveOutput)
        );
        seat.settle();
        assert_eq!(
            tablet.info(&seat.applied).target,
            Some(&TabletTarget::FocusedWindow)
        );
        let missing = TabletTarget::Output("missing".into());
        config.tablets.insert("port-1".into(), missing.clone());
        seat.reload(config.clone(), Queue::Drained).unwrap();
        assert_eq!(tablet.info(&seat.applied).target, Some(&missing));
        config.tablets.clear();
        seat.reload(config, Queue::Drained).unwrap();
        assert_eq!(
            tablet.info(&seat.applied).target,
            Some(&TabletTarget::Output("DP-1".into()))
        );
        tablet.hardware = None;
        assert_eq!(tablet.info(&seat.applied).target, None);
    }
}
