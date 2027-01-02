struct LayerParams {
    brightness: f32,
    contrast: f32,
    saturation: f32,
    opacity: f32,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    fade_mix: f32,
    fade_white: f32,
    crop_left: f32,
    crop_right: f32,
    crop_top: f32,
    crop_bottom: f32,
    reframe_aspect: f32,
    reframe_focus_x: f32,
    reframe_focus_y: f32,
    exposure: f32,
    temperature: f32,
    tint: f32,
    lut_preset: f32,
    lut_intensity: f32,
    mask_shape: f32,
    mask_center_x: f32,
    mask_center_y: f32,
    mask_width: f32,
    mask_height: f32,
    mask_feather: f32,
    mask_invert: f32,
    key_red: f32,
    key_green: f32,
    key_blue: f32,
    key_threshold: f32,
    key_softness: f32,
    key_spill: f32,
    external_lut_enabled: f32,
    external_lut_intensity: f32,
    external_domain_min_r: f32,
    external_domain_min_g: f32,
    external_domain_min_b: f32,
    external_domain_max_r: f32,
    external_domain_max_g: f32,
    external_domain_max_b: f32,
    input_linear: f32,
    legacy_stage_active: f32,
    // CC4 4.1: the two words that used to be `_uniform_padding` now address
    // the legacy `cube_lut`'s slot inside the shared depth-packed atlas.
    external_lut_z_origin: f32,
    external_lut_size: f32,
    // MO1 R2: the completed transform. `scale`/`offset_x`/`offset_y` above
    // keep their historical words (and the host keeps folding the master
    // into `scale`), but the vertex stage scales by `scale_x`/`scale_y`
    // only, so per-axis animation never needs the legacy word.
    scale_x: f32,
    scale_y: f32,
    rotation: f32,
    frame_aspect: f32,
    anchor_x: f32,
    anchor_y: f32,
    // MO2 R14: 0 = `Normal` (no snapshot), 1..6 = Multiply,
    // Screen, Overlay, Darken, Lighten, Add against the accumulator
    // snapshot, 7 = the R13 Push backdrop, 8 = `Normal` blended against
    // the snapshot. Coverage keeps screen `< edge`
    // (on = 1) or `>= edge` (on = 2) along x (axis 0) or y (axis 1).
    blend_mode: f32,
    coverage_edge: f32,
    coverage_axis: f32,
    coverage_on: f32,
    // Word offset of the mask's window or path block in the grade buffer, 0 for none.
    mask_block: f32,
    key_method: f32,
    key_screen_removal: f32,
    key_screen_softness: f32,
    key_screen_spill: f32,
    key_screen_balance: f32,
    // What the layer's parents do to the placed quad, by rows, when
    // `carrier_on` is not 0.
    carrier_xx: f32,
    carrier_xy: f32,
    carrier_x: f32,
    carrier_yx: f32,
    carrier_yy: f32,
    carrier_y: f32,
    carrier_on: f32,
    // Zero in legacy SDR, grade709(1 / s_white) in HDR.
    grade_max: f32,
    pin_xx: f32,
    pin_xy: f32,
    pin_x: f32,
    pin_yx: f32,
    pin_yy: f32,
    pin_y: f32,
    pin_px: f32,
    pin_py: f32,
    pin_w: f32,
    pin_width: f32,
    pin_height: f32,
};

// `header.w` values past any colour node's index: show the layer's key or its
// mask alone (`clip_matte.rs`).
const KEY_VIEW: u32 = 0x10000u;
const MASK_VIEW: u32 = 0x10001u;

// CC3 3.2: ONE read-only storage buffer carries the whole ordered managed
// colour-node stack -- primary, wheels, and curves -- plus the curve payload
// region.  Keep the host ABI explicit:
//
//   header.x  active node count (inactive nodes are never written, CC3 3.3)
//   header.y  word index, into `words`, where the curve payload region starts
//   header.z  ABI version, currently 3 (CC5 3.1 gave `v11` a meaning)
//   header.w  CC5 3.2 matte-debug selector: 0 renders colour, k > 0 returns
//             the coverage of active node k - 1 instead
//
// `words` begins at byte 16, so `words[0]` is the buffer's word 4 and node
// record `i` occupies `words[i * 16 .. i * 16 + 16]`:
//
//   [kind, payload_word_offset, bypass, hdr_lut, v0 .. v11]
//
// `kind` and `payload_word_offset` are stored as f32 and read with
// `u32(round(w))`; `bypass` is 0.0 or 1.0.  Every stored word offset is an
// index into `words`, which is what `curve_eval` consumes directly.
struct GradeBuffer {
    header: vec4<u32>,
    words: array<f32>,
};

// Node record stride, in words.
const GRADE_NODE_STRIDE: u32 = 16u;
// Offset of `v0` inside a node record, in words.
const GRADE_NODE_VALUES: u32 = 4u;
// `[count, x0, y0, m0, ... x15, y15, m15]` for one curve.
const GRADE_CURVE_SLOT_WORDS: u32 = 49u;
// CC5 3.1: word index of `v11`, the matte payload word offset, inside a node
// record.  `0` means the node carries no matte at all.
const GRADE_NODE_MATTE_OFFSET: u32 = 15u;
const MASK_MOTION_WORDS: u32 = 10u;
// CC5 3.1: window `j` of a matte block starts here, twelve words apart.
const MATTE_WINDOW_BASE: u32 = 16u;
const MATTE_WINDOW_STRIDE: u32 = 12u;

// CC5 3.3: the coverage of the node named by `header.w`, captured while the
// node stack runs so `fragment_main` can return it without a second pass.
var<private> matte_debug_coverage: f32 = 0.0;

@group(0) @binding(0) var layer_texture: texture_2d<f32>;
@group(0) @binding(1) var layer_sampler: sampler;
@group(0) @binding(2) var<uniform> params: LayerParams;
@group(0) @binding(3) var lut_texture: texture_3d<f32>;
@group(0) @binding(4) var<storage, read> grade_buffer: GradeBuffer;
// MO2 R13/R14: the below-stack snapshot (a cached 1x1 dummy on the fast
// path) and this layer's sticky R10 validity flag.
@group(0) @binding(5) var accumulator: texture_2d<f32>;
@group(0) @binding(6) var accumulator_sampler: sampler;
// Only HDR proofs specialize this pipeline with counters. Word zero is
// always the sticky validity flag and is the entire ordinary binding.
override MEASURE_DOMAINS: bool = false;
@group(0) @binding(7) var<storage, read_write> validity: array<atomic<u32>>;
var<private> domain_base: u32;

// Four disjoint bins per stage (inside, low, high, both). Each fragment
// increments exactly one counter, even when different channels cross both ends.
fn count_domain(offset: u32, rgb: vec3<f32>, low: f32, high: f32) {
    if params.grade_max == 0.0 { return; }
    let bin = select(0u, 1u, any(rgb < vec3<f32>(low)))
            + select(0u, 2u, any(rgb > vec3<f32>(high)));
    atomicAdd(&validity[domain_base + offset + bin], 1u);
}

// MO5: the picture of the track that shapes this layer, premultiplied and the
// size of the target (a cached 1x1 dummy without one).
@group(0) @binding(8) var matte_texture: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

fn pinned() -> bool {
    return params.pin_w != 0.0 || params.pin_px != 0.0 || params.pin_py != 0.0;
}

@vertex
fn vertex_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    let positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    let uvs = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
    );
    var output: VertexOutput;
    // MO1 R3: translate(-anchor), per-axis scale, aspect-corrected rotation
    // about the anchor, translate(anchor), then the offset. The anchor is
    // top-left origin (Premiere): NDC y is up on screen, so `anchor_y`
    // flips. At rotation 0 the correction branch is skipped outright, so a
    // transform-less layer computes exactly the pre-MO1 expression
    // (`p * s + o`) with no `y*a/a` rounding to differ by.
    let anchor = vec2<f32>(params.anchor_x * 2.0 - 1.0, 1.0 - params.anchor_y * 2.0);
    // A shape's quad is only as large as the shape.
    var corner = positions[vertex_index];
    var corner_uv = uvs[vertex_index];
    if is_shape() && !pinned() {
        let extent = vec2<f32>(shape.row_x.w, shape.row_y.w);
        corner *= extent;
        corner_uv = (corner_uv - vec2<f32>(0.5)) * extent + vec2<f32>(0.5);
    }
    var w = 1.0;
    if pinned() {
        let point = vec3<f32>(corner_uv, 1.0);
        let x = dot(vec3<f32>(params.pin_xx, params.pin_xy, params.pin_x), point);
        let y = dot(vec3<f32>(params.pin_yx, params.pin_yy, params.pin_y), point);
        w = dot(vec3<f32>(params.pin_px, params.pin_py, params.pin_w), point);
        corner = vec2<f32>(2.0 * x - w, w - 2.0 * y);
    }
    let centred = (corner - anchor * w)
        * vec2<f32>(params.scale_x, params.scale_y);
    var rotated = centred;
    if params.rotation != 0.0 {
        let aspect = params.frame_aspect;
        let corrected = vec2<f32>(centred.x, centred.y * aspect);
        let c = cos(params.rotation);
        let s = sin(params.rotation);
        // Clockwise on screen (NDC y-up): the standard math negative angle.
        rotated = vec2<f32>(
            corrected.x * c + corrected.y * s,
            -corrected.x * s + corrected.y * c,
        );
        rotated.y = rotated.y / aspect;
    }
    let translated = rotated + anchor * w + vec2<f32>(params.offset_x, -params.offset_y) * w;
    output.position = vec4<f32>(translated, 0.0, w);
    if params.carrier_on != 0.0 {
        output.position = vec4<f32>(
            params.carrier_xx * translated.x + params.carrier_xy * translated.y + params.carrier_x * w,
            params.carrier_yx * translated.x + params.carrier_yy * translated.y + params.carrier_y * w,
            0.0,
            w,
        );
    }
    output.uv = corner_uv;
    return output;
}

