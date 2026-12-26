//! The reference against shapes filled in by counting points. What is inside is
//! asked of plain geometry here, one point at a time and before the transform,
//! so nothing is shared with the drawing under test but the stored numbers.

use std::f64::consts::{FRAC_1_SQRT_2, TAU};

use kinewright_core::{Effect, LineEnd, ShapeKind, ShapeLook};

use super::super::{Inverse, ShapeParams};
use crate::{mo2_fixtures::effect, shape_reference};

pub(super) type Point = [f64; 2];
/// The shape's space to the screen, and where the shape's zero lands there.
pub(super) type Way = ([[f64; 2]; 2], Point);

/// Points counted in one pixel.
const POINTS: u32 = 256;

pub(super) const fn line(start: LineEnd, end: LineEnd) -> ShapeKind {
    ShapeKind::Line { start, end }
}

pub(super) const fn polygon(sides: u8) -> ShapeKind {
    ShapeKind::Polygon { sides }
}

/// Red outline, green fill: each is then its own channel's coverage. In order:
/// width, height, corner radius, outline width, drawn.
pub(super) fn look([width, height, radius, outline, drawn]: [i64; 5]) -> [Effect; 1] {
    [effect(
        1,
        "shape",
        &[
            ("width_basis_points", width),
            ("height_basis_points", height),
            ("corner_radius_basis_points", radius),
            ("outline_width_basis_points", outline),
            ("drawn_basis_points", drawn),
            ("fill_red", 0),
            ("fill_blue", 0),
            ("outline_green", 0),
            ("outline_blue", 0),
        ],
    )]
}

/// A shape that lies this way on the screen, slanted ones included.
pub(super) fn placed(
    kind: ShapeKind,
    look: &[Effect],
    (way, middle): Way,
    frame: (u32, u32),
) -> ShapeParams {
    let [[a, b], [c, d]] = way;
    let area = a * d - b * c;
    let back = [[d / area, -b / area], [-c / area, a / area]];
    let rows = back.map(|[x, y]| [x, y, -x * middle[0] - y * middle[1]]);
    ShapeParams::placed(kind, &ShapeLook::of(look), &Inverse(rows), frame, 0.0)
}

