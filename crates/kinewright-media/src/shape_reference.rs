//! `shape.wgsl` on the CPU, in double precision, for the tests that hold the
//! drawn picture to it. It starts from the same [`ShapeParams`], so the tests
//! of `shape.rs` check those against shapes filled in by counting points.

use std::f64::consts::TAU;

use crate::shape::ShapeParams;

type Point = [f64; 2];

/// Corners one pixel can have left after the shape's edges cut it.
const CELL: usize = 24;
/// How often a pixel's cut corners are tried against a curved edge.
const ROUNDS: usize = 3;
/// How far past a curved edge a corner has to be to be cut again, in pixels.
const PAST: f64 = 1.0e-4;
/// Where one pixel is asked how much of the outline is drawn: across and down.
const SPOTS: usize = 4;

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
        return straight([red, green, blue], line(shape, p));
    }
    let [thickness, _, stop, whole] = shape.outline.map(f64::from);
    let covered = region(shape, p, 0.0);
    if covered <= 0.0 {
        return [0.0; 4];
    }
    let mut outlined = 0.0;
    if stop > 0.0 {
        outlined = covered - region(shape, p, thickness).min(covered);
        if outlined > 0.0 && stop < whole {
            outlined *= drawn(shape, p);
        }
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

fn cross(a: Point, b: Point) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn length(v: Point) -> f64 {
    v[0].hypot(v[1])
}

/// The step in the shape's space for a step on the screen.
fn own(shape: &ShapeParams, step: Point) -> Point {
    [shape.row_x, shape.row_y].map(|row| dot([f64::from(row[0]), f64::from(row[1])], step))
}

/// How far from its middle a pixel reaches in the shape's space, at most.
fn own_reach(shape: &ShapeParams) -> f64 {
    f64::midpoint(
        length(own(shape, [1.0, 0.0])),
        length(own(shape, [0.0, 1.0])),
    )
}

/// How fast a distance in this direction of the shape's space grows on screen.
fn slope(shape: &ShapeParams, direction: Point) -> Point {
    let (x, y) = (shape.row_x.map(f64::from), shape.row_y.map(f64::from));
    [
        x[0] * direction[0] + y[0] * direction[1],
        x[1] * direction[0] + y[1] * direction[1],
    ]
}

/// How many of the shape's pixels one screen pixel covers in this direction.
fn footprint(shape: &ShapeParams, direction: Point) -> f64 {
    length(slope(shape, direction)).max(1.0e-20)
}

/// What is left of one pixel once the shape's edges cut it: its corners, from
/// its middle, in screen pixels.
struct Cell(Vec<Point>);

impl Cell {
    fn new() -> Self {
        Self(vec![[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]])
    }

    /// Keep the corners `v` with `slope . v <= room`.
    fn cut(&mut self, slope: Point, room: f64) {
        let steep = length(slope).max(1.0e-20);
        let (n, room) = (slope.map(|v| v / steep), room / steep);
        if room >= 0.75 || self.0.len() >= CELL {
            return;
        }
        if room <= -0.75 {
            self.0.clear();
            return;
        }
        let mut kept = Vec::with_capacity(CELL + 1);
        for (index, a) in self.0.iter().enumerate() {
            let b = self.0[(index + 1) % self.0.len()];
            let (da, db) = (dot(n, *a) - room, dot(n, b) - room);
            if da <= 0.0 {
                kept.push(*a);
            }
            if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                let at = da / (da - db);
                kept.push([0, 1].map(|axis| a[axis] + (b[axis] - a[axis]) * at));
            }
        }
        self.0 = kept;
    }

    fn area(&self) -> f64 {
        let twice: f64 = (0..self.0.len())
            .map(|index| cross(self.0[index], self.0[(index + 1) % self.0.len()]))
            .sum();
        (twice / 2.0).clamp(0.0, 1.0)
    }
}

/// How far a place is outside one side, and which way that side faces.
fn beyond(shape: &ShapeParams, p: Point, side: usize) -> (f64, Point) {
    let [x, y, reach, _] = shape.sides[side].map(f64::from);
    (dot(p, [x, y]) - reach, [x, y])
}

