//! Where a layer's picture lands, in fixed point.
//!
//! Every step is integer arithmetic, so preview, export and a replayed edit
//! get the same answer on any machine.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Effect, TimeCode};

/// Bits after the point.
const FRACTION: u32 = 40;
const ONE: i128 = 1 << FRACTION;
/// No turn or shift grows past this, so that products stay inside an `i128`.
const LIMIT: i128 = 1 << (FRACTION + 22);
/// Pi with 60 bits after the point.
const PI_60: i128 = 3_622_009_729_038_561_421;
const QUARTER: i64 = 9_000;

/// The stored parts of one whole.
const BILLION: i128 = 1_000_000_000;
/// The largest stored part, a million wholes.
const STORED_LIMIT: u64 = 1_000_000_000_000_000;
/// A stored offset this close to doing nothing does nothing. On an 8K frame it
/// is under a thousandth of a pixel.
const NEGLIGIBLE: u64 = 100;

/// A fixed turn, scale and shift between a layer and what it follows. All parts
/// are billionths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParentOffset {
    /// Turn and scale by rows, about the middle of the frame, y down.
    pub turn: [i64; 4],
    /// Shift, as shares of the frame's width and height.
    pub shift: [i64; 2],
}

impl Default for ParentOffset {
    fn default() -> Self {
        Self::NONE
    }
}

impl ParentOffset {
    pub const NONE: Self = Self {
        turn: [1_000_000_000, 0, 0, 1_000_000_000],
        shift: [0; 2],
    };

    // Serde's `skip_serializing_if` callbacks receive references to the fields.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(super) fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    /// Whether it can be drawn: not out of range, flat or mirrored.
    pub(super) fn is_usable(&self) -> bool {
        let [a, b, c, d] = self.turn.map(i128::from);
        (self.turn.iter().chain(&self.shift)).all(|part| part.unsigned_abs() <= STORED_LIMIT)
            && a * d - b * c > 0
    }

    pub(super) fn placement(&self, frame: (u32, u32)) -> Placement {
        let fixed = |part: i64| rounded(i128::from(part) << FRACTION, BILLION);
        Placement {
            turn: self.turn.map(|part| held(fixed(part))),
            shift: [
                held(wide(fixed(self.shift[0]), frame)),
                held(fixed(self.shift[1])),
            ],
        }
    }
}

/// Moves a picture that fills the frame: a point is turned and scaled about the
/// middle of the frame, then shifted. Lengths are in frame heights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    turn: [i128; 4],
    shift: [i128; 2],
}

impl Placement {
    pub const FULL_FRAME: Self = Self {
        turn: [ONE, 0, 0, ONE],
        shift: [0; 2],
    };

    /// What a clip's enabled transforms do at a frame of the clip, which may lie
    /// before its start or after its end. Several add up as the renderer adds
    /// them: scales multiply, shifts and turns add, and the last anchor counts.
    #[must_use]
    pub fn of(effects: &[Effect], at: TimeCode, frame: (u32, u32)) -> Self {
        let mut scale = [ONE; 2];
        let mut shift = [0_i64; 2];
        let mut turn = 0_i64;
        let mut anchor = [5_000; 2];
        for effect in
            (effects.iter()).filter(|effect| effect.name == "transform" && effect.is_enabled_at(at))
        {
            let value =
                |name: &str, neutral: i64| effect.integer_parameter_at(name, at).unwrap_or(neutral);
            let both = i128::from(value("scale_percent", 100))
                * i128::from(value("scale_fine_hundredths", 10_000));
            for (scale, name) in scale.iter_mut().zip(["scale_x_percent", "scale_y_percent"]) {
                let own = both * i128::from(value(name, 100));
                *scale = held(rounded(*scale * own, 100 * 10_000 * 100));
            }
            for (shift, [coarse, fine]) in shift.iter_mut().zip([
                ["x_percent", "x_basis_points"],
                ["y_percent", "y_basis_points"],
            ]) {
                *shift = shift
                    .saturating_add(value(coarse, 0).saturating_mul(100))
                    .saturating_add(value(fine, 0));
            }
            turn = turn.saturating_add(value("rotation_centidegrees", 0));
            anchor =
                ["anchor_x_basis_points", "anchor_y_basis_points"].map(|name| value(name, 5_000));
        }
        let (sin, cos) = sin_cos(turn);
        let turn = [
            product(cos, scale[0]),
            -product(sin, scale[1]),
            product(sin, scale[0]),
            product(cos, scale[1]),
        ];
        let share = |basis_points: i64| rounded(i128::from(basis_points) << FRACTION, 10_000);
        let anchor = [
            held(wide(share(anchor[0] - 5_000), frame)),
            held(share(anchor[1] - 5_000)),
        ];
        let shift = [held(wide(share(shift[0]), frame)), held(share(shift[1]))];
        let turned = Self {
            turn,
            shift: [0; 2],
        }
        .apply(anchor);
        Self {
            turn,
            shift: [0, 1].map(|axis| held(anchor[axis] + shift[axis] - turned[axis])),
        }
    }

