@group(0) @binding(0) var pose: texture_2d<f32>;

@vertex
fn triangle(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let corners = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return vec4f(corners[i], 0, 1);
}

// Eight equally spaced exposure samples. Keep linear light premultiplied
// so missing poses and the uncovered parts of a pixel contribute zero.
@fragment
fn integrate(@builtin(position) p: vec4f) -> @location(0) vec4f {
    return textureLoad(pose, vec2i(p.xy), 0) * 0.125;
}
