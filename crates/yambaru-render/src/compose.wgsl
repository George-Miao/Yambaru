@group(0) @binding(0) var source: texture_2d<f32>;
struct Draw {
    destination: vec4<f32>,
    crop: vec4<f32>,
    transform: u32,
    opacity: f32,
}
var<immediate> draw: Draw;

const SDR_WHITE = 2.03;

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
    if pixel.a == 0.0 {
        return vec4<f32>(0.0);
    }

    // Wayland RGB is premultiplied in the encoded domain, not in linear light.
    let rgb = min(pixel.rgb / pixel.a, vec3<f32>(1.0));
    let bright = pow((rgb + 0.055) / 1.055, vec3<f32>(2.4));
    let linear = select(bright, rgb / 12.92, rgb <= vec3<f32>(0.04045));

    // Linear sRGB to BT.2020 (D65). SDR white is 203 cd/m², 100 per unit.
    let to_2020 = mat3x3<f32>(
        vec3<f32>(0.627404, 0.069097, 0.016391),
        vec3<f32>(0.329283, 0.919540, 0.088013),
        vec3<f32>(0.043313, 0.011362, 0.895595),
    );
    let alpha = pixel.a * draw.opacity;
    return vec4<f32>((to_2020 * linear) * (SDR_WHITE * alpha), alpha);
}

// The working image is already premultiplied: uncovered areas resolve over
// black. B8G8R8A8_SRGB applies the sRGB transfer once on attachment write.
@fragment
fn resolve(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let linear = textureLoad(source, vec2<i32>(position.xy), 0).rgb / SDR_WHITE;
    let to_srgb = mat3x3<f32>(
        vec3<f32>(1.660491, -0.124550, -0.018151),
        vec3<f32>(-0.587641, 1.132900, -0.100579),
        vec3<f32>(-0.072850, -0.008349, 1.118730),
    );
    return vec4<f32>(saturate(to_srgb * linear), 1.0);
}