    #[allow(
        clippy::many_single_char_names,
        reason = "the four parts of a matrix and the two of a point"
    )]
    fn apply(&self, [x, y]: [i128; 2]) -> [i128; 2] {
        let [a, b, c, d] = self.turn;
        [
            held(rounded(a * x + b * y, ONE) + self.shift[0]),
            held(rounded(c * x + d * y, ONE) + self.shift[1]),
        ]
    }

    /// First `inner`, then this.
    #[must_use]
    #[allow(
        clippy::many_single_char_names,
        reason = "the four parts of a matrix and the two of a point"
    )]
    pub fn after(&self, inner: &Self) -> Self {
        let [a, b, c, d] = self.turn;
        let [e, f, g, h] = inner.turn;
        let sum = |p: i128, q: i128, r: i128, s: i128| held(rounded(p * q + r * s, ONE));
        Self {
            turn: [
                sum(a, e, b, g),
                sum(a, f, b, h),
                sum(c, e, d, g),
                sum(c, f, d, h),
            ],
            shift: self.apply(inner.shift),
        }
    }

    /// What undoes this. `None` when the picture is too small to say.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let [a, b, c, d] = self.turn;
        // 64 bits after the point.
        let area = (a * d - b * c) >> (2 * FRACTION - 64);
        if area <= 0 {
            return None;
        }
        let part = |part: i128| {
            let part = rounded(part << 64, area);
            (part.abs() < LIMIT).then_some(part)
        };
        let back = Self {
            turn: [part(d)?, part(-b)?, part(-c)?, part(a)?],
            shift: [0; 2],
        };
        let shift = back.apply(self.shift);
        Some(Self {
            shift: shift.map(|side| -side),
            ..back
        })
    }

    /// The same as rows over shares of the frame, from its middle and y down:
    /// `x = r[0]*x + r[1]*y + r[2]` and `y = r[3]*x + r[4]*y + r[5]`.
    #[must_use]
    #[allow(
        clippy::many_single_char_names,
        reason = "the four parts of a matrix and the two of a point"
    )]
    #[allow(
        clippy::cast_precision_loss,
        reason = "the parts are under 2^62 and a renderer keeps fewer digits"
    )]
    pub fn shares(&self, frame: (u32, u32)) -> [f64; 6] {
        let real = |part: i128| part as f64 / ONE as f64;
        let shape = f64::from(frame.0) / f64::from(frame.1);
        let [a, b, c, d] = self.turn.map(real);
        let [x, y] = self.shift.map(real);
        [a, b / shape, x / shape, c * shape, d, y]
    }

    /// The closest stored offset, or `None` when it is out of range.
    pub(super) fn stored(&self, frame: (u32, u32)) -> Option<ParentOffset> {
        let part = |part: i128| i64::try_from(rounded(part * BILLION, ONE)).ok();
        let [a, b, c, d] = self.turn;
        let across = rounded(
            self.shift[0] * i128::from(frame.1.max(1)),
            i128::from(frame.0.max(1)),
        );
        let offset = ParentOffset {
            turn: [part(a)?, part(b)?, part(c)?, part(d)?],
            shift: [part(across)?, part(self.shift[1])?],
        };
        let parts = |offset: ParentOffset| offset.turn.into_iter().chain(offset.shift);
        let nothing = parts(offset)
            .zip(parts(ParentOffset::NONE))
            .all(|(part, none)| part.abs_diff(none) <= NEGLIGIBLE);
        let offset = if nothing { ParentOffset::NONE } else { offset };
        offset.is_usable().then_some(offset)
    }

    /// Whether the corners of the frame land within a hundred-thousandth of its
    /// height, or of the picture's when that is larger.
    pub(super) fn is_near(&self, other: &Self) -> bool {
        let size = self.turn.iter().map(|part| part.abs()).max().unwrap_or(0);
        let slack = size.max(ONE) / 100_000;
        (self.turn.iter().chain(&self.shift))
            .zip(other.turn.iter().chain(&other.shift))
            .all(|(one, two)| (one - two).abs() <= slack)
    }
}

/// A share of the frame's width, in frame heights.
fn wide(share: i128, (width, height): (u32, u32)) -> i128 {
    rounded(share * i128::from(width), i128::from(height.max(1)))
}

fn held(value: i128) -> i128 {
    value.clamp(-LIMIT, LIMIT)
}

fn product(a: i128, b: i128) -> i128 {
    held(rounded(a * b, ONE))
}

/// Divides and rounds half away from zero. `by` is positive.
fn rounded(value: i128, by: i128) -> i128 {
    let half = by / 2;
    if value < 0 {
        (value - half) / by
    } else {
        (value + half) / by
    }
}

/// Sine and cosine of an angle in hundredths of a degree. Quarter turns are
/// exact.
fn sin_cos(centidegrees: i64) -> (i128, i128) {
    let turned = centidegrees.rem_euclid(4 * QUARTER);
    let rest = turned % QUARTER;
    // The series is short up to an eighth of a turn.
    let (sin, cos) = if rest <= QUARTER / 2 {
        series(rest)
    } else {
        let (sin, cos) = series(QUARTER - rest);
        (cos, sin)
    };
    match turned / QUARTER {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

fn series(centidegrees: i64) -> (i128, i128) {
    let angle = PI_60 * i128::from(centidegrees) / 18_000;
    let mut sums = [0_i128; 2];
    let mut term = 1_i128 << 60;
    let mut step = 0;
    while term != 0 {
        // Cosine, sine, minus cosine, minus sine, and round again.
        let sum = &mut sums[step % 2];
        *sum += if step % 4 < 2 { term } else { -term };
        step += 1;
        term = ((term * angle) >> 60) / i128::try_from(step).unwrap_or(1);
    }
    let [cos, sin] = sums.map(|sum| rounded(sum, 1 << (60 - FRACTION)));
    (sin, cos)
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