fn sample_external_lut(color: vec3<f32>) -> vec3<f32> {
    let domain_min = vec3<f32>(
        params.external_domain_min_r,
        params.external_domain_min_g,
        params.external_domain_min_b,
    );
    let domain_max = vec3<f32>(
        params.external_domain_max_r,
        params.external_domain_max_g,
        params.external_domain_max_b,
    );
    let normalized = clamp(
        (color - domain_min) / max(domain_max - domain_min, vec3<f32>(0.000001)),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    // CC4 4.1: the legacy stage now lives in slot 4 of the shared atlas, so
    // its edge length and depth origin come from `LayerParams` instead of
    // `textureDimensions`.  The trilinear evaluation below is unchanged.
    let origin = i32(params.external_lut_z_origin);
    let maximum = vec3<i32>(i32(params.external_lut_size)) - vec3<i32>(1);
    let scaled = normalized * vec3<f32>(maximum);
    let low = vec3<i32>(floor(scaled));
    let high = min(low + vec3<i32>(1), maximum);
    let fraction = fract(scaled);
    let low_slice = origin + low.z;
    let high_slice = origin + high.z;
    let c000 = textureLoad(lut_texture, vec3<i32>(low.x, low.y, low_slice), 0).rgb;
    let c100 = textureLoad(lut_texture, vec3<i32>(high.x, low.y, low_slice), 0).rgb;
    let c010 = textureLoad(lut_texture, vec3<i32>(low.x, high.y, low_slice), 0).rgb;
    let c110 = textureLoad(lut_texture, vec3<i32>(high.x, high.y, low_slice), 0).rgb;
    let c001 = textureLoad(lut_texture, vec3<i32>(low.x, low.y, high_slice), 0).rgb;
    let c101 = textureLoad(lut_texture, vec3<i32>(high.x, low.y, high_slice), 0).rgb;
    let c011 = textureLoad(lut_texture, vec3<i32>(low.x, high.y, high_slice), 0).rgb;
    let c111 = textureLoad(lut_texture, vec3<i32>(high.x, high.y, high_slice), 0).rgb;
    let low_z = mix(mix(c000, c100, fraction.x), mix(c010, c110, fraction.x), fraction.y);
    let high_z = mix(mix(c001, c101, fraction.x), mix(c011, c111, fraction.x), fraction.y);
    return mix(low_z, high_z, fraction.z);
}

fn decode_bt709(value: f32) -> f32 {
    if value < 0.081 {
        return value / 4.5;
    }
    return pow((value + 0.099) / 1.099, 1.0 / 0.45);
}

fn encode_bt709(value: f32) -> f32 {
    let sign = select(1.0, -1.0, value < 0.0);
    let magnitude = abs(value);
    if magnitude < 0.018 {
        return sign * 4.5 * magnitude;
    }
    return sign * (1.099 * pow(magnitude, 0.45) - 0.099);
}

// CC4 3.4: the exact sign-preserving inverse of `encode_bt709`, with CC1's
// rounded constants.  It is a NODE-INTERNAL grading parameterization: CC1's
// `decode_bt709` is a SOURCE decode that takes the linear branch for every
// negative argument, so it is not an inverse below -0.018 and must not be
// substituted here.  Neither function may be used as a monitoring or delivery
// transform; that still happens once, after compositing.
//
// `sign` is derived with `select` rather than `sign()` so that `sgn(0) = 0`
// falls out of the zero magnitude, exactly as `encode_bt709` already does.
fn decode_display709(value: f32) -> f32 {
    let sign = select(1.0, -1.0, value < 0.0);
    let magnitude = abs(value);
    if magnitude < 0.081 {
        return sign * magnitude / 4.5;
    }
    return sign * pow((magnitude + 0.099) / 1.099, 1.0 / 0.45);
}

fn smooth_weight(start: f32, end: f32, value: f32) -> f32 {
    return smoothstep(start, end, value);
}

// CC1 managed primary correction.  `values` is the word index of `v0` inside
// the node record; the arithmetic below is unchanged from the CC1 node loop,
// so a primary-only stack renders bit-identically across the CC3 ABI change.
fn apply_primary_node(linear_rgb: vec3<f32>, values: u32) -> vec3<f32> {
    let exposure = grade_buffer.words[values];
    let temperature = grade_buffer.words[values + 1u];
    let tint = grade_buffer.words[values + 2u];
    let contrast = grade_buffer.words[values + 3u];
    let pivot_value = grade_buffer.words[values + 4u];
    let blacks = grade_buffer.words[values + 5u];
    let shadows = grade_buffer.words[values + 6u];
    let highlights = grade_buffer.words[values + 7u];
    let whites = grade_buffer.words[values + 8u];
    let saturation = grade_buffer.words[values + 9u];
    let red_gain = 1.0 + 0.1 * temperature;
    let green_gain = 1.0 - 0.1 * tint;
    let blue_gain = 1.0 - 0.1 * temperature;
    let exposure_gain = exp2(exposure);
    var corrected = vec3<f32>(
        linear_rgb.r * red_gain * exposure_gain,
        linear_rgb.g * green_gain * exposure_gain,
        linear_rgb.b * blue_gain * exposure_gain,
    );
    if MEASURE_DOMAINS {
        count_domain(4u, corrected, 0.0, 1.0);
    }
    for (var channel = 0u; channel < 3u; channel++) {
        let value = corrected[channel];
        let bounded = clamp(value, 0.0, 1.0);
        let black_weight = 1.0 - smooth_weight(0.0, 0.25, bounded);
        let shadow_weight = 1.0 - smooth_weight(0.15, 0.50, bounded);
        let highlight_weight = smooth_weight(0.50, 0.85, bounded);
        let white_weight = smooth_weight(0.75, 1.0, bounded);
        corrected[channel] = value
            + 0.25 * blacks * black_weight
            + 0.20 * shadows * shadow_weight
            + 0.20 * highlights * highlight_weight
            + 0.25 * whites * white_weight;
    }
    let pivot = pivot_value;
    let contrast_scale = 1.0 + contrast;
    corrected = vec3<f32>(
        pivot + (corrected.r - pivot) * contrast_scale,
        pivot + (corrected.g - pivot) * contrast_scale,
        pivot + (corrected.b - pivot) * contrast_scale,
    );
    var luminance = dot(corrected, vec3<f32>(0.2126, 0.7152, 0.0722));
    if params.grade_max > 0.0 {
        luminance = dot(corrected, vec3<f32>(0.2627, 0.6780, 0.0593));
    }
    let saturation_scale = 1.0 + saturation;
    return vec3<f32>(
        luminance + (corrected.r - luminance) * saturation_scale,
        luminance + (corrected.g - luminance) * saturation_scale,
        luminance + (corrected.b - luminance) * saturation_scale,
    );
}

// CC3 2.1: the grading encoding.  Copied verbatim from the CC3 contract; it
// is an exact analytic bijection on all of R and is deliberately NOT CC1's
// rounded `encode_bt709`/`decode_bt709` monitor pair.
fn grade709_encode(v: f32) -> f32 {
    let s = sign(v); let a = abs(v);
    if a < 0.018053969 { return s * 4.5 * a; }
    return s * (1.0992968 * pow(a, 0.45) - 0.0992968);
}

fn grade709_decode(v: f32) -> f32 {
    let s = sign(v); let a = abs(v);
    if a < 0.08124286 { return s * a / 4.5; }
    return s * pow((a + 0.0992968) / 1.0992968, 2.2222223);
}

// CC3 2.3: monotone cubic Hermite evaluation with linear extrapolation from
// the host-limited end tangents.  `base` is the word index of one curve slot.
fn curve_eval(base: u32, x: f32) -> f32 {
    let count = u32(round(grade_buffer.words[base]));
    if count < 2u { return x; }
    let first = base + 1u;
    let last  = base + 1u + (count - 1u) * 3u;
    if x <  grade_buffer.words[first] {
        return grade_buffer.words[first + 1u]
             + grade_buffer.words[first + 2u] * (x - grade_buffer.words[first]);
    }
    if x >= grade_buffer.words[last] {
        return grade_buffer.words[last + 1u]
             + grade_buffer.words[last + 2u] * (x - grade_buffer.words[last]);
    }
    var segment = 0u;
    for (var i = 0u; i + 1u < count; i = i + 1u) {
        let xi = grade_buffer.words[base + 1u + i * 3u];
        let xn = grade_buffer.words[base + 1u + (i + 1u) * 3u];
        if x >= xi && x < xn { segment = i; }
    }
    let o0 = base + 1u + segment * 3u;
    let o1 = o0 + 3u;
    let x0 = grade_buffer.words[o0];      let y0 = grade_buffer.words[o0 + 1u];
    let m0 = grade_buffer.words[o0 + 2u]; let x1 = grade_buffer.words[o1];
    let y1 = grade_buffer.words[o1 + 1u]; let m1 = grade_buffer.words[o1 + 2u];
    let h = x1 - x0;
    let t = (x - x0) / h;
    let t2 = t * t; let t3 = t2 * t;
    return (2.0*t3 - 3.0*t2 + 1.0) * y0
         + (t3 - 2.0*t2 + t) * h * m0
         + (-2.0*t3 + 3.0*t2) * y1
         + (t3 - t2) * h * m1;
}

// CC3 2.2: ASC CDL slope/offset/power evaluated per channel in `grade709`.
// `base` is the word index of `v0`: v0..v2 slope, v3..v5 offset, v6..v8 power.
//
// The odd extension `sgn(y) * |y| ^ p` replaces ASC CDL's `[0, 1]` clamp so
// recoverable undershoot and over-range highlights survive the node.  `pow`
// requires a non-negative base, so the magnitude is raised and the sign is
// restored afterwards; WGSL `sign(0.0)` is 0, which is exactly `sgn(0) = 0`.
fn apply_wheels_node(base: u32, rgb: vec3<f32>) -> vec3<f32> {
    var result = rgb;
    var input: vec3<f32>;
    for (var channel = 0u; channel < 3u; channel++) {
        let slope = grade_buffer.words[base + channel];
        let offset = grade_buffer.words[base + 3u + channel];
        let power = grade_buffer.words[base + 6u + channel];
        let encoded = grade709_encode(result[channel]);
        if MEASURE_DOMAINS {
            input[channel] = encoded;
        }
        let y = encoded * slope + offset;
        result[channel] = grade709_decode(sign(y) * pow(abs(y), power));
    }
    if MEASURE_DOMAINS {
        count_domain(4u, input, 0.0, 1.0);
    }
    return result;
}

// CC3 2.3: per-channel curves first, then the master curve applied
// identically to all three channels, all inside `grade709`.  `payload_base` is
// the word index of the node's red slot; the four slots are ordered red,
// green, blue, master.
fn apply_curves_node(payload_base: u32, rgb: vec3<f32>) -> vec3<f32> {
    let master = payload_base + 3u * GRADE_CURVE_SLOT_WORDS;
    var encoded = vec3<f32>(
        grade709_encode(rgb.r),
        grade709_encode(rgb.g),
        grade709_encode(rgb.b),
    );
    if MEASURE_DOMAINS {
        count_domain(4u, encoded, -0.2, 1.2);
    }
    for (var channel = 0u; channel < 3u; channel++) {
        let shaped = curve_eval(payload_base + channel * GRADE_CURVE_SLOT_WORDS, encoded[channel]);
        encoded[channel] = curve_eval(master, shaped);
    }
    return vec3<f32>(
        grade709_decode(encoded.r),
        grade709_decode(encoded.g),
        grade709_decode(encoded.b),
    );
}

// CC4 4.1/4.3: one texel of one atlas slot.  Slot `k` occupies
// `z in [z_origin, z_origin + S)` of the shared depth-packed 3D texture at
// binding 3, addressed `x = r`, `y = g`, `z = b`, IRIDAS red-fastest, which is
// exactly the order the parser stores and the host uploads.
//
// `textureLoad` ONLY: hardware filtering is forbidden here (CC4 3.5), and the
// sampler at binding 1 is never used for the atlas.
fn lut_fetch(size: u32, z_origin: u32, index: vec3<u32>) -> vec3<f32> {
    let clamped = min(index, vec3<u32>(size - 1u));
    return textureLoad(
        lut_texture,
        vec3<i32>(i32(clamped.x), i32(clamped.y), i32(z_origin + clamped.z)),
        0,
    ).rgb;
}

// CC4 3.5: tetrahedral interpolation with the contract's EXACT branch
// structure.  All six formulas agree analytically on the shared faces, so the
// tie handling is well defined; the fixed structure is what removes the f32
// association difference that would otherwise let the CPU reference and this
// shader disagree by a ULP at a tie.  No epsilon guard is added.
fn lut_tetrahedral(
    size: u32,
    z_origin: u32,
    dmin: vec3<f32>,
    dmax: vec3<f32>,
    e: vec3<f32>,
) -> vec3<f32> {
    let u = clamp(e, dmin, dmax);
    let t = (u - dmin) / (dmax - dmin);
    let s = t * f32(size - 1u);
    // `u` is clamped into the domain, so `s` is never negative and the u32
    // conversion below is exactly the contract's `min(u32(floor(s)), S - 2)`.
    let i = min(vec3<u32>(floor(s)), vec3<u32>(size - 2u));
    let f = s - vec3<f32>(f32(i.x), f32(i.y), f32(i.z));
    let c000 = lut_fetch(size, z_origin, i + vec3<u32>(0u, 0u, 0u));
    let c100 = lut_fetch(size, z_origin, i + vec3<u32>(1u, 0u, 0u));
    let c010 = lut_fetch(size, z_origin, i + vec3<u32>(0u, 1u, 0u));
    let c110 = lut_fetch(size, z_origin, i + vec3<u32>(1u, 1u, 0u));
    let c001 = lut_fetch(size, z_origin, i + vec3<u32>(0u, 0u, 1u));
    let c101 = lut_fetch(size, z_origin, i + vec3<u32>(1u, 0u, 1u));
    let c011 = lut_fetch(size, z_origin, i + vec3<u32>(0u, 1u, 1u));
    let c111 = lut_fetch(size, z_origin, i + vec3<u32>(1u, 1u, 1u));
    if f.x > f.y {
        if f.y > f.z {
            return c000 + f.x * (c100 - c000) + f.y * (c110 - c100) + f.z * (c111 - c110);
        } else if f.x > f.z {
            return c000 + f.x * (c100 - c000) + f.y * (c111 - c101) + f.z * (c101 - c100);
        } else {
            return c000 + f.x * (c101 - c001) + f.y * (c111 - c101) + f.z * (c001 - c000);
        }
    } else {
        if f.z > f.y {
            return c000 + f.x * (c111 - c011) + f.y * (c011 - c001) + f.z * (c001 - c000);
        } else if f.z > f.x {
            return c000 + f.x * (c111 - c011) + f.y * (c010 - c000) + f.z * (c011 - c010);
        } else {
            return c000 + f.x * (c110 - c010) + f.y * (c010 - c000) + f.z * (c111 - c110);
        }
    }
}

// CC8 R32. These rows match the Core D65 matrices. Both products stay in f32.
fn to_709(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(rgb, vec3<f32>(1.660491, -0.5876411, -0.07284986)),
        dot(rgb, vec3<f32>(-0.12455048, 1.1328999, -0.008349422)),
        dot(rgb, vec3<f32>(-0.018150764, -0.1005789, 1.1187297)),
    );
}

