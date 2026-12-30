//! Apply display gains to the final sRGB Pixman scanout, never to the scene.

use yambaru_color::{Kind, Temperature};

pub(super) struct Filter {
    rgb: [[u8; 256]; 3],
}

impl Filter {
    pub(super) fn new(temperature: Temperature) -> Option<Box<Self>> {
        if temperature == Temperature::default() {
            return None;
        }

        let gains = temperature.gains(Kind::Sdr).map(f64::from);
        let mut filter = Box::new(Self { rgb: [[0; 256]; 3] });
        for code in 0..=255 {
            let v = code as f64 / 255.;
            let light = if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            };
            for (table, gain) in filter.rgb.iter_mut().zip(gains) {
                let v = light * gain;
                let encoded = if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                table[code] = (encoded * 255.).round() as u8;
            }
        }
        Some(filter)
    }

    pub(super) fn apply(&self, bytes: &mut [u8], width: usize, stride: usize) {
        let [red, green, blue] = &self.rgb;
        for row in bytes.chunks_exact_mut(stride) {
            // XR24 stores B, G, R, X in increasing byte order.
            for [b, g, r, _] in row[..width * 4].as_chunks_mut::<4>().0 {
                *b = blue[*b as usize];
                *g = green[*g as usize];
                *r = red[*r as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use yambaru_color::{Kind, Temperature};

    use super::Filter;

    #[test]
    fn neutral_skips_scanout_processing() {
        assert!(Filter::new(Temperature::new(6500).unwrap()).is_none());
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
            Filter::new(temperature)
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
