struct Field {
    size: vec2<u32>,
    shape: u32,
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
    let offset = particle.position.xy - particle.center;
    let across = vec2<f32>(-particle.axis.y, particle.axis.x);
    let local = abs(vec2<f32>(dot(offset, particle.axis), dot(offset, across)));
    let alpha = particle.tint.a * coverage(local, particle.radii);
    return vec4<f32>(particle.tint.rgb * alpha, alpha);
}