fn to_2020(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(rgb, vec3<f32>(0.6274039, 0.32928303, 0.043313067)),
        dot(rgb, vec3<f32>(0.06909729, 0.9195404, 0.011362315)),
        dot(rgb, vec3<f32>(0.01639144, 0.088013306, 0.89559525)),
    );
}

// CC4 3.5: one `technical_lut` / `creative_look` node.  `values` is the word
// index of `v0`:
//
//   v0  atlas slot, 0..=3      v1  mix, 0..=1        v2  input encoding token
//   v3..v5  domain_min rgb     v6..v8  domain_max rgb
//   v9  lattice edge S         v10 atlas z origin    v11 reserved
//
//   e = ENC(x); u = clamp(e, dmin, dmax); y = tetrahedral(u);
//   z = y + (e - u);           <- out-of-domain delta restoration
//   x' = DEC(z); out = x + (x' - x) * mix   <- mix in LINEAR light
//
// The excursion is restored in the ENCODED domain and the mix happens in
// linear light, so an over-range highlight stays recoverable and `mix = 0` and
// `mix = 1` are the exact endpoints.  No RGB clamp survives this function.
fn apply_lut_node(values: u32, working: vec3<f32>) -> vec3<f32> {
    let mix_amount = grade_buffer.words[values + 1u];
    if mix_amount == 0.0 {
        return working;
    }
    let authored_hdr = grade_buffer.words[values - 1u] > 0.5;
    let convert = authored_hdr != (params.grade_max > 0.0);
    var rgb = working;
    if convert {
        if authored_hdr {
            rgb = to_2020(working);
        } else {
            rgb = to_709(working);
        }
    }
    let encoding = u32(round(grade_buffer.words[values + 2u]));
    let dmin = vec3<f32>(
        grade_buffer.words[values + 3u],
        grade_buffer.words[values + 4u],
        grade_buffer.words[values + 5u],
    );
    let dmax = vec3<f32>(
        grade_buffer.words[values + 6u],
        grade_buffer.words[values + 7u],
        grade_buffer.words[values + 8u],
    );
    let size = u32(round(grade_buffer.words[values + 9u]));
    let z_origin = u32(round(grade_buffer.words[values + 10u]));
    var e = rgb;
    if encoding == 0u {
        e = vec3<f32>(encode_bt709(rgb.r), encode_bt709(rgb.g), encode_bt709(rgb.b));
    } else if encoding == 2u {
        e = vec3<f32>(grade709_encode(rgb.r), grade709_encode(rgb.g), grade709_encode(rgb.b));
    }
    let u = clamp(e, dmin, dmax);
    let y = lut_tetrahedral(size, z_origin, dmin, dmax, e);
    let z = y + (e - u);
    var decoded = z;
    if encoding == 0u {
        decoded = vec3<f32>(
            decode_display709(z.r),
            decode_display709(z.g),
            decode_display709(z.b),
        );
    } else if encoding == 2u {
        decoded = vec3<f32>(grade709_decode(z.r), grade709_decode(z.g), grade709_decode(z.b));
    }
    let mixed = rgb + (decoded - rgb) * mix_amount;
    if convert {
        if authored_hdr {
            return to_709(mixed);
        }
        return to_2020(mixed);
    }
    return mixed;
}

