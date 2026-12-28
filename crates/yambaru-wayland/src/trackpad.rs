use std::error::Error;
use std::fmt;

// libinput 1.32's MOTION_TIMEOUT includes the last sample at exactly one
// second.
const MOTION_TIMEOUT_US: u64 = 1_000_000;

/// Acceleration history for one connected pad. Drop it on removal, even if the
/// next device has the same identifier. On resume call [`Self::reset`].
#[derive(Debug)]
pub struct Trackpad {
    dpi: f64,
    speed_factor: f64,
    previous_us: Option<u64>,
}

/// A rejected trackpad setting. The existing settings and history are
/// unchanged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackpadError {
    Resolution(f64),
    Speed(f64),
}

impl fmt::Display for TrackpadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolution(r) => write!(f, "invalid trackpad X resolution: {r} counts/mm"),
            Self::Speed(s) => write!(f, "trackpad speed {s} is outside [-1, 1]"),
        }
    }
}

impl Error for TrackpadError {}

impl Trackpad {
    /// Start at speed 0.1. Both axes use the pad's X resolution in counts/mm.
    /// Rejects resolutions that cannot give a finite positive DPI and pixel
    /// scale.
    pub fn new(resolution: f64) -> Result<Self, TrackpadError> {
        Ok(Self {
            dpi: dpi(resolution)?,
            speed_factor: speed_factor(0.1),
            previous_us: None,
        })
    }

    /// Set libinput's speed adjustment without changing the physical velocity
    /// estimate. Rejects values outside the inclusive range -1 to 1.
    pub fn set_speed(&mut self, speed: f64) -> Result<(), TrackpadError> {
        if !(-1.0..=1.0).contains(&speed) {
            return Err(TrackpadError::Speed(speed));
        }
        self.speed_factor = speed_factor(speed);
        Ok(())
    }

    /// Replace the X resolution in counts/mm and restart at rest. The same
    /// resolution constraints as [`Self::new`] apply.
    pub fn recalibrate(&mut self, resolution: f64) -> Result<(), TrackpadError> {
        self.dpi = dpi(resolution)?;
        self.reset();
        Ok(())
    }

    /// Forget motion across a suspend/resume without changing calibration or
    /// speed.
    pub fn reset(&mut self) {
        self.previous_us = None;
    }

    /// Convert one unaccelerated libinput delta (raw X-resolution counts on
    /// both axes) to fractional pointer pixels, before clipping or coalescing.
    /// The first event, a gap longer than one second or a non-increasing
    /// timestamp uses rest gain and starts a new interval at `time_us`.
    pub fn motion(&mut self, time_us: u64, dx: f64, dy: f64) -> (f64, f64) {
        let elapsed = self
            .previous_us
            .replace(time_us)
            .map(|t| time_us.saturating_sub(t));
        let ips = match elapsed {
            Some(us @ 1..=MOTION_TIMEOUT_US) => dx.hypot(dy) * 1_000_000.0 / us as f64 / self.dpi,
            _ => 0.0,
        };

        // The profile's 96 / DEFAULT_MOUSE_DPI and libinput's normalization
        // DEFAULT_MOUSE_DPI / device_dpi cancel down to 96 / device_dpi.
        let scale = gain(ips) * self.speed_factor * 96.0 / self.dpi;
        (dx * scale, dy * scale)
    }
}

fn dpi(resolution: f64) -> Result<f64, TrackpadError> {
    let dpi = resolution * 25.4;
    if dpi > 0.0 && dpi.is_finite() && (96.0 / dpi).is_finite() {
        Ok(dpi)
    } else {
        Err(TrackpadError::Resolution(resolution))
    }
}

// libinput 1.32.0, src/filter-touchpad.c.
fn speed_factor(speed: f64) -> f64 {
    (speed + 1.0).powf(2.38) * 0.95 + 0.05
}

// MacBookPro18,3 HIDAccelCurves at index 0.6875, from George-Miao/nix-config's
// unit/sys/niri/macbook-touchpad.patch. Coefficients are 16.16 fixed point.
fn gain(inches_per_second: f64) -> f64 {
    const LINEAR: f64 = 62915.0 / 65536.0;
    const P: f64 = 54395.0 / 65536.0;
    const C: f64 = 7864.0 / 65536.0;
    const QUADRATIC: f64 = P * P;
    const CUBIC: f64 = C * C * C;
    const T: f64 = 465306.0 / 65536.0;
    const R: f64 = 18.0;

    // IOHID's 67 Hz scale at the Mac's measured 123.4 reports per second.
    let x = inches_per_second * (67.0 / 123.4);
    if x <= T {
        // Cancel x in f(x)/x so the gain is finite even at rest.
        return LINEAR + x * (QUADRATIC + x * CUBIC);
    }

    // Continue along the tangent at T, then a tangent square root at R.
    const Y: f64 = T * (LINEAR + T * (QUADRATIC + T * CUBIC));
    const SLOPE: f64 = LINEAR + T * (2.0 * QUADRATIC + 3.0 * T * CUBIC);
    if x <= R {
        return (Y + SLOPE * (x - T)) / x;
    }
    const YR: f64 = Y + SLOPE * (R - T);
    (YR * (YR + 2.0 * SLOPE * (x - R))).sqrt() / x
}
