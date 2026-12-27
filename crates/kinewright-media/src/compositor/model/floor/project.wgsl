@group(2) @binding(0) var<uniform> receiver: Receiver;

@vertex
fn project_vertex(v: Vertex) -> Surface {
    let plane = receiver.plane;
    let p = (draw.world * vec4f(v.position, 1.0)).xyz;
    let altitude = (p.y - plane.z) * plane.y - p.z * plane.x;
    let hit = p - altitude * receiver.light.xyz;
    let st = (vec2f(hit.x, hit.z / plane.y) - receiver.mask.xy) / receiver.mask.z;
    var result: Surface;
    result.clip = vec4f(st * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
    result.position = vec3f(0.0, altitude, 0.0);
    result.uv = vec4f(v.uv0, v.uv1);
    result.color = v.color;
    return result;
}

@fragment
fn silhouette(v: Surface) -> @location(0) f32 {
    if v.position.y < 0.0 || sample_base(v).a < draw.emission_cutoff.a {
        discard;
    }
    return 1.0;
}
