// Linear premultiplied BT.2020. Keep extended backdrop values in working light.
fn effect(backdrop: vec4<f32>, seconds: f32, progress: f32, white: f32) -> vec4<f32> {
    let opacity = 0.2 + 0.1 * progress + 0.05 * sin(seconds);
    let tint = vec3<f32>(0.16, 0.24, 0.40) * white;
    return backdrop * (1.0 - opacity) + vec4<f32>(tint, 1.0) * opacity;
}
