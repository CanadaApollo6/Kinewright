//! `shape.wgsl` on the CPU, in double precision, for the tests that hold the
//! drawn picture to it. It starts from the same [`ShapeParams`], so the tests
//! of `shape.rs` check those against shapes filled in by counting points.

use std::f64::consts::TAU;

use crate::shape::ShapeParams;

type Point = [f64; 2];

struct NearestEdge {
    distance: f64,
    normal: Point,
    along: f64,
    stretch: f64,
    other: f64,
    share: f64,
}

impl NearestEdge {
    const fn at(distance: f64, normal: Point, along: f64, stretch: f64) -> Self {
        Self {
            distance,
            normal,
            along,
            stretch,
            other: along,
            share: 1.0,
        }
    }
}

/// Whether the shape's quad reaches this place of the layer.
pub(crate) fn covers(shape: &ShapeParams, uv: [f32; 2]) -> bool {
    let extent = [shape.row_x[3], shape.row_y[3]];
    (0..2).all(|axis| (uv[axis] - 0.5).abs() * 2.0 <= extent[axis])
}

/// Straight working-space colour and coverage at a pixel's centre.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "pixels and coverage fit single precision"
)]
pub(crate) fn color(shape: &ShapeParams, pixel: [usize; 2]) -> [f32; 4] {
    if shape.kind[0] > 2.5 {
        return [0.0; 4];
    }
    let screen = pixel.map(|at| at as f64 + 0.5);
    let p = [shape.row_x, shape.row_y].map(|row| {
        let [x, y, shift, _] = row.map(f64::from);
        x * screen[0] + y * screen[1] + shift
    });
    let straight =
        |rgb: [f64; 3], alpha: f64| [rgb[0] as f32, rgb[1] as f32, rgb[2] as f32, alpha as f32];
    let [red, green, blue, _] = shape.outline_color.map(f64::from);
    if shape.kind[0] > 1.5 {
        let heads = (head(shape, p, 0) + head(shape, p, 1)).min(1.0);
        let open = (1.0 - body(shape, p)) * (1.0 - heads);
        return straight([red, green, blue], 1.0 - open);
    }
    let edge = if shape.kind[0] > 0.5 {
        ellipse_edge(shape, p)
    } else {
        corner_edge(shape, p)
    };
    let pixel = footprint(shape, edge.normal);
    let [thickness, shorter, stop, whole] = shape.outline.map(f64::from);
    let covered = strip(edge.distance / pixel, shorter / pixel);
    let mut outlined = strip(edge.distance / pixel, thickness / pixel);
    if stop < whole {
        let pixels = edge.stretch / footprint(shape, [-edge.normal[1], edge.normal[0]]);
        outlined *= drawn(shape, edge.other, pixels) * (1.0 - edge.share)
            + drawn(shape, edge.along, pixels) * edge.share;
    }
    let fill = shape.fill.map(f64::from);
    let filled = (covered - outlined) * fill[3];
    let alpha = outlined + filled;
    let mixed = |line: f64, fill: f64| (line * outlined + fill * filled) / alpha.max(1.0e-20);
    straight(
        [
            mixed(red, fill[0]),
            mixed(green, fill[1]),
            mixed(blue, fill[2]),
        ],
        alpha,
    )
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn away(from: Point, to: Point) -> Point {
    [to[0] - from[0], to[1] - from[1]]
}

fn footprint(shape: &ShapeParams, direction: Point) -> f64 {
    let (x, y) = (shape.row_x.map(f64::from), shape.row_y.map(f64::from));
    (x[0] * direction[0] + y[0] * direction[1])
        .hypot(x[1] * direction[0] + y[1] * direction[1])
        .max(1.0e-20)
}

fn strip(distance: f64, thickness: f64) -> f64 {
    let past = |edge: f64| (0.5 - edge).clamp(0.0, 1.0);
    past(distance) - past(distance + thickness)
}

fn drawn(shape: &ShapeParams, along: f64, pixels: f64) -> f64 {
    let (stop, whole) = (f64::from(shape.outline[2]), f64::from(shape.outline[3]));
    if whole * pixels <= 1.0 {
        return stop / whole;
    }
    [0.0, whole, -whole]
        .map(|lap| strip((lap - along) * pixels, stop * pixels))
        .iter()
        .sum()
}

fn corner_edge(shape: &ShapeParams, p: Point) -> NearestEdge {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a small whole number"
    )]
    let count = shape.kind[1] as usize;
    let radius = f64::from(shape.measure[0]);
    let corner = |index: usize| shape.corners[index].map(f64::from);
    let normal = |index: usize| [0, 1].map(|axis| f64::from(shape.sides[index][axis]));
    let length = |index: usize| f64::from(shape.sides[index][2]);
    let relative = |index: usize| away([corner(index)[0], corner(index)[1]], p);
    let at = |index: usize| {
        let [x, y] = normal(index);
        dot(relative(index), [-y, x])
    };
    let along = |index: usize| corner(index)[2] + at(index).clamp(0.0, length(index));
    let nearer = |apart: f64, a: usize, b: usize| {
        let turn = away(normal(b), normal(a));
        (0.5 + apart / footprint(shape, turn)).clamp(0.5, 1.0)
    };
    let mut heights: Vec<(f64, usize)> = (0..count)
        .map(|index| (dot(relative(index), normal(index)), index))
        .collect();
    heights.sort_by(|a, b| b.0.total_cmp(&a.0));
    let [(plane, side), (second, next), ..] = heights[..] else {
        unreachable!("a shape has three corners or more");
    };
    if plane <= 0.0 || (0.0..=length(side)).contains(&at(side)) {
        return NearestEdge {
            distance: plane - radius,
            normal: normal(side),
            along: along(side),
            stretch: 1.0,
            other: along(next),
            share: nearer(plane - second, side, next),
        };
    }
    let turning = if at(side) < 0.0 {
        side
    } else {
        (side + 1) % count
    };
    let distance = relative(turning)[0].hypot(relative(turning)[1]);
    let facing = relative(turning).map(|v| v / distance.max(1.0e-20));
    let previous = (turning + count - 1) % count;
    let (before, after) = (normal(previous), normal(turning));
    let [_, _, start, arc] = corner(turning);
    let end = if turning == 0 {
        f64::from(shape.outline[3])
    } else {
        start
    };
    let turn = (before[0] * facing[1] - before[1] * facing[0]).atan2(dot(before, facing));
    let further = if dot(facing, before) < dot(facing, after) {
        previous
    } else {
        turning
    };
    let apart = distance * (1.0 - dot(before, after));
    NearestEdge {
        distance: distance - radius,
        normal: facing,
        along: end - arc + radius * turn,
        stretch: if radius > 0.0 { distance / radius } else { 1.0 },
        other: along(further),
        share: nearer(apart, previous, turning),
    }
}

