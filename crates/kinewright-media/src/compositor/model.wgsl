struct Draw {
    world: mat4x4f,
    normal: mat3x4f, // normal matrix with the eye in its fourth row
    rotation: vec4f,
    projection: vec4f,
    camera: vec4f, // depth intercept, inverse HLG exponent, surround, depth slope
    key: vec4f,
    base: vec4f,
    emission_cutoff: vec4f,
    surface: vec4f, // metallic, roughness, normal scale, occlusion strength
    maps: vec4u, // zero when absent, otherwise UV index + 1
    flags: vec4u, // occlusion map, double sided | mirrored << 1, pick id, screen UV + 1
}

@group(0) @binding(0) var<uniform> draw: Draw;
@group(1) @binding(0) var base_map: texture_2d<f32>;
@group(1) @binding(1) var base_sampler: sampler;
@group(1) @binding(2) var surface_map: texture_2d<f32>;
@group(1) @binding(3) var surface_sampler: sampler;
@group(1) @binding(4) var normal_map: texture_2d<f32>;
@group(1) @binding(5) var normal_sampler: sampler;
@group(1) @binding(6) var emission_map: texture_2d<f32>;
@group(1) @binding(7) var emission_sampler: sampler;
@group(1) @binding(8) var occlusion_map: texture_2d<f32>;
@group(1) @binding(9) var occlusion_sampler: sampler;

struct Vertex {
    @location(0) position: vec3f,
    @location(1) normal: vec3f,
    @location(2) tangent: vec4f,
    @location(3) uv0: vec2f,
    @location(4) uv1: vec2f,
    @location(5) color: vec4f,
}

struct Surface {
    @builtin(position) clip: vec4f,
    @location(0) position: vec3f,
    @location(1) normal: vec3f,
    @location(2) tangent: vec4f,
    @location(3) @interpolate(perspective, centroid) uv: vec4f,
    @location(4) @interpolate(perspective, centroid) color: vec4f,
    @location(5) center_uv: vec4f,
}

fn eye_position() -> vec3f {
    return vec3f(draw.normal[0].w, draw.normal[1].w, draw.normal[2].w);
}

fn mirrored() -> bool {
    return (draw.flags.y & 2u) != 0u;
}

@vertex
fn vertex_main(v: Vertex) -> Surface {
    let point = (draw.world * vec4f(v.position, 1.0)).xyz;
    let clip = project_point(point, eye_position(), draw.rotation, draw.projection, draw.camera.xw);
    let normal = (draw.normal * v.normal).xyz;
    let tangent = (draw.world * vec4f(v.tangent.xyz, 0.0)).xyz;
    return Surface(clip, point, normal, vec4f(tangent, select(v.tangent.w, -v.tangent.w, mirrored())),
                   vec4f(v.uv0, v.uv1), v.color, vec4f(v.uv0, v.uv1));
}

fn uv(coords: vec4f, channel: u32) -> vec2f {
    return select(coords.xy, coords.zw, channel == 2u);
}

fn unit(v: vec3f) -> vec3f {
    return v * inverseSqrt(max(dot(v, v), 1e-30));
}

fn mapped_normal(v: Surface) -> vec3f {
    let n = unit(v.normal);
    if draw.maps.z == 0u {
        return n;
    }
    let st = uv(v.uv, draw.maps.z);
    let dx = dpdx(v.position);
    let dy = dpdy(v.position);
    // Differentiate both fields at pixel centers. Use the covered UV for sampling.
    let center = uv(v.center_uv, draw.maps.z);
    let du = dpdx(center);
    let dv = dpdy(center);
    var tangent = v.tangent.xyz;
    var handed = v.tangent.w;
    if handed == 0.0 {
        let orientation = sign(du.x * dv.y - du.y * dv.x);
        tangent = (dx * dv.y - dy * du.y) * orientation;
        let bitangent = (dy * du.x - dx * dv.x) * orientation;
        handed = sign(dot(cross(n, tangent), bitangent));
    }
    let t = unit(tangent - n * dot(n, tangent));
    if handed == 0.0 || dot(t, t) < 0.5 {
        return n;
    }
    let b = cross(n, t) * handed;
    let map = 2.0 * textureSampleLevel(normal_map, normal_sampler, st, 0.0).xyz - 1.0;
    return unit(n * map.z + (t * map.x + b * map.y) * draw.surface.z);
}

fn hemisphere(y: f32) -> vec3f {
    return mix(vec3f(0.18, 0.15, 0.13), vec3f(0.54, 0.63, 0.78), 0.5 + 0.5 * y);
}

fn studio(reflected: vec3f, roughness: f32) -> vec3f {
    let panel = normalize(vec3f(-0.35, 0.75, 0.55));
    let spread = 1.0 + 12.0 * roughness * roughness;
    let lobe = pow(max(0.0, dot(reflected, panel)), 48.0 / spread);
    return hemisphere(reflected.y * (1.0 - roughness)) + 5.0 * lobe / spread;
}

