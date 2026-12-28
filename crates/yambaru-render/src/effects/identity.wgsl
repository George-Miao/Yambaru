// No local window hook is configured. Keep signed and extended working RGB.
fn shade_window(pixel: vec4f, backdrop: vec4f, uv: vec2f, event: u32,
                progress: f32, seconds: f32, extent: vec2f, scale: f32,
                white: f32) -> vec3f {
    return pixel.rgb;
}
