struct Field {
    size: vec2<u32>,
    shape: u32,
    edge: u32,
}

@group(0) @binding(0) var<uniform> field: Field;

struct Billboard {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) center: vec2<f32>,
    @location(1) @interpolate(flat) axis: vec2<f32>,
    @location(2) @interpolate(flat) radii: vec2<f32>,
    @location(3) @interpolate(flat) tint: vec4<f32>,
}

@vertex
fn vertex_main(
    @builtin(vertex_index) vertex: u32,
    @location(0) center: vec2<f32>,
    @location(1) axis: vec2<f32>,
    @location(2) radii: vec2<f32>,
    @location(3) tint: vec4<f32>,
) -> Billboard {
    let corner = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u)) * 2.0 - 1.0;
    let extent = corner * (radii + 1.0);
    let point = center + extent.x * axis + extent.y * vec2<f32>(-axis.y, axis.x);
    let clip = point / vec2<f32>(field.size) * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return Billboard(vec4<f32>(clip, 0.0, 1.0), center, axis, radii, tint);
}

fn coverage(p: vec2<f32>, radii: vec2<f32>) -> f32 {
    switch field.shape {
        case 1u: {
            let end = max(0.0, p.x - (radii.x - radii.y));
            let distance = length(vec2<f32>(end, p.y));
            return 1.0 - smoothstep(radii.y - 0.5, radii.y + 0.5, distance);
        }
        case 2u: {
            let kept = saturate(radii + 0.5 - p);
            return kept.x * kept.y;
        }
        default: {
            return 1.0 - smoothstep(0.0, 1.0, length(p / radii));
        }
    }
}

@fragment
fn fragment_main(particle: Billboard) -> @location(0) vec4<f32> {
    return shade(particle);
}

fn shade(particle: Billboard) -> vec4<f32> {
    let offset = particle.position.xy - particle.center;
    let across = vec2<f32>(-particle.axis.y, particle.axis.x);
    let local = abs(vec2<f32>(dot(offset, particle.axis), dot(offset, across)));
    let alpha = particle.tint.a * coverage(local, particle.radii);
    return vec4<f32>(particle.tint.rgb * alpha, alpha);
}

@group(0) @binding(1) var<storage, read> records: array<vec2<f32>>;

struct Tile {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) a: vec4<u32>,
    @location(1) @interpolate(flat) b: vec4<u32>,
    @location(2) @interpolate(flat) c: vec4<u32>,
    @location(3) @interpolate(flat) d: vec4<u32>,
}

@vertex
fn tile_vertex(
    @builtin(vertex_index) vertex: u32,
    @location(0) origin: vec2<u32>,
    @location(1) a: vec4<u32>,
    @location(2) b: vec4<u32>,
    @location(3) c: vec4<u32>,
    @location(4) d: vec4<u32>,
) -> Tile {
    let corner = vec2<u32>(vertex & 1u, vertex >> 1u);
    let point = vec2<f32>(origin + corner * field.edge);
    let clip = point / vec2<f32>(field.size) * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return Tile(vec4<f32>(clip, 0.0, 1.0), a, b, c, d);
}

@fragment
fn tile_fragment(tile: Tile) -> @location(0) vec4<f32> {
    let masks = array<vec4<u32>, 4>(tile.a, tile.b, tile.c, tile.d);
    var result = vec4<f32>(0.0);
    for (var i = 0u; i < 16u; i++) {
        var bits = masks[i / 4u][i % 4u];
        while bits != 0u {
            let slot = i * 32u + firstTrailingBit(bits);
            let at = 2u + 5u * slot;
            let tint = vec4<f32>(records[at + 3u], records[at + 4u]);
            let particle = Billboard(tile.position, records[at], records[at + 1u], records[at + 2u], tint);
            let source = shade(particle);
            result = source + result * (1.0 - source.a);
            bits &= bits - 1u;
        }
    }
    return result;
}