/// Cut a pixel by the sides from `first` up to `end`, each moved in by `inset`.
fn cut_sides(
    shape: &ShapeParams,
    cell: &mut Cell,
    p: Point,
    sides: std::ops::Range<usize>,
    inset: f64,
) {
    for side in sides {
        let (height, normal) = beyond(shape, p, side);
        cell.cut(slope(shape, normal), -(height + inset));
    }
}

/// Cut a pixel by the curved edges: at each of its corners that is past one, by
/// the straight line that touches the edge nearest to it.
fn cut_curves(shape: &ShapeParams, cell: &mut Cell, p: Point, inset: f64) {
    for _ in 0..ROUNDS {
        let mut cuts = Vec::with_capacity(CELL + 1);
        for corner in &cell.0 {
            let step = own(shape, *corner);
            let q = [p[0] + step[0], p[1] + step[1]];
            let Some((past, normal)) = curve(shape, q, inset) else {
                continue;
            };
            let slope = slope(shape, normal);
            if past > PAST * length(slope) {
                cuts.push((slope, dot(slope, *corner) - past));
            }
        }
        if cuts.is_empty() {
            return;
        }
        for (slope, room) in cuts {
            cell.cut(slope, room);
        }
    }
}

/// How far a place is past the curved edge it faces, moved in by `inset`, and
/// which way that edge faces.
fn curve(shape: &ShapeParams, q: Point, inset: f64) -> Option<(f64, Point)> {
    if shape.kind[0] > 0.5 && shape.kind[0] < 1.5 {
        let edge = ellipse_edge(shape, q);
        return Some((edge.distance + inset, edge.normal));
    }
    let count = corners(shape);
    (0..count).find_map(|index| {
        let [x, y, _, radius] = shape.corners[index].map(f64::from);
        let radius = radius - inset;
        let away = [q[0] - x, q[1] - y];
        let distance = length(away);
        if radius <= 0.0 || distance <= radius {
            return None;
        }
        let before = beyond(shape, q, (index + count - 1) % count).1;
        let after = beyond(shape, q, index).1;
        (cross(before, away) >= 0.0 && cross(away, after) >= 0.0)
            .then(|| (distance - radius, away.map(|v| v / distance)))
    })
}

fn corners(shape: &ShapeParams) -> usize {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a small whole number"
    )]
    let count = shape.kind[1] as usize;
    count
}

/// How much of a pixel lies in the shape, or in what is left of it when its
/// edge moves in by `inset`.
fn region(shape: &ShapeParams, p: Point, inset: f64) -> f64 {
    let mut cell = Cell::new();
    if shape.kind[0] > 0.5 && shape.kind[0] < 1.5 {
        // Most pixels of a large ellipse are nowhere near its edge.
        let reach = own_reach(shape);
        let past = ellipse_edge(shape, p).distance + inset;
        if past.abs() > reach {
            return if past < 0.0 { 1.0 } else { 0.0 };
        }
    } else {
        cut_sides(shape, &mut cell, p, 0..corners(shape), inset);
    }
    cut_curves(shape, &mut cell, p, inset);
    cell.area()
}

/// A line: its body, and what each arrow head covers beside it.
fn line(shape: &ShapeParams, p: Point) -> f64 {
    let count = corners(shape);
    let mut covered = 0.0;
    if count > 0 {
        covered = region(shape, p, 0.0);
    }
    for head in 0..2 {
        if shape.kind[2 + head] < 0.5 {
            continue;
        }
        let first = 4 + 3 * head;
        let mut cell = Cell::new();
        cut_sides(shape, &mut cell, p, first..first + 3, 0.0);
        covered += cell.area();
        if count > 0 {
            cut_sides(shape, &mut cell, p, 0..count, 0.0);
            cut_curves(shape, &mut cell, p, 0.0);
            covered -= cell.area();
        }
    }
    covered.clamp(0.0, 1.0)
}

