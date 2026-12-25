@group(0) @binding(0) var source: texture_2d<f32>;
var<immediate> origin: vec2<i32>;

// The scissor clips this triangle to the intersection of the draw and the target.
@vertex
fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32(index & 1u), f32(index >> 1u));
    return vec4<f32>(p * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = textureLoad(source, vec2<i32>(position.xy) - origin, 0);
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
    return vec4<f32>((to_2020 * linear) * (2.03 * pixel.a), pixel.a);
}
