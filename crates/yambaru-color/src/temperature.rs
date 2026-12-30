use crate::Kind;

/// Display white point in whole kelvins, relative to D65 at 6500 K.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Temperature(u16);

impl Temperature {
    pub const NEUTRAL: Self = Self(6500);

    /// Returns `None` outside 2000..=10000 K.
    pub const fn new(kelvin: u16) -> Option<Self> {
        match kelvin {
            2000..=10_000 => Some(Self(kelvin)),
            _ => None,
        }
    }

    pub const fn kelvin(self) -> u16 {
        self.0
    }

    /// Linear RGB attenuation in the destination primaries. Neutral displays
    /// and all captures retain unit gain in every channel.
    pub fn gains(self, kind: Kind) -> [f32; 3] {
        if self == Self::NEUTRAL {
            return [1.; 3];
        }

        // XYZ to linear BT.709 or BT.2020 with D65 white.
        let matrix = match kind {
            Kind::Capture => return [1.; 3],
            Kind::Sdr => [
                [3.24096994, -1.53738318, -0.49861076],
                [-0.96924364, 1.87596750, 0.04155506],
                [0.05563008, -0.20397696, 1.05697151],
            ],
            Kind::Hdr10 => [
                [1.71665119, -0.35567078, -0.25336628],
                [-0.66668435, 1.61648124, 0.01576855],
                [0.01763986, -0.04277061, 0.94210312],
            ],
        };

        // A 6500 K blackbody isn't D65. Scale the locus in XYZ so both
        // displays share the same white point and approach D65 continuously.
        const REFERENCE: [f64; 3] = blackbody(Temperature::NEUTRAL);
        let [x, y, z] = blackbody(self);
        let x = x * (0.3127 / REFERENCE[0]);
        let y = y * (0.3290 / REFERENCE[1]);
        let z = z * (0.3583 / REFERENCE[2]);
        let rgb = matrix.map(|[a, b, c]| a * x + b * y + c * z);
        let peak = rgb[0].max(rgb[1]).max(rgb[2]);
        rgb.map(|channel| (channel / peak) as f32)
    }
}

impl Default for Temperature {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

// Krystek's 1985 approximation of the Planckian locus in CIE 1960 UCS.
// Invert u = 4X/D and v = 6Y/D with D = X + 15Y + 3Z. The common scale
// cancels when normalizing the brightest RGB channel.
const fn blackbody(temperature: Temperature) -> [f64; 3] {
    let t = temperature.kelvin() as f64;
    let u = (0.860117757 + t * (1.54118254e-4 + t * 1.28641212e-7))
        / (1. + t * (8.42420235e-4 + t * 7.08145163e-7));
    let v = (0.317398726 + t * (4.22806245e-5 + t * 4.20481691e-8))
        / (1. + t * (-2.89741816e-5 + t * 1.61456053e-7));
    [3. * u, 2. * v, 4. - u - 10. * v]
}

#[cfg(test)]
mod tests {
    use crate::{Kind, Target, Temperature};

    #[test]
    fn invalid_temperatures_are_not_clamped() {
        for kelvin in [0, 1999, 10_001, u16::MAX] {
            assert_eq!(Temperature::new(kelvin), None);
        }
    }

    #[test]
    fn display_gains_change_smoothly_without_amplification() {
        for target in [Target::SDR, Target::hdr10(203, 1000).unwrap()] {
            let gains = |kelvin| {
                target
                    .with_temperature(Temperature::new(kelvin).unwrap())
                    .gains()
            };
            let [r, g, b] = gains(2000);
            assert!(r > g && g > b);
            let [r, g, b] = gains(10_000);
            assert!(r < g && g < b);

            let mut previous = gains(2000);
            for kelvin in 2000..=10_000 {
                let rgb = gains(kelvin);
                assert!(rgb.contains(&1.));
                for (channel, last) in rgb.into_iter().zip(previous) {
                    assert!(channel > 0. && channel <= 1., "{kelvin} K: {rgb:?}");
                    assert!(
                        (channel - last).abs() < 0.001,
                        "{kelvin} K: {previous:?} to {rgb:?}"
                    );
                }
                previous = rgb;
            }
        }
    }

    #[test]
    fn displays_agree_on_white_chromaticity_across_primaries() {
        for kelvin in [3000, 9000] {
            let temperature = Temperature::new(kelvin).unwrap();
            let [r, g, b] = temperature.gains(Kind::Sdr);
            // Express the SDR white in BT.2020 and compare up to luminance.
            let wide = [
                0.6274039 * r + 0.32928303 * g + 0.04331307 * b,
                0.06909729 * r + 0.9195404 * g + 0.01136232 * b,
                0.01639144 * r + 0.08801331 * g + 0.89559525 * b,
            ];
            let peak = wide[0].max(wide[1]).max(wide[2]);
            for (hdr, expected) in temperature.gains(Kind::Hdr10).into_iter().zip(wide) {
                assert!((hdr - expected / peak).abs() < 0.00001);
            }
        }
    }

    #[test]
    fn neutral_restores_the_original_target_and_exact_unit_gains() {
        let neutral = Temperature::new(6500).unwrap();
        assert_eq!(Temperature::default(), neutral);
        for target in [Target::sdr(100).unwrap(), Target::hdr10(203, 1000).unwrap()] {
            let warm = target.with_temperature(Temperature::new(3000).unwrap());
            assert_ne!(warm, target);
            assert_eq!(warm.with_temperature(neutral), target);
            assert_eq!(target.gains(), [1.; 3]);
        }
    }

    #[test]
    fn capture_ignores_even_an_explicit_tint() {
        let warm = Temperature::new(2000).unwrap();
        assert_eq!(warm.gains(Kind::Capture), [1.; 3]);
        for capture in [Target::CAPTURE, Target::capture(100).unwrap()] {
            let requested = capture.with_temperature(warm);
            assert_eq!(requested, capture);
            assert_eq!(requested.temperature(), Temperature::default());
            assert_eq!(requested.gains(), [1.; 3]);
        }
    }
}
