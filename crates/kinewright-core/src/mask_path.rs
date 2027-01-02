use crate::{Effect, EffectParameterDescriptor, EffectUniform};

pub const MASK_PATH_SHAPE_TOKEN: i64 = 3;
pub const MASK_PATH_COUNT_PARAMETER: &str = "path_count";
pub const MASK_PATH_KNOT_LIMIT: usize = 12;
pub const MASK_PATH_UNITS_PER_HALF_EXTENT: i64 = 10_000;

const KNOT_VALUES: usize = 6;
pub(crate) const MASK_PATH_PARAMETER_COUNT: usize = 1 + MASK_PATH_KNOT_LIMIT * KNOT_VALUES;

macro_rules! knot_names {
    ($($knot:literal),*) => {
        [$([
            concat!("path", $knot, "_x"),
            concat!("path", $knot, "_y"),
            concat!("path", $knot, "_in_x"),
            concat!("path", $knot, "_in_y"),
            concat!("path", $knot, "_out_x"),
            concat!("path", $knot, "_out_y"),
        ]),*]
    };
}

const NAMES: [[&str; KNOT_VALUES]; MASK_PATH_KNOT_LIMIT] =
    knot_names!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11);

const EDGE: i64 = MASK_PATH_UNITS_PER_HALF_EXTENT;
const HANDLE: i64 = 5_523;
const ELLIPSE: [[i64; KNOT_VALUES]; 4] = [
    [0, -EDGE, -HANDLE, -EDGE, HANDLE, -EDGE],
    [EDGE, 0, EDGE, -HANDLE, EDGE, HANDLE],
    [0, EDGE, HANDLE, EDGE, -HANDLE, EDGE],
    [-EDGE, 0, -EDGE, HANDLE, -EDGE, -HANDLE],
];

pub(crate) const fn path_parameter(index: usize) -> EffectParameterDescriptor {
    if index == 0 {
        return EffectParameterDescriptor {
            name: MASK_PATH_COUNT_PARAMETER,
            min: 3,
            max: 12,
            neutral: 4,
            uniform: EffectUniform::MaskWindow,
        };
    }
    let (knot, value) = ((index - 1) / KNOT_VALUES, (index - 1) % KNOT_VALUES);
    EffectParameterDescriptor {
        name: NAMES[knot][value],
        min: -4 * EDGE,
        max: 4 * EDGE,
        neutral: if knot < ELLIPSE.len() {
            ELLIPSE[knot][value]
        } else {
            0
        },
        uniform: EffectUniform::MaskWindow,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskPathKnot {
    pub point: [i64; 2],
    pub handle_in: [i64; 2],
    pub handle_out: [i64; 2],
}

#[must_use]
pub const fn mask_path_parameter_names(
    knot: usize,
) -> Option<&'static [&'static str; KNOT_VALUES]> {
    if knot >= MASK_PATH_KNOT_LIMIT {
        return None;
    }
    Some(&NAMES[knot])
}

#[must_use]
pub fn mask_path(effect: &Effect) -> Option<Vec<MaskPathKnot>> {
    if effect.name != "mask"
        || effect.static_integer_parameter("shape_token") != Some(MASK_PATH_SHAPE_TOKEN)
        || crate::mask_windows(effect).is_some()
    {
        return None;
    }
    let stored = |index| {
        let descriptor = path_parameter(index);
        effect
            .static_integer_parameter(descriptor.name)
            .unwrap_or(descriptor.neutral)
            .clamp(descriptor.min, descriptor.max)
    };
    let count = usize::try_from(stored(0)).unwrap_or_default();
    let knots = (0..count).map(|knot| {
        let [x, y, in_x, in_y, out_x, out_y] =
            std::array::from_fn(|value| stored(1 + knot * KNOT_VALUES + value));
        MaskPathKnot {
            point: [x, y],
            handle_in: [in_x, in_y],
            handle_out: [out_x, out_y],
        }
    });
    Some(knots.collect())
}

pub(crate) fn may_draw_path(effect: &Effect) -> bool {
    let keyed = (effect.keyframes.get("shape_token").into_iter())
        .flat_map(|curve| curve.keyframes.iter().map(|key| key.value));
    effect
        .static_integer_parameter("shape_token")
        .into_iter()
        .chain(keyed)
        .any(|token| token == MASK_PATH_SHAPE_TOKEN)
}

const PATH_SPLIT_DEPTH: u32 = 6;
const PATH_FLATNESS: f32 = 1.0 / 2048.0;
pub const MASK_PATH_VERTEX_LIMIT: usize = (1 << PATH_SPLIT_DEPTH) * MASK_PATH_KNOT_LIMIT;

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn mask_path_vertices(knots: &[MaskPathKnot]) -> Vec<[f32; 2]> {
    let unit = MASK_PATH_UNITS_PER_HALF_EXTENT as f32;
    let local = |point: [i64; 2]| point.map(|value| value as f32 / unit);
    let mut points = Vec::new();
    for (knot, next) in knots.iter().zip(knots.iter().cycle().skip(1)) {
        let curve = [knot.point, knot.handle_out, next.handle_in, next.point].map(local);
        flatten_curve(curve, PATH_SPLIT_DEPTH, &mut points);
    }
    points
}

fn flatten_curve(curve: [[f32; 2]; 4], splits: u32, points: &mut Vec<[f32; 2]>) {
    let [a, b, c, d] = curve;
    if splits == 0 || off_chord(b, a, d).max(off_chord(c, a, d)) <= PATH_FLATNESS {
        points.push(d);
        return;
    }
    let mid = |p: [f32; 2], q: [f32; 2]| [f32::midpoint(p[0], q[0]), f32::midpoint(p[1], q[1])];
    let (ab, bc, cd) = (mid(a, b), mid(b, c), mid(c, d));
    let (abc, bcd) = (mid(ab, bc), mid(bc, cd));
    let half = mid(abc, bcd);
    flatten_curve([a, ab, abc, half], splits - 1, points);
    flatten_curve([half, bcd, cd, d], splits - 1, points);
}

fn off_chord(point: [f32; 2], from: [f32; 2], to: [f32; 2]) -> f32 {
    let chord = [to[0] - from[0], to[1] - from[1]];
    let offset = [point[0] - from[0], point[1] - from[1]];
    let length = chord[0] * chord[0] + chord[1] * chord[1];
    let along = if length > 0.0 {
        ((offset[0] * chord[0] + offset[1] * chord[1]) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (offset[0] - chord[0] * along).hypot(offset[1] - chord[1] * along)
}
