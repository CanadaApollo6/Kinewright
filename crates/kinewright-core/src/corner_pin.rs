use crate::{Effect, EffectParameterDescriptor, EffectUniform};

pub const PIN_NAMES: [&str; 8] = [
    "tl_x", "tl_y", "tr_x", "tr_y", "br_x", "br_y", "bl_x", "bl_y",
];
pub const PIN_UNIT: i64 = 200_000;
pub const PIN_IDENTITY: [i64; 8] = [0, 0, PIN_UNIT, 0, PIN_UNIT, PIN_UNIT, 0, PIN_UNIT];

const fn coordinate(i: usize) -> EffectParameterDescriptor {
    EffectParameterDescriptor {
        name: PIN_NAMES[i],
        min: -4 * PIN_UNIT,
        max: 5 * PIN_UNIT,
        neutral: PIN_IDENTITY[i],
        uniform: EffectUniform::CornerPin,
    }
}

pub(crate) const PARAMETERS: &[EffectParameterDescriptor] = &[
    coordinate(0),
    coordinate(1),
    coordinate(2),
    coordinate(3),
    coordinate(4),
    coordinate(5),
    coordinate(6),
    coordinate(7),
];

#[must_use]
pub fn corner_pin(effect: &Effect) -> [i64; 8] {
    std::array::from_fn(|i| {
        effect
            .static_integer_parameter(PIN_NAMES[i])
            .unwrap_or(PIN_IDENTITY[i])
    })
}

/// Maps the unit square onto the four layer corners in top-left, top-right,
/// bottom-right, bottom-left order. Divide the first two rows' results by the
/// third. Folded or collapsed placements have no drawable projection.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn pin_matrix(points: [i64; 8]) -> Option<[[f32; 3]; 3]> {
    if !points
        .iter()
        .all(|v| (-4 * PIN_UNIT..=5 * PIN_UNIT).contains(v))
    {
        return None;
    }
    let [x0, y0, x1, y1, x2, y2, x3, y3] = points.map(|v| v as f64 / PIN_UNIT as f64);
    let (ax, ay) = (x1 - x2, y1 - y2);
    let (bx, by) = (x3 - x2, y3 - y2);
    let (dx, dy) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
    let det = ax * by - ay * bx;
    if det.abs() < 1e-9 {
        return None;
    }
    let p = (dx * by - dy * bx) / det;
    let q = (ax * dy - ay * dx) / det;
    let depths = [1., 1. + p, 1. + p + q, 1. + q];
    let largest = depths.into_iter().fold(1.0, f64::max);
    if depths
        .iter()
        .any(|&w| w <= largest * 1e-5 || (det * w).abs() < 1e-9)
    {
        return None;
    }
    let row = |start: f64, right: f64, down: f64| {
        [right * (1. + p) - start, down * (1. + q) - start, start]
    };
    Some([row(x0, x1, x3), row(y0, y1, y3), [p, q, 1.]].map(|r| r.map(|v| v as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_and_diagonal_intersection_follow_the_same_projection() {
        let m = pin_matrix([0, 0, 200_000, 0, 150_000, 200_000, 50_000, 200_000]).unwrap();
        for (x, y, u, v) in [
            (0., 0., 0., 0.),
            (1., 0., 1., 0.),
            (1., 1., 0.75, 1.),
            (0., 1., 0.25, 1.),
            (0.5, 0.5, 0.5, 2. / 3.),
        ] {
            let [a, b, w] = m.map(|[r, s, t]| r * x + s * y + t);
            assert!((a / w - u).abs() < 1e-6 && (b / w - v).abs() < 1e-6);
        }
    }

    #[test]
    fn reflected_and_offscreen_quads_draw_but_folds_and_collapses_do_not() {
        assert!(pin_matrix([200_000, 0, -20_000, 0, 0, 200_000, 200_000, 200_000]).is_some());
        for points in [
            [0, 0, 200_000, 200_000, 200_000, 0, 0, 200_000],
            [0, 0, 200_000, 0, 30_000, 30_000, 0, 200_000],
            [0, 0, 200_000, 0, 200_000, 200_000, 0, 0],
            [0; 8],
            [i64::MAX; 8],
        ] {
            assert!(pin_matrix(points).is_none());
        }
    }
}