// CC5 2.3: `smoothstep(A, B, x) = t*t*(3 - 2t)`, `t = clamp((x - A)/(B - A), 0, 1)`.
// Written out rather than calling the builtin so the shader and the CPU
// reference transcribe the same three lines of the contract, and so the
// `A == B` case is never reached: every caller guards it.
fn matte_smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// CC5 2.3: one geometric window's weight at `uv`, in the aspect-corrected
// normalized field.  `base` is the matte block's word index; `aspect` is the
// host-supplied output raster aspect from block word 5, never sniffed from
// `textureDimensions`.
fn matte_window_weight(base: u32, index: u32, uv: vec2<f32>, aspect: f32) -> f32 {
    let w = base + MATTE_WINDOW_BASE + index * MATTE_WINDOW_STRIDE;
    let shape = u32(round(grade_buffer.words[w]));
    let cx = grade_buffer.words[w + 1u];
    let cy = grade_buffer.words[w + 2u];
    let hw = grade_buffer.words[w + 3u];
    let hh = grade_buffer.words[w + 4u];
    let cos_t = grade_buffer.words[w + 5u];
    let sin_t = grade_buffer.words[w + 6u];
    let feather = grade_buffer.words[w + 7u];
    let invert = grade_buffer.words[w + 8u];
    var weight = 0.0;
    // CC5 2.3: a degenerate half-extent is not reachable through the edit path
    // or through keyframes, but a hostile or future buffer must not fail the
    // render: the window simply contributes nothing.  No error, no clamp.
    if hw > 0.0 && hh > 0.0 {
        // `d` is the offset from the centre divided by the raster height, so
        // it is isotropic in pixels; `hw * aspect` and `hh` are both half
        // extents in units of raster height, so `n` is dimensionless with the
        // boundary at `|n| = 1`. MO1 N4 G8: this circularity is in LAYER uv —
        // under non-uniform layer scale (per-axis squeeze, fitted stills)
        // the window renders elliptical in output pixels.
        let d = vec2<f32>((uv.x - cx) * aspect, uv.y - cy);
        let q = vec2<f32>(
            d.x * cos_t + d.y * sin_t,
            -d.x * sin_t + d.y * cos_t,
        );
        let n = vec2<f32>(q.x / (hw * aspect), q.y / hh);
        var dist = max(abs(n.x), abs(n.y));
        if shape == 2u {
            dist = sqrt(n.x * n.x + n.y * n.y);
        }
        if feather <= 0.0 {
            // The hard branch is mandatory: `smoothstep` with `A == B` is
            // undefined.
            if dist <= 1.0 {
                weight = 1.0;
            }
        } else {
            // The band straddles the edge, so `1 - w` is the exact complement
            // of the same shape with the same band.
            weight = 1.0 - matte_smoothstep(1.0 - feather, 1.0 + feather, dist);
        }
    }
    if invert >= 0.5 {
        weight = 1.0 - weight;
    }
    return weight;
}

// CC5 2.4: one qualifier band.  `min` rather than a product so the interior is
// exactly 1 and the two shoulders cannot interact.
fn matte_band(v: f32, lo: f32, hi: f32, s: f32) -> f32 {
    if lo > hi {
        // Degenerate resolved band (CC5 2.6): evaluates to 0, no clamp, no
        // reorder, no error.
        return 0.0;
    }
    if s <= 0.0 {
        if lo <= v && v <= hi {
            return 1.0;
        }
        return 0.0;
    }
    return min(
        matte_smoothstep(lo - s, lo, v),
        1.0 - matte_smoothstep(hi, hi + s, v),
    );
}

// CC5 2.4: the HSL qualifier, evaluated on the value ENTERING the node, in the
// CC3 `grade709` encoding, on a local clamped copy.  The clamp never escapes
// this function, so CC1 2.2.5 is preserved.
fn matte_qualifier_weight(base: u32, rgb_in: vec3<f32>) -> f32 {
    let e = vec3<f32>(
        grade709_encode(rgb_in.r),
        grade709_encode(rgb_in.g),
        grade709_encode(rgb_in.b),
    );
    if MEASURE_DOMAINS {
        count_domain(0u, e, 0.0, params.grade_max);
    }
    var c = clamp(e, vec3<f32>(0.0), vec3<f32>(1.0));
    if params.grade_max > 0.0 {
        c = clamp(e, vec3<f32>(0.0), vec3<f32>(params.grade_max)) / params.grade_max;
    }
    let high = max(c.r, max(c.g, c.b));
    let low = min(c.r, min(c.g, c.b));
    let chroma = high - low;
    var sat = 0.0;
    if high > 0.0 {
        sat = chroma / high;
    }
    var luma = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    if params.grade_max > 0.0 {
        luma = 0.2627 * c.r + 0.6780 * c.g + 0.0593 * c.b;
    }
    let hue_center = grade_buffer.words[base + 6u];
    let hue_width = grade_buffer.words[base + 7u];
    let hue_softness = grade_buffer.words[base + 8u];
    // CC5 2.4 achromatic rule: a 180 degree half-width disables the hue leg
    // entirely, achromatic pixels included; otherwise an undefined hue is
    // excluded.  It is a numeric test, not a special-cased flag.
    var hue_weight = 1.0;
    if hue_width < 180.0 {
        if chroma == 0.0 {
            hue_weight = 0.0;
        } else {
            // Ties take the first matching branch in this written order, so
            // both implementations agree.
            var hue = 0.0;
            if high == c.r {
                let k = (c.g - c.b) / chroma;
                hue = 60.0 * (k - 6.0 * floor(k / 6.0));
            } else if high == c.g {
                hue = 60.0 * ((c.b - c.r) / chroma + 2.0);
            } else {
                hue = 60.0 * ((c.r - c.g) / chroma + 4.0);
            }
            var dh = abs(hue - hue_center);
            dh = min(dh, 360.0 - dh);
            if hue_softness <= 0.0 {
                if dh <= hue_width {
                    hue_weight = 1.0;
                } else {
                    hue_weight = 0.0;
                }
            } else {
                hue_weight = 1.0 - matte_smoothstep(hue_width, hue_width + hue_softness, dh);
            }
        }
    }
    return hue_weight
        * matte_band(
            sat,
            grade_buffer.words[base + 9u],
            grade_buffer.words[base + 10u],
            grade_buffer.words[base + 11u],
        )
        * matte_band(
            luma,
            grade_buffer.words[base + 12u],
            grade_buffer.words[base + 13u],
            grade_buffer.words[base + 14u],
        );
}

fn path_point(base: u32, index: u32) -> vec2<f32> {
    let word = base + 5u + index * 2u;
    return vec2<f32>(grade_buffer.words[word], grade_buffer.words[word + 1u]);
}

fn motion_row(base: u32) -> vec3<f32> {
    return vec3<f32>(
        grade_buffer.words[base],
        grade_buffer.words[base + 1u],
        grade_buffer.words[base + 2u],
    );
}

