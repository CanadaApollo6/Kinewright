//! The corners of a shape and how round they can be.

use super::ShapeKind;

/// The corners of the square every rectangle is made from.
const SQUARE: [[f64; 2]; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];

impl ShapeKind {
    /// The corners, clockwise on screen, of a shape that reaches from -1 to 1
    /// both ways. None for a shape without corners.
    #[must_use]
    pub fn corners(self) -> Vec<[f64; 2]> {
        match self {
            Self::Rectangle => SQUARE.to_vec(),
            Self::Polygon { sides } => regular(sides),
            Self::Ellipse | Self::Line { .. } => Vec::new(),
        }
    }

    /// The largest radius that fits every corner of a shape this big. A larger
    /// one is drawn like this one.
    #[must_use]
    pub fn largest_corner_radius(self, size: [f64; 2]) -> f64 {
        let points: Vec<_> = (self.corners().iter())
            .map(|[x, y]| [x * size[0] / 2.0, y * size[1] / 2.0])
            .collect();
        let count = points.len();
        let sides: Vec<_> = (0..count)
            .map(|index| {
                let (from, to) = (points[index], points[(index + 1) % count]);
                [to[0] - from[0], to[1] - from[1]]
            })
            .collect();
        // What a corner takes off each side it touches, for a radius of one.
        let taken: Vec<_> = (0..count)
            .map(|index| {
                let (a, b) = (sides[(index + count - 1) % count], sides[index]);
                let turn = (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]);
                (turn / 2.0).tan()
            })
            .collect();
        (0..count)
            .map(|index| {
                sides[index][0].hypot(sides[index][1]) / (taken[index] + taken[(index + 1) % count])
            })
            .reduce(f64::min)
            .unwrap_or(0.0)
    }
}

/// A polygon of equal sides with its first corner at the top, stretched to
/// reach from -1 to 1 both ways.
fn regular(sides: u8) -> Vec<[f64; 2]> {
    let turn = std::f64::consts::TAU / f64::from(sides);
    let points: Vec<[f64; 2]> = (0..sides)
        .scan(0.0, |angle: &mut f64, _| {
            let point = [angle.sin(), -angle.cos()];
            *angle += turn;
            Some(point)
        })
        .collect();
    let reach = |axis: usize| {
        let values = points.iter().map(|point| point[axis]);
        let low = values.clone().fold(f64::INFINITY, f64::min);
        (low, values.fold(f64::NEG_INFINITY, f64::max))
    };
    let bounds = [reach(0), reach(1)];
    (points.iter())
        .map(|point| {
            [0, 1].map(|axis| {
                let (low, high) = bounds[axis];
                (point[axis] - low) / (high - low) * 2.0 - 1.0
            })
        })
        .collect()
}