/// What one place says about the outline around it, in pixels of the size it is
/// asked for.
struct Spot {
    /// How much of the pixel the outline covers.
    weight: f64,
    /// How much of that is drawn.
    drawn: f64,
}

/// How much of a pixel's outline is drawn.
fn drawn(shape: &ShapeParams, p: Point) -> f64 {
    // Nowhere near either end of the drawn part.
    let around = spot(shape, p, 1.0 / 3.0).drawn;
    if around <= 0.0 || around >= 1.0 {
        return around;
    }
    let (mut weights, mut sum) = (0.0, 0.0);
    #[allow(clippy::cast_precision_loss, reason = "a few places")]
    let place = |index: usize| (index as f64 + 0.5) / SPOTS as f64 - 0.5;
    for y in 0..SPOTS {
        for x in 0..SPOTS {
            let step = own(shape, [place(x), place(y)]);
            #[allow(clippy::cast_precision_loss, reason = "a few places")]
            let spot = spot(shape, [p[0] + step[0], p[1] + step[1]], SPOTS as f64);
            weights += spot.weight;
            sum += spot.weight * spot.drawn;
        }
    }
    if weights > 1.0e-4 {
        sum / weights
    } else {
        around
    }
}

fn spot(shape: &ShapeParams, p: Point, scale: f64) -> Spot {
    let (edge, drawn) = if shape.kind[0] > 0.5 {
        ellipse_spot(shape, p, scale)
    } else {
        corner_spot(shape, p, scale)
    };
    let pixels = scale / footprint(shape, edge.normal);
    let from = ramp(-edge.distance * pixels);
    let to = ramp(-(edge.distance + f64::from(shape.outline[0])) * pixels);
    Spot {
        weight: from - to,
        drawn,
    }
}

/// How much of a pixel is before an end this far ahead.
fn ramp(ahead: f64) -> f64 {
    (0.5 + ahead).clamp(0.0, 1.0)
}

/// How much of a pixel is in the drawn part, this far past the start, past the
/// end of what is drawn, and before the end of the whole edge.
fn between(shape: &ShapeParams, start: f64, stop: f64, left: f64, pixels: f64) -> f64 {
    let (drawn, whole) = (f64::from(shape.outline[2]), f64::from(shape.outline[3]));
    if whole * pixels <= 1.0 {
        return drawn / whole;
    }
    // The edge is a loop, so its end is next to its start.
    let here = ramp(start * pixels) - ramp(stop * pixels);
    let next = ramp(-left * pixels) - ramp((-left - drawn) * pixels);
    let last = 1.0 - ramp((stop + whole) * pixels);
    (here + next + last).clamp(0.0, 1.0)
}

/// The nearest edge of a shape: how far away it is, negative inside, and which
/// way it faces.
struct Edge {
    distance: f64,
    normal: Point,
    /// Where on an ellipse it is, as the cosine and sine of its angle.
    turn: Point,
}

/// How much is drawn next to the nearest point of one side.
fn side_drawn(shape: &ShapeParams, p: Point, side: usize, scale: f64) -> f64 {
    let normal = beyond(shape, p, side).1;
    let along = [-normal[1], normal[0]];
    let [x, y, start, _] = shape.corners[side].map(f64::from);
    let long = f64::from(shape.sides[side][3]);
    let (stop, whole) = (f64::from(shape.outline[2]), f64::from(shape.outline[3]));
    let at = dot([p[0] - x, p[1] - y], along).clamp(0.0, long);
    #[allow(clippy::cast_precision_loss, reason = "a small whole number")]
    let past = if (f64::from(shape.measure[0]) - side as f64).abs() < 0.5 {
        // From the middle of the frame, which keeps the digits of a long side.
        dot(p, along) - f64::from(shape.measure[1])
    } else {
        at - (stop - start)
    };
    let pixels = scale / footprint(shape, along);
    between(shape, start + at, past, whole - start - at, pixels)
}