fn mask_source(base: u32, placed: vec2<f32>) -> vec3<f32> {
    let point = vec3<f32>(placed, 1.0);
    let depth = dot(motion_row(base + 7u), point);
    if depth <= 0.000001 {
        return vec3<f32>(0.0);
    }
    let across = dot(motion_row(base + 1u), point);
    let down = dot(motion_row(base + 4u), point);
    return vec3<f32>(across / depth, down / depth, 1.0);
}

fn path_coverage(base: u32, local: vec2<f32>, feather: f32) -> f32 {
    let words = arrayLength(&grade_buffer.words);
    if base == 0u || base + 5u > words {
        return 0.0;
    }
    let low = vec2<f32>(grade_buffer.words[base + 1u], grade_buffer.words[base + 2u]);
    let high = vec2<f32>(grade_buffer.words[base + 3u], grade_buffer.words[base + 4u]);
    if any(local < low) || any(local > high) {
        return 0.0;
    }
    let count = u32(round(grade_buffer.words[base]));
    if count == 0u || count > (words - base - 5u) / 2u {
        return 0.0;
    }
    var inside = false;
    var nearest = 1e30;
    var a = path_point(base, count - 1u);
    for (var index = 0u; index < count; index++) {
        let b = path_point(base, index);
        if (a.y > local.y) != (b.y > local.y)
            && local.x < a.x + (b.x - a.x) * (local.y - a.y) / (b.y - a.y) {
            inside = !inside;
        }
        if feather > 0.00001 {
            let edge = b - a;
            let offset = local - a;
            let along = clamp(dot(offset, edge) / max(dot(edge, edge), 1e-12), 0.0, 1.0);
            let away = offset - edge * along;
            nearest = min(nearest, dot(away, away));
        }
        a = b;
    }
    if !inside {
        return 0.0;
    }
    if feather <= 0.00001 {
        return 1.0;
    }
    return smoothstep(0.0, feather, sqrt(nearest));
}

// CC5 2.5: the resolved coverage of one node's matte block.
//
// `max` / `min` are exact at 0 and 1 and idempotent, so the affected set is
// exactly the union or the intersection of the shapes.
fn matte_coverage(base: u32, uv: vec2<f32>, rgb_in: vec3<f32>) -> f32 {
    let window_count = u32(round(grade_buffer.words[base]));
    let combine = u32(round(grade_buffer.words[base + 1u]));
    let qualifier_enabled = grade_buffer.words[base + 2u];
    let invert = grade_buffer.words[base + 3u];
    let mix_amount = grade_buffer.words[base + 4u];
    let aspect = grade_buffer.words[base + 5u];
    var windows = 1.0;
    if window_count > 0u {
        if combine == 1u {
            windows = 1.0;
            for (var j = 0u; j < window_count; j++) {
                windows = min(windows, matte_window_weight(base, j, uv, aspect));
            }
        } else {
            windows = 0.0;
            for (var j = 0u; j < window_count; j++) {
                windows = max(windows, matte_window_weight(base, j, uv, aspect));
            }
        }
    }
    var qualifier = 1.0;
    if qualifier_enabled >= 0.5 {
        qualifier = matte_qualifier_weight(base, rgb_in);
    }
    var m = windows * qualifier;
    if invert >= 0.5 {
        m = 1.0 - m;
    }
    return m * mix_amount;
}

// CC3 3.1 / CC4 4.2: one node's transform, dispatched by storage tag.  An
// unrecognized kind stays the identity, so a host that writes a tag this
// shader does not know cannot silently apply the wrong maths.
fn apply_node_kind(kind: u32, base: u32, values: u32, rgb: vec3<f32>) -> vec3<f32> {
    if kind == 1u {
        return apply_primary_node(rgb, values);
    } else if kind == 2u {
        return apply_wheels_node(values, rgb);
    } else if kind == 3u {
        return apply_curves_node(u32(round(grade_buffer.words[base + 1u])), rgb);
    } else if kind == 4u {
        // CC4 4.2: `technical_lut`.
        return apply_lut_node(values, rgb);
    } else if kind == 5u {
        // CC4 4.2: `creative_look`.  The two kinds are mathematically
        // identical and differ only in stage, role, and mix bounds, all of
        // which the host resolved before the record was written.
        return apply_lut_node(values, rgb);
    }
    return rgb;
}

// CC3 3.1: one ordered node stack executed in serialized `clip.effects` order.
// The renderer must not flatten, reorder, or merge nodes, and no RGB clamp
// occurs between them.  Inactive nodes are never written to the buffer
// (CC3 3.3); the `bypass` word is still honoured so a stale buffer cannot
// silently apply a bypassed node.
fn apply_color_nodes(input_rgb: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    var corrected = input_rgb;
    for (var index = 0u; index < grade_buffer.header.x; index++) {
        let base = index * GRADE_NODE_STRIDE;
        if grade_buffer.words[base + 2u] >= 1.0 {
            continue;
        }
        if MEASURE_DOMAINS {
            domain_base = 1u + index * 8u;
        }
        let kind = u32(round(grade_buffer.words[base]));
        let values = base + GRADE_NODE_VALUES;
        let matte_base = u32(round(grade_buffer.words[base + GRADE_NODE_MATTE_OFFSET]));
        if matte_base == 0u {
            // CC5 2.5.4, normative and NOT an optimization: a node without an
            // active matte must not take the blend at all, because
            // `x + (y - x) * 1.0` is not bit-identical to `y` in f32.  This is
            // the CC4 path, untouched, and it is what makes "a pre-CC5 project
            // renders bit-identically" provable rather than approximate.
            corrected = apply_node_kind(kind, base, values, corrected);
        } else {
            // CC5 2.4: the qualifier reads the value ENTERING this node.
            let m = matte_coverage(matte_base, uv, corrected);
            if index + 1u == grade_buffer.header.w {
                matte_debug_coverage = m;
            }
            if m == 0.0 {
                // CC5 2.5.5, normative and NOT an optimization: at exactly
                // zero coverage the transform must not be blended in.
                // `x + (node(x) - x) * 0.0` maps `-0.0` to `+0.0` and maps any
                // `x` to NaN whenever `node(x)` is non-finite, which CC1
                // 2.2.5's no-clamp rule makes reachable on over-range input.
            } else {
                let node = apply_node_kind(kind, base, values, corrected);
                corrected = corrected + (node - corrected) * m;
            }
        }
        if params.grade_max > 0.0 && non_finite(corrected) {
            return corrected;
        }
    }
    return corrected;
}

// MO2 R9: extended-domain Screen/Overlay keep excursions as residuals.
fn blend_channel(mode: u32, s: f32, d: f32) -> f32 {
    let cs = clamp(s, 0.0, 1.0);
    let cd = clamp(d, 0.0, 1.0);
    let residual = (s - cs) + (d - cd);
    switch mode {
        case 1u: { return s * d; }
        case 2u: { return 1.0 - (1.0 - cs) * (1.0 - cd) + residual; }
        case 3u: {
            if cd <= 0.5 {
                return 2.0 * cs * cd + residual;
            }
            return 1.0 - 2.0 * (1.0 - cs) * (1.0 - cd) + residual;
        }
        case 4u: { return min(s, d); }
        case 5u: { return max(s, d); }
        case 6u: { return s + d; }
        default: { return s; }
    }
}

// MO2 R10: non-finite (exponent all ones), tested on the bits so min/max
// or fast-math folding cannot erase it.
fn non_finite(value: vec3<f32>) -> bool {
    let bits = bitcast<vec3<u32>>(value) & vec3<u32>(0x7f800000u);
    return any(bits == vec3<u32>(0x7f800000u));
}

// MO2 R10 (ME12): f32 → f16 round-to-nearest-even, returned as the exact
// f32 of that f16, so the target's own store conversion (whose rounding
// Vulkan and WGSL leave unspecified) has nothing left to round. Integer
// bits only build exact powers of two: `value · 2^(10−e)` and the product
// back are exact, and `round` ties to even. `e` is the f16 exponent,
// floored at −14 so subnormals share the 2^−24 quantum; f32 zero and
// subnormals round to a signed zero. A magnitude that rounds past 65504
// (from 65520, the midpoint above it, up) returns ±inf; below 65520 it
// rounds to at most 65504. NaN and ±inf fall through (callers bit-check
// the unrounded value).
fn f16_rte(value: vec3<f32>) -> vec3<f32> {
    let biased = vec3<i32>((bitcast<vec3<u32>>(value) >> vec3<u32>(23u)) & vec3<u32>(0xffu));
    let exponent = max(biased - vec3<i32>(127), vec3<i32>(-14));
    let quantum = bitcast<vec3<f32>>(vec3<u32>(exponent + vec3<i32>(117)) << vec3<u32>(23u));
    let inverse = bitcast<vec3<f32>>(vec3<u32>(vec3<i32>(137) - exponent) << vec3<u32>(23u));
    let rounded = round(value * inverse) * quantum;
    let sign = bitcast<vec3<u32>>(value) & vec3<u32>(0x80000000u);
    let infinity = bitcast<vec3<f32>>(sign | vec3<u32>(0x7f800000u));
    return select(rounded, infinity, abs(rounded) > vec3<f32>(65504.0));
}

