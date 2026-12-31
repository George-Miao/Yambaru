//! Filter only the final Pixman copy of the SDR display. The retained canvas,
//! screenshots and shared frames stay in the original sRGB space.

use yambaru_color::{Calibration, Kind, Temperature};

pub(super) enum Filter {
    Tint(Box<[[u8; 256]; 3]>),
    Profile {
        light: Box<[[f32; 256]; 3]>,
        profile: Calibration,
    },
}

impl Filter {
    pub(super) fn new(temperature: Temperature, profile: Option<&Calibration>) -> Option<Self> {
        if profile.is_none() && temperature == Temperature::default() {
            return None;
        }
        let gains = temperature.gains(Kind::Sdr).map(f64::from);
        let light: [f64; 256] = std::array::from_fn(|code| {
            let v = code as f64 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        if let Some(profile) = profile {
            // Decode and warm once per input code. The display matrix can mix
            // channels, so its inverse TRCs must follow the per-pixel product.
            return Some(Self::Profile {
                light: Box::new(gains.map(|gain| light.map(|v| (v * gain) as f32))),
                profile: profile.clone(),
            });
        }
        let rgb = gains.map(|gain| {
            light.map(|value| {
                let v = value * gain;
                let encoded = if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                (encoded * 255.).round() as u8
            })
        });
        Some(Self::Tint(Box::new(rgb)))
    }

    pub(super) fn apply(&self, bytes: &mut [u8], width: usize, stride: usize) {
        // XR24 stores B, G, R, X in increasing byte order.
        let rows = bytes
            .chunks_exact_mut(stride)
            .map(|row| row[..width * 4].as_chunks_mut::<4>().0);
        match self {
            Self::Tint(rgb) => {
                let [red, green, blue] = rgb.as_ref();
                for [b, g, r, _] in rows.flatten() {
                    *b = blue[*b as usize];
                    *g = green[*g as usize];
                    *r = red[*r as usize];
                }
            }
            Self::Profile { light, profile } => {
                let [red, green, blue] = light.as_ref();
                for [b, g, r, _] in rows.flatten() {
                    [*r, *g, *b] =
                        profile.encode([red[*r as usize], green[*g as usize], blue[*b as usize]]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use yambaru_color::{Calibration, Kind, Temperature};

    use super::Filter;

    #[test]
    fn neutral_skips_scanout_processing() {
        assert!(Filter::new(Temperature::new(6500).unwrap(), None).is_none());
    }

    #[test]
    fn monitor_primaries_mix_after_linear_gains_and_before_inverse_trcs() {
        // The monitor's green primary is 25% red. Reproducing an sRGB patch
        // needs 4/3 as much green and a matching subtraction from red.
        let matrix = yambaru_color_tests::SRGB_D50.map(|[r, g, b]| [r, 0.25 * r + 0.75 * g, b]);
        let bytes = yambaru_color_tests::matrix_profile(matrix, [1., 2., 1.5]);
        let profile = Calibration::from_icc(&bytes).unwrap();
        for kelvin in [6500, 3000] {
            let temperature = Temperature::new(kelvin).unwrap();
            let filter = Filter::new(temperature, Some(&profile)).unwrap();
            let mut pixels = [
                [72, 124, 188, 11],
                [9, 8, 7, 6],
                [255, 255, 0, 5],
                [4, 3, 2, 1],
            ];
            let original = pixels;
            filter.apply(pixels.as_flattened_mut(), 1, 8);
            let [r, g, b] = temperature.gains(Kind::Sdr).map(f64::from);
            let linear = |code: f64| ((code / 255. + 0.055) / 1.055).powf(2.4);
            for index in [0, 2] {
                let [blue, green, red, x] = original[index];
                let display_green = linear(green.into()) * g / 0.75;
                let expected = [
                    (linear(blue.into()) * b).powf(2. / 3.),
                    display_green.sqrt(),
                    linear(red.into()) * r - 0.25 * display_green,
                ]
                .map(|c| (c.clamp(0., 1.) * 255.).round() as u8);
                let pixel = pixels[index];
                assert_eq!(pixel[3], x);
                assert!(
                    pixel[..3]
                        .iter()
                        .zip(expected)
                        .all(|(&got, want)| got.abs_diff(want) <= 1),
                    "{kelvin} K: {pixel:?} vs {expected:?}"
                );
            }
            assert_eq!(pixels[1], original[1]);
            assert_eq!(pixels[3], original[3]);
        }
    }

    // Quantize by comparing linear light with decoded half-code boundaries,
    // independently of the filter's encoding curve and rounding.
    fn expected(code: u8, gain: f32) -> u8 {
        let decode = |x: f64| {
            if x <= 255. * 0.04045 {
                x / (255. * 12.92)
            } else {
                ((x + 255. * 0.055) / (255. * 1.055)).powf(2.4)
            }
        };
        let light = decode(f64::from(code)) * f64::from(gain);
        (0..255)
            .take_while(|&i| decode(f64::from(i) + 0.5) <= light)
            .count() as u8
    }

    #[test]
    fn xr24_scales_linear_rgb_without_touching_x_or_padding() {
        let pixels = [
            [219, 103, 41, 17],
            [8, 11, 6, 83],
            [191, 173, 157, 139],
            [71, 147, 253, 37],
            [255, 0, 10, 92],
            [101, 123, 145, 167],
        ];
        for kelvin in [2000, 10000] {
            let temperature = Temperature::new(kelvin).unwrap();
            let [red, green, blue] = temperature.gains(Kind::Sdr);
            let mut actual = pixels;
            Filter::new(temperature, None)
                .unwrap()
                .apply(actual.as_flattened_mut(), 2, 12);

            let mut want = pixels;
            for i in [0, 1, 3, 4] {
                let [b, g, r, x] = pixels[i];
                want[i] = [expected(b, blue), expected(g, green), expected(r, red), x];
            }
            assert_eq!(actual, want, "{kelvin} K");
        }
    }
}
