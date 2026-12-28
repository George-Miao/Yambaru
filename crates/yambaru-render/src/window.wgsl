// Only this trusted wrapper sees the scratch images. The hook receives a
// premultiplied center sample, not a texture, descriptor or coordinate API.
@group(0) @binding(0) var subtree: texture_2d<f32>;
@group(1) @binding(0) var behind: texture_2d<f32>;
struct Group {
    bounds: vec4f,
    origin: vec2i,
    radius: f32,
    ring: f32,
    color: vec3f,
    shadow: f32,
    shade: f32,
    dim: f32,
    gain: f32,
    opacity: f32,
    white: f32,
    backdrop: u32,
    event: u32,
    progress: f32,
    seconds: f32,
    width: f32,
    height: f32,
    scale: f32,
}
var<immediate> group: Group;

@fragment
fn window_fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let size = group.bounds.zw - group.bounds.xy;
    let p = position.xy - group.bounds.xy;
    let half_size = 0.5 * size;
    let radius = min(group.radius, min(half_size.x, half_size.y));
    let q = abs(p - half_size) - half_size + radius;
    let d = length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let cover = saturate(0.5 - d);
    let inner = saturate(0.5 - d - group.ring);
    let ring = cover - inner;
    var shadow = 0.0;
    if group.shadow > 0.0 {
        let k = saturate(1.0 - max(d, 0.0) / group.shadow);
        shadow = (1.0 - cover) * k * k * group.shade;
    }
    var src = vec4f(0.0);
    if inner > 0.0 {
        let xy = vec2i(position.xy) - group.origin;
        src = textureLoad(subtree, xy, 0);
        // The compositor supplies a positive extent only for an explicit
        // hook invocation; event zero is the configured resting state.
        if group.width > 0.0 && src.a > 0.0 {
            var bg = vec4f(0.0);
            if group.backdrop != 0u {
                bg = textureLoad(behind, xy, 0);
            }
            let rgb = shade_window(src, bg, saturate(p / size), group.event,
                group.progress, group.seconds, vec2f(group.width, group.height),
                group.scale, group.white);
            // Reject out-of-range and non-finite results, preserving valid
            // negative working channels and source alpha.
            if all(abs(rgb) <= vec3f(65504.0)) {
                src = vec4f(rgb, src.a);
            }
        }
    }
    let alpha = src.a + (1.0 - src.a) * group.dim;
    return group.opacity * vec4f(inner * src.rgb * group.gain + ring * group.color,
                                  inner * alpha + ring + shadow);
}