/// The nearest edge of a shape with corners, and how much is drawn there.
fn corner_spot(shape: &ShapeParams, p: Point, scale: f64) -> (Edge, f64) {
    let count = corners(shape);
    let radius = f64::from(shape.corners[0][3]);
    let height = |side: usize| beyond(shape, p, side).0 + radius;
    let normal = |side: usize| beyond(shape, p, side).1;
    let side = (1..count).fold(0, |best, side| {
        if height(side) > height(best) {
            side
        } else {
            best
        }
    });
    let plane = height(side);
    let facing = normal(side);
    let center = |corner: usize| [0, 1].map(|axis| f64::from(shape.corners[corner][axis]));
    let away = |corner: usize| [p[0] - center(corner)[0], p[1] - center(corner)[1]];
    let at = dot(away(side), [-facing[1], facing[0]]);
    if plane <= 0.0 || (at >= 0.0 && at <= f64::from(shape.sides[side][3])) {
        // The side whose share of the shape begins nearest on screen.
        let mut nearest = (f64::INFINITY, side);
        for other in (0..count).filter(|other| *other != side) {
            let turn = normal(other);
            let turn = [facing[0] - turn[0], facing[1] - turn[1]];
            let gap = (plane - height(other)) / footprint(shape, turn);
            if gap < nearest.0 {
                nearest = (gap, other);
            }
        }
        let mix = ramp(nearest.0 * scale);
        let drawn = side_drawn(shape, p, side, scale) * mix
            + side_drawn(shape, p, nearest.1, scale) * (1.0 - mix);
        let edge = Edge {
            distance: plane - radius,
            normal: facing,
            turn: [0.0; 2],
        };
        return (edge, drawn);
    }
    let corner = if at < 0.0 { side } else { (side + 1) % count };
    let toward = away(corner);
    let distance = length(toward);
    let facing = toward.map(|v| v / distance.max(1.0e-20));
    let previous = (corner + count - 1) % count;
    let (before, after) = (normal(previous), normal(corner));
    let (stop, whole) = (f64::from(shape.outline[2]), f64::from(shape.outline[3]));
    let end = if corner > 0 {
        f64::from(shape.corners[corner][2])
    } else {
        whole
    };
    let turned = |from: Point, to: Point| radius * cross(from, to).atan2(dot(from, to));
    let left = turned(facing, after);
    #[allow(clippy::cast_precision_loss, reason = "a small whole number")]
    let past = if (f64::from(shape.measure[0]) - (12 + corner) as f64).abs() < 0.5 {
        turned([1, 2].map(|word| f64::from(shape.measure[word])), facing)
    } else {
        end - stop - left
    };
    let stretch = if radius > 0.0 { distance / radius } else { 1.0 };
    let pixels = scale * stretch / footprint(shape, [-facing[1], facing[0]]);
    let own = between(shape, end - left, past, whole - end + left, pixels);
    // Next to the middle of the arc a pixel also sees the side further off.
    let further = if dot(facing, before) < dot(facing, after) {
        previous
    } else {
        corner
    };
    let turn = [before[0] - after[0], before[1] - after[1]];
    let apart = distance * (1.0 - dot(before, after)) / footprint(shape, turn);
    let mix = ramp(apart * scale);
    let edge = Edge {
        distance: distance - radius,
        normal: facing,
        turn: [0.0; 2],
    };
    let other = side_drawn(shape, p, further, scale);
    (edge, own * mix + other * (1.0 - mix))
}