fn ellipse_edge(shape: &ShapeParams, p: Point) -> NearestEdge {
    let [wide, high, ..] = shape.measure.map(f64::from);
    let q = p.map(f64::abs);
    let spread = wide * wide - high * high;
    let mut t = [std::f64::consts::FRAC_1_SQRT_2; 2];
    for _ in 0..6 {
        let centre = [spread * t[0].powi(3) / wide, -spread * t[1].powi(3) / high];
        let radius = (wide * t[0] - centre[0]).hypot(high * t[1] - centre[1]);
        let toward = away(centre, q);
        let ratio = radius / toward[0].hypot(toward[1]).max(1.0e-20);
        let next = [
            ((toward[0] * ratio + centre[0]) / wide).clamp(0.0, 1.0),
            ((toward[1] * ratio + centre[1]) / high).clamp(0.0, 1.0),
        ];
        let length = next[0].hypot(next[1]);
        if length > 1.0e-6 {
            t = next.map(|v| v / length);
        }
    }
    let short = away([wide * t[0], high * t[1]], q);
    let along = [-wide * t[1], high * t[0]];
    let steep = dot(along, along) + dot(short, [wide * t[0], high * t[1]]);
    if steep > 1.0e-12 {
        let by = dot(short, along) / steep;
        let next = [t[0] - t[1] * by, t[1] + t[0] * by].map(|v| v.max(0.0));
        t = next.map(|v| v / next[0].hypot(next[1]));
    }
    let gap = away([wide * t[0], high * t[1]], q);
    let gap = gap[0].hypot(gap[1]);
    let inside = (q[0] / wide).powi(2) + (q[1] / high).powi(2) < 1.0;
    let distance = if inside { -gap } else { gap };
    let turned = p.map(|v| if v < 0.0 { -1.0 } else { 1.0 });
    let slope = [t[0] / wide, t[1] / high];
    let steep = slope[0].hypot(slope[1]).max(1.0e-20);
    let normal = [slope[0] / steep * turned[0], slope[1] / steep * turned[1]];
    let angle = (t[0] * turned[0]).atan2(-t[1] * turned[1]).rem_euclid(TAU);
    let speed = (wide * t[1]).hypot(high * t[0]);
    let bend = speed.powi(3) / (wide * high);
    NearestEdge::at(
        distance,
        normal,
        angle,
        speed * (bend + distance).max(0.0) / bend.max(1.0e-20),
    )
}

fn body(shape: &ShapeParams, p: Point) -> f64 {
    let [start, end, half, _] = shape.measure.map(f64::from);
    let half_length = (end - start) / 2.0;
    if half_length <= 0.0 {
        return 0.0;
    }
    let x = p[0] - (start + half_length);
    let round = f64::from(shape.corners[2][usize::from(x >= 0.0)]);
    if round == 0.0 {
        let [wide, high] = [[1.0, 0.0], [0.0, 1.0]].map(|way| footprint(shape, way));
        return strip((x.abs() - half_length) / wide, 2.0 * half_length / wide)
            * strip((p[1].abs() - half) / high, 2.0 * half / high);
    }
    let radius = half.min(half_length);
    let q = [x.abs() - half_length + radius, p[1].abs() - half + radius];
    let (distance, normal) = if q[0] > 0.0 && q[1] > 0.0 {
        let gap = q[0].hypot(q[1]);
        (gap - radius, q.map(|v| v / gap))
    } else if q[0] > q[1] {
        (q[0] - radius, [1.0, 0.0])
    } else {
        (q[1] - radius, [0.0, 1.0])
    };
    let turned = [normal[0].copysign(x), normal[1].copysign(p[1])];
    let pixel = footprint(shape, turned);
    strip(distance / pixel, 2.0 * half.min(half_length) / pixel)
}

fn head(shape: &ShapeParams, p: Point, index: usize) -> f64 {
    let [tip, base, half, _] = shape.corners[index].map(f64::from);
    let long = (tip - base).abs();
    if long <= 0.0 {
        return 0.0;
    }
    let facing = (tip - base).signum();
    let ahead = (p[0] - tip) * facing;
    let length = half.hypot(long);
    let slope = [half / length, long / length];
    let side = |y: f64| {
        let past = ahead * slope[0] + p[1] * y * slope[1];
        (0.5 - past / footprint(shape, [slope[0] * facing, slope[1] * y])).clamp(0.0, 1.0)
    };
    let pixel = footprint(shape, [1.0, 0.0]);
    (side(1.0) + side(-1.0) - 1.0).max(0.0) * strip(ahead / pixel, long / pixel)
}