// MO2 R13: the opaque Push backdrop samples `D0(x - q)` where that lands in
// the raster and unshifted `D0(x)` elsewhere. MO3: inside a composite shot it
// keeps the transparency of what it moves.
fn push_backdrop(position: vec2<f32>, transparent: bool) -> vec4<f32> {
    let dimensions = vec2<f32>(textureDimensions(accumulator));
    let screen = position / dimensions;
    var shift = vec2<f32>(params.coverage_edge, 0.0);
    if params.coverage_axis > 0.5 {
        shift = vec2<f32>(0.0, params.coverage_edge);
    }
    let source = screen - shift;
    let unshifted = textureLoad(accumulator, vec2<i32>(position), 0);
    let shifted = textureSampleLevel(accumulator, accumulator_sampler, source, 0.0);
    let inside = all(source >= vec2<f32>(0.0)) && all(source < vec2<f32>(1.0));
    let moved = select(unshifted, shifted, inside);
    return vec4<f32>(moved.rgb, select(1.0, moved.a, transparent));
}

// How far a premultiplied texel is there, from its cover or its light.
fn presence(texel: vec4<f32>) -> f32 {
    return max(texel.a, min(max(texel.r, max(texel.g, texel.b)), 1.0));
}

// MO3: a layer that reads what lies below it, inside a composite shot. A
// layer with a picture of its own blends only as far as the backdrop is there;
// an adjustment's picture is the backdrop, so it blends whole. The result is
// premultiplied and stored as it is. Over an opaque backdrop this is the
// ordinary composite below, to the bit.
//
// Light that covers nothing, as a glow leaves around a layer, is there as far
// as it is bright. Where only light lies below, it is what the layer meets, as
// it would be over black.
fn blend_transparent(
    mode: u32,
    source: vec3<f32>,
    alpha: f32,
    copy_alpha: f32,
    light: f32,
    replaces: bool,
    lit_below: bool,
    backdrop: vec4<f32>,
) -> vec4<f32> {
    var under = backdrop.a;
    if lit_below {
        under = presence(backdrop);
    }
    var below = vec3<f32>(0.0);
    if under > 0.0 {
        below = backdrop.rgb / under;
    }
    var blended = vec3<f32>(
        blend_channel(mode, source.r, below.r),
        blend_channel(mode, source.g, below.g),
        blend_channel(mode, source.b, below.b),
    );
    if under < 1.0 && !replaces {
        blended = mix(source, blended, under);
    }
    // How much of what lies below has cover, and is not light alone.
    var covered = 1.0;
    if under > backdrop.a {
        covered = backdrop.a / under;
    }
    if mode == 5u && covered < 1.0 && !replaces {
        blended = mix(max(source, backdrop.rgb), blended, covered);
    }
    var composite = alpha * blended + (1.0 - alpha) * backdrop.rgb;
    var coverage = alpha + (1.0 - alpha) * backdrop.a;
    if light > 0.0 {
        let covers = alpha * (1.0 - light);
        if mode == 8u {
            composite = alpha * source + (1.0 - covers) * backdrop.rgb;
        }
        coverage = covers + (1.0 - covers) * backdrop.a;
    }
    if replaces {
        var copy = blended * copy_alpha;
        let share = (1.0 - light) * covered;
        if share < 1.0 {
            let whole = source * copy_alpha;
            let on_black = vec3<f32>(
                blend_channel(mode, whole.r, backdrop.r),
                blend_channel(mode, whole.g, backdrop.g),
                blend_channel(mode, whole.b, backdrop.b),
            );
            copy = mix(on_black, copy, share);
        }
        composite = alpha * copy + (1.0 - alpha) * backdrop.rgb;
        coverage = alpha * copy_alpha * (1.0 - light) + (1.0 - alpha) * backdrop.a;
    }
    let stored = f16_rte(composite);
    if non_finite(source) || non_finite(backdrop.rgb) || non_finite(blended)
        || non_finite(vec3<f32>(alpha, coverage, backdrop.a)) || non_finite(composite)
        || any(abs(stored) > vec3<f32>(65504.0)) {
        atomicStore(&validity[0], 1u);
    }
    return vec4<f32>(stored, f16_rte(vec3<f32>(coverage)).x);
}