/// The nearest point of an ellipse. In sizes of its shorter half, a nearest
/// point (c, s) of the circle it was stretched from is c = far / (u + spread)
/// and s = near / u for the one u that puts it on the circle. The sum falls all
/// the way, so steps along its slope reach that u from anywhere below it.
#[allow(
    clippy::many_single_char_names,
    reason = "the letters of the ellipse's own equations"
)]
fn ellipse_edge(shape: &ShapeParams, p: Point) -> Edge {
    let half = [0, 1].map(|axis| f64::from(shape.measure[axis]));
    let long = usize::from(half[1] > half[0]);
    let (a, b) = (half[long], half[1 - long]);
    let q = [p[long].abs(), p[1 - long].abs()];
    let near = (q[1] / b).max(1.0e-9);
    let far = q[0] / a * (a / b) * (a / b);
    let spread = (a - b) * (a + b) / (b * b);
    let least = near.max(far - spread);
    let mut u = least;
    if far <= spread {
        // Between the centres of its curves both terms can start far too low.
        let inside = far / spread.max(1.0e-20);
        let sine = ((1.0 - inside) * (1.0 + inside)).max(1.0e-14).sqrt();
        let guess = (2.0 * spread * near * near).powf(1.0 / 3.0);
        u = u.max(0.7 * guess.min(near / sine));
    }
    for _ in 0..8 {
        let (c, s) = (far / (u + spread), near / u);
        let fall = 2.0 * (c * c / (u + spread) + s * s / u);
        u = (u + (c * c + s * s - 1.0) / fall).max(least);
    }
    let (c, s) = (far / (u + spread), near / u);
    let around = c.hypot(s);
    let (c, s) = (c / around, s / around);
    let steep = (c * b).hypot(s * a);
    let normal = [c * b / steep, s * a / steep];
    // The gap to the nearest point, from the end of the half it is closer to.
    let gap = if c > s {
        [q[0] - a + a * s * s / (1.0 + c), q[1] - b * s]
    } else {
        [q[0] - a * c, q[1] - b + b * c * c / (1.0 + s)]
    };
    let signs = p.map(|v| if v < 0.0 { -1.0 } else { 1.0 });
    let unfolded = |v: Point| [v[long] * signs[0], v[1 - long] * signs[1]];
    Edge {
        distance: dot(gap, normal),
        normal: unfolded(normal),
        turn: unfolded([c, s]),
    }
}

/// The nearest edge of an ellipse, and how much is drawn there. The two halves
/// beside its longer axis meet along it.
fn ellipse_spot(shape: &ShapeParams, p: Point, scale: f64) -> (Edge, f64) {
    let edge = ellipse_edge(shape, p);
    let short = usize::from(shape.measure[1] <= shape.measure[0]);
    let mut axis = [0.0; 2];
    axis[short] = 1.0;
    let across = |mut v: Point| {
        v[short] = -v[short];
        v
    };
    let mix = ramp(p[short].abs() / footprint(shape, axis) * scale);
    let drawn = ellipse_drawn(shape, p, edge.turn, scale) * mix
        + ellipse_drawn(shape, across(p), across(edge.turn), scale) * (1.0 - mix);
    (edge, drawn)
}

/// How much is drawn next to the nearest point of an ellipse. Places along its
/// edge are angles, clockwise from the top. Near an end of the drawn part what
/// counts is the straight line across the edge there.
fn ellipse_drawn(shape: &ShapeParams, p: Point, turn: Point, scale: f64) -> f64 {
    /// As near to an end as its line is asked, in radians.
    const NEAR: f64 = 0.5;
    let half = [0, 1].map(|axis| f64::from(shape.measure[axis]));
    let end = [2, 3].map(|word| f64::from(shape.measure[word]));
    let stop = f64::from(shape.outline[2]);
    let angle = turn[0].atan2(-turn[1]).rem_euclid(TAU);
    let across = [-half[0] * end[1], half[1] * end[0]];
    let from = [p[0] - half[0] * end[0], p[1] - half[1] * end[1]];
    let past = ramp(dot(from, across) / footprint(shape, across) * scale);
    let begun = ramp(p[0] / footprint(shape, [1.0, 0.0]) * scale);
    let short = usize::from(half[1] <= half[0]);
    let beside = (p[short] < 0.0) == (end[short] < 0.0);
    let near_stop = beside && dot(turn, end) > NEAR.cos();
    let near_start = -turn[1] > NEAR.cos();
    let drawn = match (near_start, near_stop) {
        (false, false) => f64::from(u8::from(angle < stop)),
        (true, false) => begun,
        (false, true) => 1.0 - past,
        (true, true) if stop < TAU / 2.0 => begun - past,
        (true, true) => 1.0 + begun - past,
    };
    drawn.clamp(0.0, 1.0)
}
