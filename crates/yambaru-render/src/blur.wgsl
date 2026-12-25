// Filter premultiplied light, not encoded color. Replicate odd final edges,
// so even a one-pixel dimension has a valid 2x2 footprint.
fn tap(pixel: vec2i) -> vec4f {
    let limit = vec2i(textureDimensions(source)) - 1;
    return textureLoad(source, clamp(pixel, vec2i(0), limit), 0);
}

@fragment
fn reduce(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy) * 2;
    return (tap(p) + tap(p + vec2i(1, 0)) + tap(p + vec2i(0, 1)) + tap(p + vec2i(1))) * 0.25;
}

fn blur(pixel: vec2i, axis: vec2i) -> vec4f {
    return (tap(pixel - axis) + 2.0 * tap(pixel) + tap(pixel + axis)) * 0.25;
}

@fragment
fn horizontal(@builtin(position) position: vec4f) -> @location(0) vec4f {
    return blur(vec2i(position.xy), vec2i(1, 0));
}

@fragment
fn vertical(@builtin(position) position: vec4f) -> @location(0) vec4f {
    return blur(vec2i(position.xy), vec2i(0, 1));
}
