// The passes behind blur, glow and drop shadow. Colour is scene-linear and
// premultiplied throughout.
//
// A raster is a rectangle of texels on a grid. Texel (0, 0) of the target is
// grid texel `target_origin`, and the same holds for the source. A coarser
// level halves the grid, so grid position x is x / 2 one level up.
struct Pass {
    target_origin: vec2<f32>,
    source_origin: vec2<f32>,
    // Source grid units in one target grid unit, on each axis.
    ratio: vec2<f32>,
    // How far the result is moved, in target grid units.
    shift: vec2<f32>,
    // The part of the source that is picture, in its texels.
    low: vec2<f32>,
    high: vec2<f32>,
    // Which way a Gaussian runs.
    axis: vec2<f32>,
    // Texels on each side of the middle one.
    taps: f32,
    // 0 repeats the edge of that part, 1 has nothing outside it.
    clear_outside: f32,
    // A glow's tint and how much of it, or a shadow's colour and opacity.
    color: vec4<f32>,
    threshold: f32,
    strength: f32,
    padding: vec2<f32>,
    // The Gaussian's weights from the middle out.
    weights: array<vec4<f32>, 4>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
@group(0) @binding(2) var<uniform> job: Pass;

@vertex
fn vertex_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32(index & 1u), f32(index >> 1u));
    return vec4<f32>(corner * 4.0 - 1.0, 0.0, 1.0);
}

// The source at a position in its own texels, whose centres are at .5.
fn sample_at(position: vec2<f32>) -> vec4<f32> {
    let inside = clamp(position, job.low + 0.5, job.high - 0.5);
    let size = vec2<f32>(textureDimensions(source));
    let value = textureSampleLevel(source, source_sampler, inside / size, 0.0);
    if job.clear_outside > 0.5 {
        let there = clamp(
            min(position - job.low, job.high - position) + 0.5,
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        return value * there.x * there.y;
    }
    return value;
}

fn load_at(texel: vec2<f32>) -> vec4<f32> {
    let inside = clamp(texel, job.low, job.high - 1.0);
    if job.clear_outside > 0.5 && any(inside != texel) {
        return vec4<f32>(0.0);
    }
    return textureLoad(source, vec2<i32>(inside), 0);
}

// Halve one or both axes with the weights 1 3 3 1.
@fragment
fn shrink(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let middle = (position.xy + job.target_origin) * job.ratio - job.source_origin;
    let step = 0.75 * (job.ratio - 1.0);
    if step.x == 0.0 || step.y == 0.0 {
        return 0.5 * (sample_at(middle - step) + sample_at(middle + step));
    }
    return 0.25 * (sample_at(middle - step)
        + sample_at(middle + vec2<f32>(step.x, -step.y))
        + sample_at(middle + vec2<f32>(-step.x, step.y))
        + sample_at(middle + step));
}

@fragment
fn gauss(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let middle = floor(position.xy) + job.target_origin - job.source_origin;
    var sum = load_at(middle) * job.weights[0].x;
    let taps = i32(job.taps);
    for (var tap = 1; tap <= taps; tap++) {
        let reach = f32(tap) * job.axis;
        let weight = job.weights[tap / 4][tap % 4];
        sum += (load_at(middle - reach) + load_at(middle + reach)) * weight;
    }
    return sum;
}

// A cubic B-spline along one axis as two bilinear taps: their positions, then
// their weights. An axis that was never halved is read where it is.
fn spline(position: f32, ratio: f32) -> vec4<f32> {
    if ratio == 1.0 {
        return vec4<f32>(position, position, 1.0, 0.0);
    }
    let middle = position - 0.5;
    let first = floor(middle);
    let f = middle - first;
    let g = 1.0 - f;
    let w0 = g * g * g / 6.0;
    let w1 = (4.0 - 6.0 * f * f + 3.0 * f * f * f) / 6.0;
    let w2 = (4.0 - 6.0 * g * g + 3.0 * g * g * g) / 6.0;
    let w3 = f * f * f / 6.0;
    let low = w0 + w1;
    let high = w2 + w3;
    return vec4<f32>(first - 0.5 + w1 / low, first + 1.5 + w3 / high, low, high);
}

// The blurred picture at a target pixel.
fn blurred(position: vec2<f32>) -> vec4<f32> {
    let there = (position + job.target_origin - job.shift) * job.ratio - job.source_origin;
    let x = spline(there.x, job.ratio.x);
    let y = spline(there.y, job.ratio.y);
    var sum = sample_at(vec2<f32>(x.x, y.x)) * x.z * y.z;
    if x.w > 0.0 {
        sum += sample_at(vec2<f32>(x.y, y.x)) * x.w * y.z;
    }
    if y.w > 0.0 {
        sum += sample_at(vec2<f32>(x.x, y.y)) * x.z * y.w;
        if x.w > 0.0 {
            sum += sample_at(vec2<f32>(x.y, y.y)) * x.w * y.w;
        }
    }
    return sum;
}

@fragment
fn spread(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return blurred(position.xy);
}

// The light a picture gives off: what is brighter than the threshold, in the
// picture's own colour or the tint's. Colour without coverage is light too.
@fragment
fn bright(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = textureLoad(source, vec2<i32>(position.xy), 0);
    let light = max(texel.rgb, vec3<f32>(0.0));
    let peak = max(light.r, max(light.g, light.b));
    if peak <= 0.0 {
        return vec4<f32>(0.0);
    }
    let brightness = peak / max(texel.a, min(peak, 1.0));
    let kept = max(brightness - job.threshold, 0.0) / brightness;
    let tinted = mix(light, job.color.rgb * peak, job.color.a);
    return vec4<f32>(min(tinted * kept * job.strength, vec3<f32>(65504.0)), 0.0);
}

// Added to the picture; the alpha it writes is ignored.
@fragment
fn glow(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(blurred(position.xy).rgb, 0.0);
}

// Drawn under the picture.
@fragment
fn shadow(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let there = clamp(blurred(position.xy).a, 0.0, 1.0) * job.color.a;
    return vec4<f32>(job.color.rgb * there, there);
}
