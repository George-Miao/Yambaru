// The compositor scissors to destination and binds only this destination's
// half-resolution blur. There are no additional taps or extra draw bounds.
@group(0) @binding(0) var permitted: texture_2d<f32>;
struct Panel {
    destination: vec4<f32>,
    seconds: f32,
    progress: f32,
    white: f32,
    padding: f32,
}
var<immediate> params: Panel;

@fragment
fn panel(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<u32>(position.xy) / 2u;
    let backdrop = textureLoad(permitted, pixel, 0);
    return effect(backdrop, params.seconds, params.progress, params.white);
}
