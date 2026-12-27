@group(0) @binding(0) var<uniform> receiver: Receiver;
@group(1) @binding(0) var mask: texture_2d<f32>;
@group(1) @binding(1) var linear_sampler: sampler;

struct Quad {
    @builtin(position) clip: vec4f,
    @location(0) st: vec2f,
}

fn corner(index: u32) -> vec2f {
    let corners = array<vec2f, 6>(
        vec2f(0, 0), vec2f(1, 0), vec2f(0, 1),
        vec2f(0, 1), vec2f(1, 0), vec2f(1, 1)
    );
    return corners[index] * receiver.region.xy;
}

@vertex
fn filter_vertex(@builtin(vertex_index) index: u32) -> Quad {
    let st = corner(index);
    return Quad(vec4f(st * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), st);
}

fn coverage(st: vec2f) -> f32 {
    return textureSampleLevel(mask, linear_sampler, st, 0.0).r;
}

fn blur(st: vec2f, axis: vec2f) -> f32 {
    let step = axis / vec2f(textureDimensions(mask));
    var sum = coverage(st);
    for (var i = 0; i < 12; i++) {
        let pair = receiver.pairs[i];
        if pair.y == 0.0 {
            break;
        }
        let offset = pair.x * step;
        sum += pair.y * (coverage(st + offset) + coverage(st - offset));
    }
    return sum * receiver.mask.w;
}

@fragment
fn horizontal(v: Quad) -> @location(0) f32 {
    return blur(v.st, vec2f(1, 0));
}

@fragment
fn vertical(v: Quad) -> @location(0) f32 {
    return blur(v.st, vec2f(0, 1));
}

@vertex
fn floor_vertex(@builtin(vertex_index) index: u32) -> Quad {
    let st = corner(index);
    let uv = receiver.mask.xy + st * receiver.mask.z;
    let plane = receiver.plane;
    let p = vec3f(uv.x, plane.z + plane.x * uv.y, plane.y * uv.y);
    let depth = vec2f(plane.w, receiver.eye.w);
    let clip = project_point(p, receiver.eye.xyz, receiver.rotation, receiver.projection, depth);
    return Quad(clip, st);
}

@fragment
fn shadow(v: Quad) -> @location(0) vec4f {
    return vec4f(0.0, 0.0, 0.0, receiver.light.w * coverage(v.st));
}
