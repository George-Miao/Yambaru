use std::fmt;

use crate::Temperature;

/// Destination selector passed to `color_resolve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Kind {
    Sdr     = 0,
    Hdr10   = 1,
    Capture = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidTarget {
    White(u16),
    Peak(u16),
    Headroom { white: u16, peak: u16 },
}

impl fmt::Display for InvalidTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::White(white) => {
                write!(f, "SDR white of {white} cd/m² is outside the target range")
            }
            Self::Peak(peak) => write!(f, "HDR peak of {peak} cd/m² is outside 1..=10000"),
            Self::Headroom { white, peak } => {
                write!(f, "SDR white of {white} cd/m² exceeds 90% of {peak} cd/m²")
            }
        }
    }
}

impl std::error::Error for InvalidTarget {}

/// An immutable transform for one destination. Luminance settings are in cd/m².
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    kind: Kind,
    white: u16,
    temperature: Temperature,

    // Keep 10% capture headroom exact, including in cache keys.
    peak_tenths: u32,
}

impl Target {
    pub const CAPTURE: Self = Self {
        kind: Kind::Capture,
        white: 203,
        temperature: Temperature::NEUTRAL,
        peak_tenths: 2233,
    };
    pub const SDR: Self = Self {
        kind: Kind::Sdr,
        white: 203,
        temperature: Temperature::NEUTRAL,
        peak_tenths: 2030,
    };

    /// An sRGB display with white in 1..=10000.
    pub fn sdr(white: u16) -> Result<Self, InvalidTarget> {
        Self::new(Kind::Sdr, white, 10 * u32::from(white))
    }

    /// A full-range BT.2020 PQ display. Peak must be in 1..=10000 and SDR
    /// white must be positive and no higher than the fixed 90% knee.
    pub fn hdr10(white: u16, peak: u16) -> Result<Self, InvalidTarget> {
        if !(1..=10_000).contains(&peak) {
            return Err(InvalidTarget::Peak(peak));
        }
        let target = Self::new(Kind::Hdr10, white, 10 * u32::from(peak))?;
        if 10 * u32::from(white) > 9 * u32::from(peak) {
            return Err(InvalidTarget::Headroom { white, peak });
        }
        Ok(target)
    }

    /// An independent sRGB capture with 10% highlight headroom. White must
    /// be in 1..=9090 to keep the ceiling within 10000 cd/m².
    pub fn capture(white: u16) -> Result<Self, InvalidTarget> {
        Self::new(Kind::Capture, white, 11 * u32::from(white))
    }

    fn new(kind: Kind, white: u16, peak_tenths: u32) -> Result<Self, InvalidTarget> {
        if !(1..=10_000).contains(&white) || peak_tenths > 100_000 {
            return Err(InvalidTarget::White(white));
        }
        Ok(Self {
            kind,
            white,
            temperature: Temperature::NEUTRAL,
            peak_tenths,
        })
    }

    /// Changes only the display white point. Capture targets stay neutral.
    pub const fn with_temperature(self, temperature: Temperature) -> Self {
        match self.kind {
            Kind::Capture => self,
            Kind::Sdr | Kind::Hdr10 => Self {
                temperature,
                ..self
            },
        }
    }

    pub const fn temperature(self) -> Temperature {
        self.temperature
    }

    /// Linear destination RGB multipliers applied after gamut and tone mapping.
    pub fn gains(self) -> [f32; 3] {
        self.temperature.gains(self.kind)
    }

    pub const fn kind(self) -> Kind {
        self.kind
    }

    /// Diffuse white for relative input, never used to decode PQ.
    pub const fn white(self) -> u16 {
        self.white
    }

    /// Destination ceiling including any reserved highlight headroom.
    pub const fn peak(self) -> f32 {
        self.peak_tenths as f32 / 10.0
    }
}
