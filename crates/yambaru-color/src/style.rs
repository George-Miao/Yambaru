//! Window appearance shared by software projection and Vulkan composition.

/// Distances are logical pixels. Opacity, dim amounts and alpha are fractions
/// of 255. Zero disables each effect; opacity zero hides the entire group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Style {
    pub radius: u8,
    pub ring: u8,
    pub shadow: u8,
    pub opacity: u8,
    pub inactive_dim: u8,
    pub preview_dim: u8,
    pub backdrop_dim: u8,
    pub shadow_alpha: u8,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            radius: 12,
            ring: 2,
            shadow: 12,
            opacity: 255,
            inactive_dim: 36,
            preview_dim: 64,
            backdrop_dim: 0,
            shadow_alpha: 96,
        }
    }
}

impl Style {
    /// Applies to linear content RGB only. Never fade alpha or dim the ring.
    pub fn gain(self, role: Role) -> f32 {
        let dim = match role {
            Role::Inactive => self.inactive_dim,
            Role::Preview => self.preview_dim,
            Role::Active | Role::Urgent => 0,
        };
        f32::from(255 - dim) / 255.
    }
}

/// Visual emphasis, independent of permission to interact with a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Active,
    Inactive,
    Urgent,
    Preview,
}

impl Role {
    /// Opaque sRGB ring color.
    pub const fn rgb(self) -> [u8; 3] {
        match self {
            Self::Active => [0x80, 0xb5, 0xff],
            Self::Inactive => [0x61, 0x71, 0x86],
            Self::Urgent => [0xff, 0xb6, 0x42],
            Self::Preview => [0xbf, 0x9b, 0xff],
        }
    }

    /// Ring color in working BT.2020. White is the destination's SDR diffuse
    /// white in cd/m², not the peak of an HDR display.
    pub fn linear(self, white: u16) -> [f32; 3] {
        let [r, g, b] = self.rgb().map(|byte| {
            // All palette entries lie above the linear segment of IEC sRGB.
            ((f32::from(byte) / 255. + 0.055) / 1.055).powf(2.4)
        });
        [
            0.6274039 * r + 0.32928303 * g + 0.04331307 * b,
            0.06909729 * r + 0.9195404 * g + 0.01136232 * b,
            0.01639144 * r + 0.08801331 * g + 0.89559525 * b,
        ]
        .map(|v| v * (f32::from(white) / 100.))
    }
}

#[cfg(test)]
mod tests {
    use super::{Role, Style};

    #[test]
    fn ring_keeps_its_chromaticity_in_extended_light() {
        // Recover linear BT.709 intensities from an HDR display's ring.
        let [r, g, b] = Role::Urgent.linear(400);
        let original = [
            1.660491 * r - 0.5876411 * g - 0.07284986 * b,
            -0.12455047 * r + 1.1328999 * g - 0.00834942 * b,
            -0.01815076 * r - 0.1005789 * g + 1.1187297 * b,
        ];
        for (actual, expected) in original.into_iter().zip([4., 1.871136, 0.21792]) {
            assert!((actual - expected).abs() < 0.00001);
        }
    }

    #[test]
    fn dimming_is_independent_of_transparency_and_focus_alerts() {
        let style = Style {
            inactive_dim: 255,
            preview_dim: 51,
            opacity: 128,
            backdrop_dim: 255,
            ..Style::default()
        };
        assert_eq!(style.gain(Role::Inactive), 0.);
        assert_eq!(style.gain(Role::Preview), 0.8);
        assert_eq!(style.gain(Role::Active), 1.);
        assert_eq!(style.gain(Role::Urgent), 1.);
    }
}