// MO5: how much of a layer its track matte leaves at a pixel. Brightness is
// the display-coded luma of the matte's colour, and counts only as far as the
// matte is there.
fn track_matte(position: vec2<f32>, by_luma: bool, invert: bool, lit: bool) -> f32 {
    // An empty matte is one clear texel, so stay inside the picture that is bound.
    let last = vec2<i32>(textureDimensions(matte_texture)) - vec2<i32>(1);
    let texel = textureLoad(matte_texture, clamp(vec2<i32>(position), vec2<i32>(0), last), 0);
    var kept = clamp(texel.a, 0.0, 1.0);
    if by_luma && lit {
        kept = max(kept, clamp(max(texel.r, max(texel.g, texel.b)), 0.0, 1.0));
    }
    if by_luma && kept > 0.0 {
        let color = texel.rgb / select(texel.a, max(texel.a, kept), lit);
        let coded = clamp(
            vec3<f32>(encode_bt709(color.r), encode_bt709(color.g), encode_bt709(color.b)),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        kept *= dot(coded, vec3<f32>(0.2126, 0.7152, 0.0722));
    }
    return select(kept, 1.0 - kept, invert);
}

// Take a lit screen out of a scene-linear pixel: what is left of its colour,
// and in `a` how much of the picture is there.  Light adds, so the screen's
// share is measured and subtracted in linear light, whatever the screen's own
// brightness is at that pixel.
//
// A pixel that is all screen is transparent black.  Colours are turned so `x`
// is the channel the screen is lit in.
fn screen_key(color: vec3<f32>) -> vec4<f32> {
    // `min` and `max` can swallow a NaN, which the final check must still see.
    if non_finite(color) {
        return vec4<f32>(color, 1.0);
    }
    let key = vec3<f32>(
        decode_bt709(params.key_red),
        decode_bt709(params.key_green),
        decode_bt709(params.key_blue),
    );
    let red = key.r > key.g && key.r >= key.b;
    let blue = !red && key.b > key.g;
    var screen = key.gbr;
    var c = color.gbr;
    if red {
        screen = key;
        c = color;
    } else if blue {
        screen = key.brg;
        c = color.brg;
    }
    let screen_low = min(screen.y, screen.z);
    let screen_high = max(screen.y, screen.z);
    let strength = screen.x - (screen_low + screen_high) * 0.5;
    // A grey has no channel of its own to key by.
    if strength <= 0.02 {
        return vec4<f32>(color, 1.0);
    }

    // Only a pixel that is more the screen's colour than both others holds any
    // of it, so skin, yellow and every warm colour stay whole.  Past that the
    // other two count by their mean, which reads a mixture of screen and skin
    // closer to the truth than the larger one does.
    let low = min(c.y, c.z);
    let high = max(c.y, c.z);
    let over = c.x - high;
    let trust = clamp(over / (0.3 * strength), 0.0, 1.0);
    let light = clamp((over + trust * (high - low) * 0.5) / strength, 0.0, 1.0);
    let kept = 1.0 - light;
    let band = max((1.0 - params.key_screen_removal) * params.key_screen_softness, 0.0001);
    let alpha = clamp((kept - params.key_screen_removal) / band, 0.0, 1.0);
    if alpha <= 0.0 {
        return vec4<f32>(0.0);
    }
    if light > 0.0 {
        // The less of a pixel is left, the more its noise counts, and a screen
        // brighter than the picked colour leaves light behind.  So what is
        // recovered stays between nothing and white, or as far past them as the
        // pixel itself is.
        let dark = min(c, vec3<f32>(0.0));
        let bright = max(1.0, max(c.x, max(c.y, c.z)));
        c = clamp((c - light * screen) / max(alpha, kept), dark, vec3<f32>(bright));
    }

    // Screen light that fell on the subject: whatever the main channel has
    // beyond a point between the other two.  A colour far past it with no
    // screen behind it is the subject's own, such as a yellow shirt.
    let clean_low = min(c.y, c.z);
    let clean_high = max(c.y, c.z);
    let limit = mix(clean_low, clean_high, params.key_screen_balance);
    if c.x > limit {
        let vivid = (c.x - (clean_low + clean_high) * 0.5) / strength;
        let own_color = smoothstep(0.2, 0.35, vivid) * (1.0 - min(light * 10.0, 1.0));
        let screen_limit = mix(screen_low, screen_high, params.key_screen_balance);
        let fell = (c.x - limit) / max(screen.x - screen_limit, 0.02);
        let taken = fell * params.key_screen_spill * (1.0 - own_color);
        c = max(c - taken * screen, min(c, vec3<f32>(0.0)));
    }
    if red {
        return vec4<f32>(c, alpha);
    } else if blue {
        return vec4<f32>(c.yzx, alpha);
    }
    return vec4<f32>(c.zxy, alpha);
}

fn unpremultiply(rgb: vec3<f32>, there: f32) -> vec3<f32> {
    if non_finite(rgb) { return rgb; }
    if !(there > 0.0) { return vec3<f32>(0.0); }
    let straight = rgb / there;
    if params.grade_max == 0.0 {
        return clamp(straight, vec3<f32>(-65504.0), vec3<f32>(65504.0));
    }
    return straight;
}

fn normal_sdr(output_linear: vec3<f32>, alpha: f32, lit: bool, light: f32) -> vec4<f32> {
    // MO2 R10 (ME11): every layer flags on write. Over a stored (finite,
    // in-range) target, a finite in-range source stays in range, so a
    // `Normal` layer flags a non-finite source or alpha, or an over-f16
    // source the fixed-function over would blend (ME10).
    if non_finite(output_linear) || non_finite(vec3<f32>(alpha))
        || (alpha > 0.0 && any(abs(output_linear) > vec3<f32>(65504.0))) {
        atomicStore(&validity[0], 1u);
    }
    if lit {
        return vec4<f32>(output_linear * alpha, alpha * (1.0 - light));
    }
    return vec4<f32>(output_linear, alpha);
}

@fragment
fn linear_over(input: VertexOutput) -> @location(0) vec4<f32> {
    let sampled = textureSample(layer_texture, layer_sampler, input.uv);
    if non_finite(vec3<f32>(sampled.a)) {
        atomicStore(&validity[0], 1u);
    }
    var rgb = sampled.rgb;
    if params.input_linear > 1.5 {
        rgb = unpremultiply(rgb, sampled.a);
    }
    return normal_sdr(rgb, clamp(sampled.a * params.opacity, 0.0, 1.0), false, 0.0);
}

@fragment
fn fragment_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let word = u32(round(params.blend_mode));
    let mode = word & 15u;
    // MO3: inside a composite shot what lies below may be transparent, and an
    // adjustment replaces it instead of covering it.
    let transparent_below = (word & 16u) != 0u;
    let replaces_below = (word & 32u) != 0u;
    if mode == 7u {
        return push_backdrop(input.position.xy, transparent_below);
    }
    var sample_uv = input.uv;
    // Shapes already include the crop in their screen-to-source rows.
    if params.reframe_aspect > 0.0 && !is_shape() {
        let dimensions = vec2<f32>(textureDimensions(layer_texture));
        let source_aspect = dimensions.x / max(dimensions.y, 1.0);
        if source_aspect > params.reframe_aspect {
            let visible_width = params.reframe_aspect / source_aspect;
            let left = clamp(
                params.reframe_focus_x - visible_width * 0.5,
                0.0,
                1.0 - visible_width,
            );
            sample_uv.x = left + input.uv.x * visible_width;
        } else if source_aspect < params.reframe_aspect {
            let visible_height = source_aspect / params.reframe_aspect;
            let top = clamp(
                params.reframe_focus_y - visible_height * 0.5,
                0.0,
                1.0 - visible_height,
            );
            sample_uv.y = top + input.uv.y * visible_height;
        }
    }
    var sampled = textureSample(layer_texture, layer_sampler, sample_uv);
    if is_shape() {
        let pin_size = vec2<f32>(params.pin_width, params.pin_height);
        sampled = shape_color(select(input.position.xy, input.uv * pin_size, pinned()), pinned());
    }
    // MO2 R10 (ME11): the sampled alpha's bits, before clamp, fade or mask
    // can erase a NaN/±inf.
    if non_finite(vec3<f32>(sampled.a)) || (params.grade_max > 0.0 && non_finite(sampled.rgb)) {
        atomicStore(&validity[0], 1u);
    }
    // How far the picture is there. Light that covers nothing, as a glow around
    // a layer, is there as far as it is bright, and `light` is its part.
    let lit = (word & 512u) != 0u;
    let by_screen = params.key_threshold >= 0.0 && params.key_method > 0.5;
    var there = sampled.a;
    var linear_rgb = sampled.rgb;
    if params.input_linear > 1.5 {
        // MO3: a composite shot's picture is premultiplied; grade its colour.
        // Dividing by a stored alpha can step past what a frame can hold even
        // though both numbers were fine. Only SDR bounds it before grading.
        if lit {
            there = presence(sampled);
            // A clear halo can contain only negative RGB after a grade.
            // Preserve it for Normal and for any grade before a screen key.
            // Other keyed blends measure the resulting light below.
            if there == 0.0 && (by_screen || mode == 0u || mode == 8u) {
                there = presence(vec4<f32>(-sampled.rgb, 0.0));
            }
        }
        linear_rgb = unpremultiply(sampled.rgb, there);
    } else if params.input_linear <= 0.5 {
        linear_rgb = vec3<f32>(
            decode_bt709(sampled.r),
            decode_bt709(sampled.g),
            decode_bt709(sampled.b),
        );
    }
    matte_debug_coverage = 0.0;
    if grade_buffer.header.x > 0u {
        linear_rgb = apply_color_nodes(linear_rgb, input.uv);
        if params.grade_max > 0.0 && non_finite(linear_rgb) {
            atomicStore(&validity[0], 1u);
        }
    }
    // CC5 3.3: the matte-debug return happens immediately after the node
    // stack, BEFORE the legacy stage, the key, the fade, the crop, and the
    // mask, so nothing downstream perturbs the coverage; alpha is forced to 1
    // so a CC2 measurement cannot discard it.
    if grade_buffer.header.w > 0u && grade_buffer.header.w < KEY_VIEW {
        let coverage = matte_debug_coverage;
        return vec4<f32>(coverage, coverage, coverage, 1.0);
    }
    var output_linear = linear_rgb;
    var alpha = clamp(there * params.opacity, 0.0, 1.0);
    var light = 0.0;
    if lit && there > 0.0 {
        light = 1.0 - clamp(sampled.a / there, 0.0, 1.0);
    }
    // MO3: how much of the graded copy is there at all, apart from how
    // strongly it replaces what lies below.
    var copy_alpha = 1.0;
    if replaces_below {
        copy_alpha = clamp(there, 0.0, 1.0);
        alpha = clamp(params.opacity, 0.0, 1.0);
    }
    if params.legacy_stage_active > 0.5 {
        var rgb = vec3<f32>(
            encode_bt709(linear_rgb.r),
            encode_bt709(linear_rgb.g),
            encode_bt709(linear_rgb.b),
        );
        // `color_grade` is canonicalised to `primary_correction` before an
        // effect reaches live project state, so its display-coded exposure,
        // temperature, and tint block is unreachable and was removed. The
        // `exposure`, `temperature`, and `tint` uniform slots are retained so
        // the 48-float `LayerParams` ABI stays byte-identical.
        rgb += vec3<f32>(params.brightness);
        rgb = (rgb - vec3<f32>(0.5)) * params.contrast + vec3<f32>(0.5);
        let luminance = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        rgb = mix(vec3<f32>(luminance), rgb, params.saturation);
        let pre_lut = rgb;
        let preset = u32(round(params.lut_preset));
        if preset == 1u {
            rgb = (rgb - vec3<f32>(0.5)) * 1.08 + vec3<f32>(0.54, 0.50, 0.46);
        } else if preset == 2u {
            rgb = (rgb - vec3<f32>(0.5)) * 1.12 + vec3<f32>(0.46, 0.50, 0.55);
        } else if preset == 3u {
            let mono = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
            rgb = vec3<f32>(mono);
        } else if preset == 4u {
            let bleach_luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
            rgb = mix(vec3<f32>(bleach_luma), rgb, 0.35);
            rgb = (rgb - vec3<f32>(0.5)) * 1.35 + vec3<f32>(0.5);
        }
        rgb = mix(pre_lut, rgb, params.lut_intensity);
        if params.external_lut_enabled > 0.5 {
            let lut_rgb = sample_external_lut(rgb);
            rgb = mix(rgb, lut_rgb, params.external_lut_intensity);
        }
        // Legacy display compatibility retains its established display-space
        // clamp. It is outside the managed primary sequence.
        rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        output_linear = vec3<f32>(
            decode_bt709(rgb.r),
            decode_bt709(rgb.g),
            decode_bt709(rgb.b),
        );
    }
    // CC1 2.2.4: alpha and keying are independent of colour correction, and
    // 2.2.5: no colour stage clamps RGB.  The key distance therefore uses a
    // LOCAL display-coded copy of the working value, while the colour that
    // continues down the pipeline is never clamped.  This runs whether or not
    // a legacy display stage is active, and after it so a legacy + key stack
    // keeps its established behaviour.
    // How much of the picture a lit screen leaves.  A fade covers what lies
    // below with the picture, not with the hole the screen leaves in it.
    var present = 1.0;
    if by_screen {
        let keyed = screen_key(output_linear);
        if grade_buffer.header.w == KEY_VIEW {
            return vec4<f32>(vec3<f32>(keyed.a), 1.0);
        }
        output_linear = keyed.rgb;
        alpha *= keyed.a;
        present = keyed.a * clamp(there, 0.0, 1.0);
    } else if params.key_threshold >= 0.0 {
        // Only the distance uses the clamped copy: the key colour is a
        // display-coded 0..1 triple, so comparing against an over-range value
        // would report a distance the operator cannot reason about.
        let key_rgb = clamp(
            vec3<f32>(
                encode_bt709(output_linear.r),
                encode_bt709(output_linear.g),
                encode_bt709(output_linear.b),
            ),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        let key_color = vec3<f32>(params.key_red, params.key_green, params.key_blue);
        let distance = length(key_rgb - key_color) / 1.7320508;
        let key_alpha = smoothstep(
            max(0.0, params.key_threshold - params.key_softness),
            min(1.0, params.key_threshold + params.key_softness + 0.00001),
            distance,
        );
        if grade_buffer.header.w == KEY_VIEW {
            return vec4<f32>(vec3<f32>(key_alpha), 1.0);
        }
        alpha *= key_alpha;
        // Spill suppression keeps its established DISPLAY-CODED strength:
        // moving the dominance to linear light would silently restrengthen
        // every keyed project that was graded before CC1.  The encode here is
        // the sign-preserving, UNCLAMPED one, so no value is crushed.
        //
        // A fully kept pixel (`key_alpha == 1`) has no suppression to apply,
        // so it skips the round trip entirely and stays bit-identical; a fully
        // keyed pixel is already alpha 0.  Only edge pixels pay the transfer
        // round trip, and they get exactly the pre-CC1 amount.
        if key_alpha < 1.0 {
            let spill_r = encode_bt709(output_linear.r);
            let spill_g = encode_bt709(output_linear.g);
            let spill_b = encode_bt709(output_linear.b);
            let key_dominance = max(0.0, spill_g - max(spill_r, spill_b));
            let suppressed = spill_g - key_dominance * params.key_spill * (1.0 - key_alpha);
            output_linear.g = decode_bt709(suppressed);
        }
    }
    if params.fade_mix > 0.0 {
        var dip = vec3<f32>(params.fade_white);
        if replaces_below || by_screen {
            // The copied picture or keyed subject keeps its own coverage.
            // Fade its light without filling the space around it.
            dip *= 1.0 - light;
        } else {
            // A picture dips over its whole rectangle, including the glow.
            if light > 0.0 {
                output_linear *= mix(there, 1.0, 1.0 - light);
            }
            light = 0.0;
        }
        output_linear = mix(output_linear, dip, params.fade_mix);
        alpha = present;
    }
    // Normal blends the signed premultiplied colour directly. Other modes
    // use the brightness after grading and fading, even where a highlight
    // has only just become brighter than the surface underneath it.
    if by_screen && lit && mode != 0u && mode != 8u && !non_finite(output_linear) {
        let cover = present * (1.0 - light);
        let colour = output_linear * present;
        let strength = presence(vec4<f32>(colour, cover));
        alpha = strength * select(params.opacity, 1.0, params.fade_mix > 0.0);
        light = 0.0;
        output_linear = vec3<f32>(0.0);
        if strength > 0.0 {
            light = 1.0 - cover / strength;
            output_linear = colour / strength;
        }
    }
    if present <= 0.0 && !non_finite(output_linear) {
        output_linear = vec3<f32>(0.0);
    }
    // MO2 ME8: a rasterized centre on the quad edge interpolates uv a few
    // ulps outside [0, 1]; the crop tests the uv the rasterizer meant.
    let crop_uv = clamp(input.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    if crop_uv.x < params.crop_left
        || crop_uv.x > 1.0 - params.crop_right
        || crop_uv.y < params.crop_top
        || crop_uv.y > 1.0 - params.crop_bottom {
        alpha = 0.0;
    }
    if params.mask_shape > 0.5 {
        let half_size = max(
            vec2<f32>(params.mask_width, params.mask_height) * 0.5,
            vec2<f32>(0.00001),
        );
        var local = (input.uv - vec2<f32>(params.mask_center_x, params.mask_center_y))
            / half_size;
        var block = u32(round(params.mask_block));
        var on_plane = 1.0;
        if block > 0u && block + MASK_MOTION_WORDS <= arrayLength(&grade_buffer.words) {
            if grade_buffer.words[block] < 0.0 {
                let source = mask_source(block, local);
                local = source.xy;
                on_plane = source.z;
                block += MASK_MOTION_WORDS;
            }
        }
        let normalized = abs(local);
        var distance = max(normalized.x, normalized.y);
        if params.mask_shape > 1.5 {
            distance = length(normalized);
        }
        let feather = params.mask_feather * 0.5;
        var mask_alpha = 1.0 - smoothstep(max(0.0, 1.0 - feather), 1.0, distance);
        if feather <= 0.00001 {
            mask_alpha = select(0.0, 1.0, distance <= 1.0);
        }
        if params.mask_shape > 2.5 {
            mask_alpha = path_coverage(block, local, feather);
        }
        mask_alpha *= on_plane;
        if params.mask_invert > 0.5 {
            mask_alpha = 1.0 - mask_alpha;
        }
        if grade_buffer.header.w == MASK_VIEW {
            return vec4<f32>(vec3<f32>(mask_alpha), 1.0);
        }
        alpha *= mask_alpha;
    } else if params.mask_block > 0.5 {
        // The windows are evaluated exactly as a colour node's are; the block
        // carries no qualifier, so the colour passed here is never read.
        // A blur can extend the source past its edges. Read the windows
        // in the original picture's coordinates, excluding those margins.
        let center = vec2<f32>(params.mask_center_x, params.mask_center_y);
        let size = vec2<f32>(params.mask_width, params.mask_height);
        let mask_alpha = matte_coverage(
            u32(round(params.mask_block)),
            (input.uv - center) / size + vec2<f32>(0.5),
            vec3<f32>(0.0),
        );
        if grade_buffer.header.w == MASK_VIEW {
            return vec4<f32>(vec3<f32>(mask_alpha), 1.0);
        }
        alpha *= mask_alpha;
    }
    // MO2 R21: output-space coverage, alpha-multiplied, at the exact pixel
    // centre against the host's pixel-centre edge (ME8).
    if params.coverage_on > 0.5 {
        var coord = input.position.x;
        if params.coverage_axis > 0.5 {
            coord = input.position.y;
        }
        var keep = coord >= params.coverage_edge;
        if params.coverage_on < 1.5 {
            keep = coord < params.coverage_edge;
        }
        alpha *= select(0.0, 1.0, keep);
    }
    if (word & 64u) != 0u {
        alpha *= track_matte(
            input.position.xy,
            (word & 128u) != 0u,
            (word & 256u) != 0u,
            (word & 1024u) != 0u,
        );
    }
    if mode == 0u {
        // A first layer over black or transparent can finish blending here.
        // This also covers each intermediate canvas of a picture effect.
        if params.grade_max > 0.0 {
            let stored = f16_rte(output_linear * alpha);
            let coverage = select(1.0, alpha * (1.0 - light), transparent_below);
            if non_finite(output_linear) || non_finite(stored)
                || non_finite(vec3<f32>(alpha, coverage, light)) {
                atomicStore(&validity[0], 1u);
            }
            return vec4<f32>(stored, f16_rte(vec3<f32>(coverage)).x);
        }
        return normal_sdr(output_linear, alpha, lit, light);
    }
    // MO2 R9/R9b (ME10): composite the over here and emit it opaque, so the
    // fixed-function blend stores `stored` unchanged (8 blends `Normal`).
    let backdrop = textureLoad(accumulator, vec2<i32>(input.position.xy), 0);
    if transparent_below {
        return blend_transparent(
            mode,
            output_linear,
            alpha,
            copy_alpha,
            light,
            replaces_below,
            (word & 2048u) != 0u,
            backdrop,
        );
    }
    let below = backdrop.rgb;
    let blended = vec3<f32>(
        blend_channel(mode, output_linear.r, below.r),
        blend_channel(mode, output_linear.g, below.g),
        blend_channel(mode, output_linear.b, below.b),
    );
    // MO2 R10: operands and intermediates must be finite (checked before
    // min/max can erase them); magnitude only on the value stored, which is
    // rounded to f16 here (ME12) so the α = 1 store below is exact.
    var composite = alpha * blended + (1.0 - alpha) * below;
    if light > 0.0 && mode == 8u {
        // Cover hides what is below and light adds to it. Any other mode takes
        // the layer and its light as one picture.
        composite = alpha * output_linear + (1.0 - alpha * (1.0 - light)) * below;
    }
    let stored = f16_rte(composite);
    if non_finite(output_linear) || non_finite(below)
        || non_finite(blended)
        || non_finite(vec3<f32>(alpha)) || non_finite(composite)
        || any(abs(stored) > vec3<f32>(65504.0)) {
        atomicStore(&validity[0], 1u);
    }
    return vec4<f32>(stored, 1.0);
}
