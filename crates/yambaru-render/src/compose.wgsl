@group(0) @binding(0) var source: texture_2d<f32>;
@group(1) @binding(0) var display_curves: texture_2d<f32>;
struct Draw {
    destination: vec4<f32>,
    crop: vec4<f32>,
    transform: u32,
    opacity: f32,
    selector: u32,
    white: f32,
    gains: vec3f,
    kind: u32,
    peak: f32,
    seed: u32,
    pan: vec2u,
    shift: u32,
    // Keep the nine row-major scalars contiguous after shift. Immediate
    // storage disallows arrays, and a mat3x3f would pad each column.
    rr: f32, rg: f32, rb: f32,
    gr: f32, gg: f32, gb: f32,
    br: f32, bg: f32, bb: f32,
}
var<immediate> draw: Draw;

// The buffer already carries the Wayland transform. For inverse rendering,
// apply the client's flip then counter-clockwise rotation to our sample point.
fn buffer_uv(p: vec2<f32>) -> vec2<f32> {
    let x = select(p.x, 1.0 - p.x, draw.transform >= 4u);
    switch draw.transform & 3u {
        case 1u: { return vec2<f32>(p.y, 1.0 - x); }
        case 2u: { return vec2<f32>(1.0 - x, 1.0 - p.y); }
        case 3u: { return vec2<f32>(1.0 - p.y, x); }
        default: { return vec2<f32>(x, p.y); }
    }
}

// The scissor clips this triangle to the intersection of the draw and the target.
@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32(index & 1u), f32(index >> 1u));
    return vec4<f32>(p * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = (position.xy - draw.destination.xy) / draw.destination.zw;
    let texel = vec2<u32>(draw.crop.xy + draw.crop.zw * buffer_uv(uv));
    let pixel = textureLoad(source, min(texel, textureDimensions(source) - 1u), 0);
    // Only the renderer's own premultiplied linear pages use bit 3.
    // Source alpha and signed or extended light are already in working space.
    if draw.selector == 8u {
        return pixel * draw.opacity;
    }
    if draw.selector == 9u {
        // With a live wallpaper the page carries residual transmittance.
        // Convert back at FP32 precision only when blending the page.
        return vec4f(pixel.rgb, 1.0 - pixel.a) * draw.opacity;
    }
    return color_decode(pixel, draw.selector, draw.white) * draw.opacity;
}

// Already linear. Both frame retention and local backdrop copies preserve
// signed channels and alpha without an extra color transform or blend.
@fragment
fn retain(@builtin(position) position: vec4f) -> @location(0) vec4f {
    return textureLoad(source, vec2i(position.xy + draw.destination.xy), 0);
}

fn display_texel(pixel: vec2u) -> vec2u {
    return (pixel + draw.pan) >> vec2u(draw.shift);
}

// A UNORM attachment can round a code to its neighbor. Recover the
// integer once and store B, G, R, X in the byte order of the scanout.
@fragment
fn copy_xrgb(@builtin(position) position: vec4f) -> @location(0) vec4u {
    let pixel = textureLoad(source, display_texel(vec2u(position.xy)), 0);
    return vec4u(vec3u(round(pixel.bgr * 255.0)), 255u);
}

// Premultiplied working light already includes the black background. Resolve
// once into a UNORM attachment: no second transfer on the attachment write.
@fragment
fn resolve(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<u32>(position.xy);
    let rgb = textureLoad(source, display_texel(pixel), 0).rgb;
    return color_resolve(rgb, draw.kind, draw.peak, pixel, draw.seed, draw.gains);
}

// The table is the forward response at each code boundary, including the
// Bayer offset. Eight decisions find the final 8-bit code even for curves
// with flat regions. Interpolating an inverse LUT would smear their jumps.
fn device_code(light: f32, row: u32) -> f32 {
    // Nonnegative IEEE floats sort by unsigned bits. Ignore the sign of
    // zero. Never let the device flush a positive subnormal cutoff to zero.
    let level = bitcast<u32>(light) & 0x7fffffffu;
    var code = 0u;
    for (var bit = 128u; bit != 0u; bit = bit >> 1u) {
        let next = code | bit;
        let texel = textureLoad(display_curves, vec2u(next - 1u, row), 0);
        let cutoff = pack4x8unorm(texel.bgra);
        code = select(code, next, level >= cutoff);
    }
    return f32(code) / 255.0;
}

@fragment
fn calibrated(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let pixel = vec2u(position.xy);
    let rgb = textureLoad(source, display_texel(pixel), 0).rgb;
    let light = color_light(rgb, 0u, draw.peak, draw.gains);
    let linear = vec3f(
        dot(vec3f(draw.rr, draw.rg, draw.rb), light),
        dot(vec3f(draw.gr, draw.gg, draw.gb), light),
        dot(vec3f(draw.br, draw.bg, draw.bb), light),
    );
    let rgb_light = clamp(linear, vec3f(0.0), vec3f(1.0));
    let rank = color_rank(pixel, draw.seed);
    return vec4f(
        device_code(rgb_light.r, rank),
        device_code(rgb_light.g, rank + 16u),
        device_code(rgb_light.b, rank + 32u),
        1.0,
    );
}
