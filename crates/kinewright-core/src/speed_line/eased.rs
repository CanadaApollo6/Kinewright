//! The speed along stretches that are neither level nor an even ramp: eased
//! ones, and curves drawn by hand or by an agent.

use super::{EVEN_TIME, SpeedLine, Stretch, along, nearest};
use crate::{KeyframeInterpolation as Shape, REAL_TIME, TimeCode, time_remap::progress};

/// The whole way along a stretch, for [`height`].
const WHOLE: i128 = 1 << 36;
/// The steps a cubic is searched in.
const STEPS: i128 = 1 << 30;

/// A cubic from 0 to 255 with handles `one` and `two`, `t` steps along, times
/// `STEPS` three times over.
const fn cubic(t: i128, one: i128, two: i128) -> i128 {
    let u = STEPS - t;
    3 * u * t * (u * one + t * two) + 255 * t * t * t
}

/// How much of a stretch's distance is covered after `offset` of its `span`
/// frames, out of [`WHOLE`]. Finer than the steps frames are picked in, which
/// are too coarse to subtract from one another.
fn height(shape: Shape, offset: i64, span: i64) -> i128 {
    let (offset, span) = (i128::from(offset), i128::from(span));
    let Shape::Bezier { x1, y1, x2, y2 } = shape else {
        let (part, whole) = progress(shape, offset, span);
        return part * WHOLE / whole;
    };
    if (x1, x2) == EVEN_TIME {
        let (part, whole) = progress(shape, offset, span);
        return part * WHOLE / whole;
    }
    let wanted = offset * 255 * STEPS * STEPS * STEPS;
    let (mut low, mut high) = (0, STEPS);
    while low < high {
        let middle = i128::midpoint(low, high);
        if cubic(middle, x1.into(), x2.into()) * span < wanted {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    cubic(low, y1.into(), y2.into()) / (255 * (STEPS * STEPS * STEPS / WHOLE))
}

/// How fast frame `offset` of a stretch plays, when all of it averages
/// `average`.
pub(super) fn speed(shape: Shape, average: i64, offset: i64, span: i64) -> i64 {
    if shape == Shape::Hold {
        return 0;
    }
    let covered = height(shape, offset + 1, span) - height(shape, offset, span);
    nearest(i128::from(average) * i128::from(span) * covered, WHOLE)
}

/// The frames nearest to where a stretch plays fastest or slowest, other than
/// its ends.
fn turns(shape: Shape, span: i64) -> Vec<i64> {
    let (x, y) = match shape {
        Shape::EaseInOut => ([85, 170], [0, 255]),
        Shape::Bezier { x1, y1, x2, y2 } => ([x1, x2], [y1, y2]),
        _ => return Vec::new(),
    };
    let handles = |[one, two]: [u8; 2]| (i128::from(one), i128::from(two));
    let slopes = |(one, two): (i128, i128)| [one, two - one, 255 - two];
    let (across, up) = (slopes(handles(x)), slopes(handles(y)));
    // The speed is one quadratic over another. It turns where the difference
    // of their cross products, again a quadratic, is nothing.
    let cross = |a: usize, b: usize| up[a] * across[b] - up[b] * across[a];
    let (first, middle, last) = (cross(0, 1), cross(0, 2), cross(1, 2));
    let (square, linear) = (first - middle + last, middle - 2 * first);
    let at = |over: i128, under: i128| (under != 0).then(|| over / under);
    let roots = if square == 0 {
        [at(-first * STEPS, linear), None]
    } else {
        let inside = linear * linear - 4 * square * first;
        let Ok(inside) = u128::try_from(inside * STEPS * STEPS) else {
            return Vec::new();
        };
        let root = i128::try_from(inside.isqrt()).unwrap_or(0);
        [-root, root].map(|root| at(root - linear * STEPS, 2 * square))
    };
    let (one, two) = handles(x);
    (roots.into_iter().flatten())
        .filter(|t| (0..=STEPS).contains(t))
        .filter_map(|t| {
            let frame = cubic(t, one, two) / (STEPS * STEPS) * i128::from(span) / (255 * STEPS);
            i64::try_from(frame).ok()
        })
        .flat_map(|frame| frame - 1..=frame + 1)
        .collect()
}

impl SpeedLine {
    /// The speed a stretch averages between its two points.
    fn average(&self, stretch: usize) -> i64 {
        let (from, to) = (self.knots[stretch], self.knots[stretch + 1]);
        nearest(
            i128::from(to.place - from.place) * i128::from(REAL_TIME) * self.rate.1,
            i128::from(to.at - from.at) * self.rate.0,
        )
    }

    /// The speed at frame `at`. Zero where a frame is held.
    #[must_use]
    pub fn speed_at(&self, at: TimeCode) -> i64 {
        let Some(stretch) = self.stretch_at(at.0) else {
            return 0;
        };
        let (from, to) = (self.knots[stretch], self.knots[stretch + 1]);
        let (part, whole) = (at.0 - from.at, to.at - from.at);
        match self.stretches[stretch] {
            Stretch::Kept(shape) if !self.is_straight(stretch) => {
                speed(shape, self.average(stretch), part, whole)
            }
            _ => along(from.after, to.before, part, whole),
        }
    }

    /// Whether the clip plays at one speed from the point before frame `at` to
    /// the point after it.
    #[must_use]
    pub fn is_level_at(&self, at: TimeCode) -> bool {
        self.stretch_at(at.0).is_none_or(|stretch| {
            self.is_straight(stretch) && self.knots[stretch].after == self.knots[stretch + 1].before
        })
    }

    /// The slowest and the fastest the clip plays. Backwards is slower than
    /// standing still.
    #[must_use]
    pub fn speed_range(&self) -> (i64, i64) {
        let mut range = (i64::MAX, i64::MIN);
        let mut reach = |speed: i64| range = (range.0.min(speed), range.1.max(speed));
        for (index, pair) in self.knots.windows(2).enumerate() {
            let (from, to) = (pair[0].at, pair[1].at);
            let (first, last) = (from.max(0), to.min(self.duration) - 1);
            if first > last {
                continue;
            }
            reach(self.speed_at(TimeCode(first)));
            match self.stretches[index] {
                Stretch::Kept(shape) if !self.is_straight(index) => {
                    let span = to - from;
                    let average = self.average(index);
                    turns(shape, span)
                        .into_iter()
                        .map(|offset| offset.clamp(first - from, last - from))
                        .for_each(|offset| reach(speed(shape, average, offset, span)));
                    reach(self.speed_at(TimeCode(last)));
                }
                // A ramp arrives at the speed of the point it ends on.
                _ if to < self.duration => reach(pair[1].before),
                _ => reach(self.speed_at(TimeCode(last))),
            }
        }
        range
    }
}