fn shade(n: vec3f, eye: vec3f, base: vec3f, metal: f32, roughness: f32, ao: f32) -> vec3f {
    let light = draw.key.xyz;
    let h = unit(light + eye);
    let nv = clamp(dot(n, eye), 0.0001, 1.0);
    let nl = clamp(dot(n, light), 0.0, 1.0);
    let nh = clamp(dot(n, h), 0.0, 1.0);
    let vh = clamp(dot(eye, h), 0.0, 1.0);
    let f0 = mix(vec3f(0.04), base, metal);
    let diffuse = (1.0 - metal) * base;
    let schlick = pow(1.0 - vh, 5.0);
    let dielectric = mix(0.04, 1.0, schlick);
    let fresnel = mix(f0, vec3f(1.0), schlick);

    // Trowbridge-Reitz GGX with height-correlated Smith visibility.
    let a = max(roughness * roughness, 0.002);
    let a2 = a * a;
    let denom = (1.0 - nh * nh) + nh * nh * a2;
    let distribution = a2 / (denom * denom);
    let ggx_v = nl * sqrt(nv * nv * (1.0 - a2) + a2);
    let ggx_l = nv * sqrt(nl * nl * (1.0 - a2) + a2);
    let visibility = 0.5 / (ggx_v + ggx_l);
    let direct = (1.0 - dielectric) * diffuse + fresnel * distribution * visibility;

    let grazing = pow(1.0 - nv, 5.0);
    let dielectric_env = mix(0.04, max(0.04, 1.0 - roughness), grazing);
    let metal_env = mix(base, max(base, vec3f(1.0 - roughness)), grazing);
    let specular = mix(vec3f(dielectric_env), metal_env, metal);
    let ambient = hemisphere(n.y) * (1.0 - dielectric_env) * diffuse
                + studio(reflect(-eye, n), roughness) * specular;
    return draw.key.w * nl * direct / 3.14159265 + draw.camera.z * ao * ambient;
}

// GradeDomain::insert_graphic with display and scene white divided out.
fn working(linear: vec3f) -> vec3f {
    if draw.camera.y == 0.0 {
        return linear;
    }
    let rgb = vec3f(
        dot(linear, vec3f(0.6274039, 0.32928303, 0.043313067)),
        dot(linear, vec3f(0.06909729, 0.9195404, 0.011362315)),
        dot(linear, vec3f(0.01639144, 0.088013306, 0.89559525)),
    );
    let y = dot(rgb, vec3f(0.2627, 0.678, 0.0593));
    return rgb * pow(max(y, 1e-30), draw.camera.y);
}

fn sample_base(v: Surface) -> vec4f {
    var base = draw.base * v.color;
    if draw.maps.x != 0u {
        base *= textureSampleLevel(base_map, base_sampler, uv(v.uv, draw.maps.x), 0.0);
    }
    return base;
}

@fragment
fn fragment_main(v: Surface, @builtin(front_facing) ccw: bool) -> @location(0) vec4f {
    let normal = mapped_normal(v);
    let front = ccw != mirrored();
    if !front && (draw.flags.y & 1u) == 0u {
        discard;
    }
    let base = sample_base(v);
    if base.a < draw.emission_cutoff.a {
        discard;
    }
    var mr = draw.surface.xy;
    if draw.maps.y != 0u {
        mr *= textureSampleLevel(surface_map, surface_sampler, uv(v.uv, draw.maps.y), 0.0).bg;
    }
    var emission = draw.emission_cutoff.rgb;
    if draw.maps.w != 0u {
        emission *= textureSampleLevel(emission_map, emission_sampler, uv(v.uv, draw.maps.w), 0.0).rgb;
    }
    var ao = 1.0;
    if draw.flags.x != 0u {
        let texel = textureSampleLevel(occlusion_map, occlusion_sampler, uv(v.uv, draw.flags.x), 0.0);
        ao = mix(1.0, texel.r, draw.surface.w);
    }
    let eye = unit(eye_position() - v.position);
    let light = shade(select(-normal, normal, front), eye, base.rgb, mr.x, mr.y, ao);
    return vec4f(min(working(light + emission), vec3f(65504.0)), 1.0);
}

@group(2) @binding(0) var screen_picture: texture_2d<f32>;
@group(2) @binding(1) var screen_sampler: sampler;

@fragment
fn screen_main(v: Surface, @builtin(front_facing) ccw: bool) -> @location(0) vec4f {
    let front = ccw != mirrored();
    if !front && (draw.flags.y & 1u) == 0u {
        discard;
    }
    if sample_base(v).a < draw.emission_cutoff.a {
        discard;
    }
    let st = uv(v.uv, draw.flags.w);
    let low = draw.surface.xy;
    let mapped = (st - low) / (draw.surface.zw - low);
    // The shot is already premultiplied working light. Black backing leaves
    // RGB unchanged, including light contributed outside the alpha channel.
    let color = textureSampleLevel(screen_picture, screen_sampler, saturate(mapped), 0.0);
    return vec4f(color.rgb, 1.0);
}

@fragment
fn pick_fragment_main(v: Surface, @builtin(front_facing) ccw: bool) -> @location(0) u32 {
    let front = ccw != mirrored();
    if !front && (draw.flags.y & 1u) == 0u {
        discard;
    }
    if sample_base(v).a < draw.emission_cutoff.a {
        discard;
    }
    return draw.flags.z;
}
