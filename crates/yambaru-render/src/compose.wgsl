@group(0) @binding(0) var source: texture_2d<f32>;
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