fn minus(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

fn long(v: Point) -> f64 {
    v[0].hypot(v[1])
}

fn towards(from: Point, to: Point) -> Point {
    let step = minus(to, from);
    step.map(|v| v / long(step))
}

/// A closed shape's edge as many short steps, clockwise from where it starts.
struct Walk {
    /// Each step's ends and how far along the edge it begins.
    steps: Vec<(Point, Point, f64)>,
    whole: f64,
}

impl Walk {
    fn of(kind: ShapeKind, size: Point, radius: f64) -> Self {
        let points = match kind {
            ShapeKind::Ellipse => (0..720)
                .map(|step| (f64::from(step) / 720.0 * TAU).sin_cos())
                .map(|(sin, cos)| [size[0] / 2.0 * sin, -size[1] / 2.0 * cos])
                .collect(),
            ShapeKind::Rectangle => {
                let square = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
                filleted(&square.map(|[x, y]| [x * size[0], y * size[1]]), radius)
            }
            ShapeKind::Polygon { sides } => {
                let mut points: Vec<Point> = (0..sides)
                    .map(|side| (TAU * f64::from(side) / f64::from(sides)).sin_cos())
                    .map(|(sin, cos)| [sin, -cos])
                    .collect();
                for axis in 0..2 {
                    let values: Vec<f64> = points.iter().map(|point| point[axis]).collect();
                    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
                    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    for point in &mut points {
                        point[axis] = ((point[axis] - low) / (high - low) - 0.5) * size[axis];
                    }
                }
                filleted(&points, radius)
            }
            ShapeKind::Line { .. } => unreachable!("a line is no loop"),
        };
        let mut whole = 0.0;
        let steps = (0..points.len())
            .map(|index| {
                let (from, to) = (points[index], points[(index + 1) % points.len()]);
                let here = (from, to, whole);
                whole += long(minus(to, from));
                here
            })
            .collect();
        Self { steps, whole }
    }

    /// The steps a place this close to `middle` can be nearest to.
    fn near(&self, middle: Point, reach: f64) -> (f64, Vec<(Point, Point, f64)>) {
        let gaps: Vec<f64> = (self.steps.iter())
            .map(|step| gap(middle, step).0)
            .collect();
        let least = gaps.iter().copied().fold(f64::INFINITY, f64::min);
        let steps = (self.steps.iter().zip(&gaps))
            .filter(|(_, gap)| **gap <= least + 2.0 * reach)
            .map(|(step, _)| *step)
            .collect();
        (least, steps)
    }
}

/// How far a place is from one step, and where along the edge.
fn gap(p: Point, (from, to, along): &(Point, Point, f64)) -> (f64, f64) {
    let (step, away) = (minus(*to, *from), minus(p, *from));
    let length = long(step).max(1e-12);
    let at = ((away[0] * step[0] + away[1] * step[1]) / length).clamp(0.0, length);
    let on = step.map(|v| v * at / length);
    (long(minus(away, on)), along + at)
}

/// These corners, each cut by a circle that touches both its sides. The circle
/// is as large as asked, or as large as the shortest side has room for. The
/// first point is where the first side starts.
fn filleted(points: &[Point], radius: f64) -> Vec<Point> {
    // Coarser steps lean the border between two edges over: with 24 of them by
    // a tenth of a pixel.
    const ARC: u32 = 64;
    let count = points.len();
    let sides = |index: usize| {
        let here = points[index];
        let before = towards(here, points[(index + count - 1) % count]);
        let after = towards(here, points[(index + 1) % count]);
        let between = (before[0] * after[0] + before[1] * after[1]).clamp(-1.0, 1.0);
        (before, after, (between.acos() / 2.0).tan())
    };
    let radius = (0..count).fold(radius, |least, index| {
        let next = (index + 1) % count;
        let room = long(minus(points[next], points[index]));
        least.min(room / (1.0 / sides(index).2 + 1.0 / sides(next).2))
    });
    let mut path = Vec::new();
    let mut first = 0;
    for (index, here) in points.iter().enumerate() {
        let (before, after, tangent) = sides(index);
        let cut = radius / tangent;
        let [start, end] =
            [before, after].map(|way| [here[0] + way[0] * cut, here[1] + way[1] * cut]);
        if radius > 1e-9 {
            let middle = towards([0.0; 2], [before[0] + after[0], before[1] + after[1]]);
            let far = cut.hypot(radius);
            let center = [here[0] + middle[0] * far, here[1] + middle[1] * far];
            let angle = |p: Point| (p[1] - center[1]).atan2(p[0] - center[0]);
            let (from, mut to) = (angle(start), angle(end));
            if to < from {
                to += TAU;
            }
            for step in 0..ARC {
                let turn = from + (to - from) * f64::from(step) / f64::from(ARC);
                let (sin, cos) = turn.sin_cos();
                path.push([center[0] + radius * cos, center[1] + radius * sin]);
            }
        }
        if index == 0 {
            first = path.len();
        }
        path.push(end);
    }
    path.rotate_left(first);
    path
}

/// Whether a place is on a line this long and thick, drawn up to `drawn`.
fn on_line([start, end]: [LineEnd; 2], [length, thick]: Point, drawn: f64, p: Point) -> bool {
    let (from, to) = (-length / 2.0, length * drawn - length / 2.0);
    let heads = [start, end].map(|end| end == LineEnd::Arrow);
    let count = f64::from(u8::from(heads[0])) + f64::from(u8::from(heads[1]));
    let fits = ((to - from) / (count * 4.0 * thick)).min(1.0);
    let (head, wide) = (4.0 * thick * fits, 2.0 * thick * fits);
    let in_head = |tip: f64, back: f64| {
        let behind = (p[0] - tip) * back;
        (0.0..=head).contains(&behind) && p[1].abs() <= wide * behind / head
    };
    if (heads[0] && in_head(from, 1.0)) || (heads[1] && in_head(to, -1.0)) {
        return true;
    }
    let from = if heads[0] { from + head / 2.0 } else { from };
    let to = if heads[1] { to - head / 2.0 } else { to };
    if fits < 1.0 || !(from..=to).contains(&p[0]) || p[1].abs() > thick / 2.0 {
        return false;
    }
    let radius = (thick / 2.0).min((to - from) / 2.0);
    let cut = |inside: f64| {
        let corner = [radius - inside, p[1].abs() - thick / 2.0 + radius];
        corner.iter().all(|v| *v > 0.0) && long(corner) > radius
    };
    !(start == LineEnd::Round && cut(p[0] - from) || end == LineEnd::Round && cut(to - p[0]))
}

/// A shape to count: how much of a pixel is outline and how much is fill.
struct Counted {
    kind: ShapeKind,
    size: Point,
    thick: f64,
    drawn: f64,
    walk: Option<Walk>,
    back: [[f64; 2]; 2],
    middle: Point,
}

impl Counted {
    fn own(&self, screen: Point) -> Point {
        let away = minus(screen, self.middle);
        self.back.map(|[x, y]| x * away[0] + y * away[1])
    }

    fn pixel(&self, pixel: Point) -> Point {
        let mut found = [0.0; 2];
        let near = self.walk.as_ref().map(|walk| {
            let [[a, b], [c, d]] = self.back;
            let reach = f64::midpoint(a.hypot(c), b.hypot(d));
            let (gap, steps) = walk.near(self.own(pixel.map(|at| at + 0.5)), reach);
            // One point is enough where no edge comes near.
            (gap > self.thick + reach, steps, walk.whole * self.drawn)
        });
        let points = match &near {
            Some((true, ..)) => 1,
            _ => POINTS,
        };
        for index in 0..points {
            // No two of these share a row or a column, so an edge along either
            // crosses them one at a time.
            let across = (f64::from(index) + 0.5) / f64::from(points);
            let down = (f64::from(index) * 0.618_033_988_75 + 0.5).fract();
            let p = self.own([pixel[0] + across, pixel[1] + down]);
            let part = match (&near, self.kind) {
                (Some((_, steps, stop)), _) => {
                    let inside = steps.iter().all(|(from, to, _)| {
                        let (along, away) = (minus(*to, *from), minus(p, *from));
                        along[0] * away[1] - along[1] * away[0] >= 0.0
                    });
                    let nearest = (steps.iter().map(|step| gap(p, step)))
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                        .expect("some step is nearest");
                    let outlined = *stop > 0.0 && nearest.0 <= self.thick && nearest.1 <= *stop;
                    inside.then_some(usize::from(!outlined))
                }
                (None, ShapeKind::Line { start, end }) => {
                    let size = [self.size[0], self.thick];
                    on_line([start, end], size, self.drawn, p).then_some(0)
                }
                _ => unreachable!("every other shape is walked"),
            };
            if let Some(part) = part {
                found[part] += 1.0 / f64::from(points);
            }
        }
        found
    }
}

/// How far the reference is from counting for 99 of 100 pixels an edge
/// crosses, and the worst error over the whole frame.
fn apart(kind: ShapeKind, stored: [i64; 5], way: Way, frame: (u32, u32)) -> [f64; 2] {
    let shape = placed(kind, &look(stored), way, frame);
    let pixels = stored.map(|value| {
        f64::from(i32::try_from(value).unwrap()) * f64::from(frame.0.min(frame.1)) / 10_000.0
    });
    let size = [pixels[0], pixels[1]];
    let [[a, b], [c, d]] = way.0;
    let area = a * d - b * c;
    let counted = Counted {
        kind,
        size,
        thick: pixels[3],
        drawn: f64::from(i32::try_from(stored[4]).unwrap()) / 10_000.0,
        walk: (!kind.is_line()).then(|| Walk::of(kind, size, pixels[2])),
        back: [[d / area, -b / area], [-c / area, a / area]],
        middle: way.1,
    };
    let mut edges = Vec::new();
    let mut worst = 0.0_f64;
    for y in 0..frame.1 {
        for x in 0..frame.0 {
            let expected = counted.pixel([x, y].map(f64::from));
            let [red, green, _, alpha] =
                shape_reference::color(&shape, [x as usize, y as usize]).map(f64::from);
            let found = [red * alpha, green * alpha];
            let error = (found[0] - expected[0])
                .abs()
                .max((found[1] - expected[1]).abs());
            worst = worst.max(error);
            if (expected.iter().chain(&found)).any(|share| *share > 1e-3 && *share < 0.999) {
                edges.push(error);
            }
        }
    }
    edges.sort_by(f64::total_cmp);
    // A line two pixels wide has few of them.
    assert!(edges.len() >= 8, "{kind:?} {stored:?}: {}", edges.len());
    [edges[edges.len() * 99 / 100], worst]
}

/// The shapes counted under every transform.
const SHAPES: [(ShapeKind, [i64; 5]); 23] = {
    use LineEnd::{Arrow, Flat, Round};
    use ShapeKind::{Ellipse, Rectangle};
    [
        (Rectangle, [9_100, 6_300, 1_700, 900, 10_000]),
        (Rectangle, [9_100, 6_300, 1_700, 900, 6_100]),
        (Rectangle, [8_700, 8_700, 4_350, 700, 7_300]),
        (Rectangle, [9_100, 6_300, 0, 900, 3_000]),
        // With none of the outline drawn, the fill reaches the edge.
        (Ellipse, [4_000, 8_000, 0, 800, 0]),
        (Ellipse, [11_300, 6_700, 0, 800, 10_000]),
        (Ellipse, [11_300, 6_700, 0, 800, 3_300]),
        (Ellipse, [13_000, 2_600, 0, 300, 8_200]),
        // An outline that reaches the middle.
        (Ellipse, [2_600, 9_000, 0, 1_500, 6_000]),
        (polygon(3), [9_000, 8_000, 0, 900, 10_000]),
        (polygon(3), [9_000, 8_000, 1_200, 900, 4_400]),
        (polygon(4), [11_300, 8_300, 0, 900, 5_600]),
        (polygon(5), [9_000, 8_000, 0, 900, 10_000]),
        (polygon(5), [9_000, 8_000, 700, 900, 7_700]),
        (polygon(12), [9_000, 8_000, 0, 700, 2_500]),
        (polygon(12), [9_000, 8_000, 900, 700, 10_000]),
        (line(Flat, Flat), [9_000, 0, 0, 700, 10_000]),
        (line(Round, Round), [9_000, 0, 0, 1_500, 8_000]),
        (line(Flat, Arrow), [10_000, 0, 0, 900, 10_000]),
        (line(Arrow, Arrow), [12_000, 0, 0, 900, 10_000]),
        // Heads that do not fit, and a line shorter than it is thick.
        (line(Arrow, Arrow), [6_000, 0, 0, 1_200, 8_000]),
        (line(Round, Flat), [2_000, 0, 0, 3_600, 10_000]),
        (line(Arrow, Round), [10_000, 0, 0, 900, 9_000]),
    ]
};

fn holds(name: &str, ways: &[Way]) {
    let mut worst = [0.0_f64; 2];
    let mut failed = Vec::new();
    for way in ways {
        for (kind, stored) in SHAPES {
            let found = apart(kind, stored, *way, (72, 48));
            worst = [worst[0].max(found[0]), worst[1].max(found[1])];
            if found[0] > 0.06 || found[1] > 0.25 {
                failed.push(format!("{kind:?} {stored:?} by {way:?}: {found:.3?}"));
            }
        }
    }
    println!(
        "SHAPE_COUNTED {name}: 99 of 100 {:.4}; worst {:.4}",
        worst[0], worst[1]
    );
    assert!(failed.is_empty(), "{name}:\n{}", failed.join("\n"));
}

const MIDDLE: Point = [36.0, 24.0];
/// Three, four and five are the sides of a right angle.
const TURNED: [[f64; 2]; 2] = [[0.8, -0.6], [0.6, 0.8]];

#[test]
fn evenly_scaled_shapes_agree_with_counting_points() {
    let half = TURNED.map(|row| row.map(|v| v / 2.0));
    holds(
        "even",
        &[
            ([[1.0, 0.0], [0.0, 1.0]], MIDDLE),
            (TURNED, [35.3, 24.8]),
            (half, MIDDLE),
        ],
    );
}

#[test]
fn unevenly_scaled_shapes_agree_with_counting_points() {
    holds(
        "uneven",
        &[
            ([[1.4, 0.0], [0.0, 0.5]], MIDDLE),
            // Narrower than a few pixels, where a far edge is nearer in the
            // shape's own space.
            ([[0.05, 0.0], [0.0, 1.0]], [36.3, 24.0]),
            ([[1.3 * 0.8, -0.3 * 0.6], [1.3 * 0.6, 0.3 * 0.8]], MIDDLE),
        ],
    );
}

/// What a turned layer becomes when another layer that carries it is stretched.
#[test]
fn sheared_shapes_agree_with_counting_points() {
    let turn = FRAC_1_SQRT_2;
    holds(
        "sheared",
        &[
            ([[1.0, 0.6], [0.2, 0.9]], MIDDLE),
            ([[0.9, 0.8], [0.5, 0.6]], [35.6, 24.2]),
            (
                [[1.2 * turn, -1.2 * turn], [0.4 * turn, 0.4 * turn]],
                MIDDLE,
            ),
        ],
    );
}

/// The case a reviewer worked out: a square squeezed to half a pixel wide has
/// the same strength all the way down.
#[test]
fn a_squeezed_square_is_even_from_top_to_bottom() {
    let square = look([10_000, 10_000, 0, 0, 10_000]);
    let way = ([[0.005, 0.0], [0.0, 0.5]], [50.5, 50.0]);
    let shape = placed(ShapeKind::Rectangle, &square, way, (100, 100));
    for y in 26..74 {
        let [_, _, _, alpha] = shape_reference::color(&shape, [50, y]);
        assert!((alpha - 0.5).abs() < 1e-5, "row {y}: {alpha}");
    }
}
