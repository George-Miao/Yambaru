/// Only these transfer function and D65 primary pairs are supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// IEC 61966-2-1 piecewise transfer with BT.709 primaries.
    Srgb,

    /// Absolute ST 2084 transfer with BT.2020 primaries.
    Bt2020Pq,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Intent {
    Perceptual,
}

/// Wayland alpha representations. Alpha itself is always linear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Alpha {
    /// Premultiplied after transfer encoding (the Wayland default).
    Encoded  = 0,

    /// Premultiplied before transfer encoding.
    Linear   = 1,

    /// Not premultiplied.
    Straight = 2,
}

/// Latched with a buffer. Formats lacking alpha supply a sample alpha of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub encoding: Encoding,
    pub intent: Intent,
    pub alpha: Alpha,
}

impl Color {
    pub const PQ: Self = Self {
        encoding: Encoding::Bt2020Pq,
        ..Self::SRGB
    };
    pub const SRGB: Self = Self {
        encoding: Encoding::Srgb,
        intent: Intent::Perceptual,
        alpha: Alpha::Encoded,
    };

    pub const fn with_alpha(self, alpha: Alpha) -> Self {
        Self { alpha, ..self }
    }

    /// Packed `color_decode` argument. Bits 0-1 select alpha and bit 2 selects
    /// PQ.
    pub const fn selector(self) -> u32 {
        let encoding = match self.encoding {
            Encoding::Srgb => 0,
            Encoding::Bt2020Pq => 4,
        };
        encoding | self.alpha as u32
    }
}

impl Default for Color {
    fn default() -> Self {
        Self::SRGB
    }
}
