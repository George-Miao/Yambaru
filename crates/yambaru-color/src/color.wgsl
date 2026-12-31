// Full-range ST 2084, BT.2100 table 4. Peak 10000 cd/m² is 100 working units.
const COLOR_M1 = 2610.0 / 16384.0;
const COLOR_M2 = 2523.0 / 32.0;
const COLOR_C1 = 3424.0 / 4096.0;
const COLOR_C2 = 2413.0 / 128.0;
const COLOR_C3 = 2392.0 / 128.0;

fn color_from_pq(code: vec3f) -> vec3f {
    let p = pow(code, vec3f(1.0 / COLOR_M2));
    let light = max(p - COLOR_C1, vec3f(0.0)) / (COLOR_C2 - COLOR_C3 * p);
    return 100.0 * pow(light, vec3f(1.0 / COLOR_M1));
}

fn color_pq(rgb: vec3f) -> vec3f {
    let p = pow(rgb * 0.01, vec3f(COLOR_M1));
    return pow((COLOR_C1 + COLOR_C2 * p) / (1.0 + COLOR_C3 * p), vec3f(COLOR_M2));
}

// D65 primary transforms, with the contribution of each source primary in a column.
const COLOR_TO_2020 = mat3x3f(
    vec3f(0.62740390, 0.06909729, 0.01639144),
    vec3f(0.32928304, 0.91954040, 0.08801331),
    vec3f(0.04331307, 0.01136232, 0.89559525),
);
const COLOR_TO_709 = mat3x3f(
    vec3f(1.66049100, -0.12455047, -0.01815076),
    vec3f(-0.58764114, 1.13289990, -0.10057890),
    vec3f(-0.07284986, -0.00834942, 1.11872966),
);

fn color_from_srgb(code: vec3f) -> vec3f {
    let bright = pow((code + 0.055) / 1.055, vec3f(2.4));
    return select(bright, code / 12.92, code <= vec3f(0.04045));
}

fn color_srgb(rgb: vec3f) -> vec3f {
    let bright = 1.055 * pow(rgb, vec3f(1.0 / 2.4)) - 0.055;
    return select(bright, 12.92 * rgb, rgb <= vec3f(0.0031308));
}

fn color_decode(pixel: vec4f, selector: u32, white: f32) -> vec4f {
    if !(pixel.a > 0.0 && pixel.a <= 1.0) {
        return vec4f(0.0);
    }
    let alpha = selector & 3u;
    var code = pixel.rgb;
    if alpha == 0u {
        // An invalid premultiplied UNORM sample can otherwise escape the EOTF domain.
        code = min(code / pixel.a, vec3f(1.0));
    }
    var linear: vec3f;
    if (selector & 4u) != 0u {
        linear = color_from_pq(code);
    } else {
        linear = (COLOR_TO_2020 * color_from_srgb(code)) * (white * 0.01);
    }
    // Optical premultiplication survives the linear primary transform.
    if alpha != 1u {
        linear *= pixel.a;
    }
    return vec4f(linear, pixel.a);
}

// Reduce chroma along the line to equal-luminance neutral. The first face of
// the destination RGB cube hit by that line bounds all three channels.
fn color_gamut(rgb: vec3f, gray: f32, peak: f32) -> vec3f {
    let low = min(rgb.r, min(rgb.g, rgb.b));
    let high = max(rgb.r, max(rgb.g, rgb.b));
    if low >= 0.0 && high <= peak {
        // Subtracting and adding a bright gray can erase near-black PQ channels.
        return rgb;
    }
    var chroma = 1.0;
    if low < 0.0 {
        chroma = gray / (gray - low);
    }
    if high > peak {
        chroma = min(chroma, (peak - gray) / (high - gray));
    }
    // Bound roundoff after compression, never the working image.
    return clamp(vec3f(gray) + chroma * (rgb - gray), vec3f(0.0), vec3f(peak));
}

fn color_map(rgb: vec3f, kind: u32, peak: f32) -> vec3f {
    let y = dot(rgb, vec3f(0.2627, 0.6780, 0.0593));
    if y <= 0.0 {
        return vec3f(0.0);
    }
    // HDR's knee depends only on display peak, never on SDR white or scene content.
    var knee = 0.99 * peak;
    if kind == 1u {
        knee = 0.9 * peak;
    } else if kind == 2u {
        knee = peak / 1.1;
    }
    var gray = y;
    var mapped = rgb;
    if y > knee {
        // Unit slope at the knee, asymptotic to peak. Scale before changing gamut.
        let span = peak - knee;
        let excess = y - knee;
        gray = knee + span * (excess / (span + excess));
        mapped *= gray / y;
    }
    if kind != 1u {
        mapped = COLOR_TO_709 * mapped;
    }
    return color_gamut(mapped, gray, peak);
}

// 4x4 Bayer threshold centered in each bin. Use one offset for all channels
// to keep neutrals neutral. Only the last rounding step sees this threshold.
fn color_rank(pixel: vec2u, seed: u32) -> u32 {
    let y = pixel.y + (seed >> 2u);
    let x = (pixel.x + seed) ^ y;
    return ((x & 1u) << 3u) | ((y & 1u) << 2u) | (x & 2u) | ((y & 2u) >> 1u);
}

fn color_threshold(pixel: vec2u, seed: u32) -> f32 {
    return (f32(color_rank(pixel, seed)) + 0.5) / 16.0;
}

// Destination light is absolute for PQ and relative to peak for SDR.
fn color_light(rgb: vec3f, kind: u32, peak: f32, gains: vec3f) -> vec3f {
    let limit = peak * 0.01;
    // Attenuate destination light, never the scene or the encoded signal.
    let mapped = color_map(rgb, kind, limit) * gains;
    if kind == 1u {
        return mapped;
    }
    return mapped / limit;
}

fn color_dither(encoded: vec3f, codes: f32, pixel: vec2u, seed: u32) -> vec4f {
    let quantized = floor(encoded * codes + color_threshold(pixel, seed));
    return vec4f(quantized / codes, 1.0);
}

fn color_resolve(rgb: vec3f, kind: u32, peak: f32, pixel: vec2u, seed: u32, gains: vec3f) -> vec4f {
    let light = color_light(rgb, kind, peak, gains);
    if kind == 1u {
        return color_dither(color_pq(light), 1023.0, pixel, seed);
    }
    return color_dither(color_srgb(light), 255.0, pixel, seed);
}
