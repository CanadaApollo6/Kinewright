//! Turning a mask's single shape into window 0 of a mask that looks the same.
//!
//! The single shape stores whole percents and feathers inwards; a window stores
//! basis points and feathers both ways from its edge. A window's size and
//! softness therefore both depend on the shape's feather, and neither follows
//! it in a straight line. Where one key to the next does not bring a window's
//! value to where the shape was, keys are added in between.

use super::{MASK_COMBINE_PARAMETER, MASK_WINDOW_COUNT_PARAMETER, WINDOW_NAMES, mask_window_reach};
use crate::{
    AutomationCurve, ClipId, Effect, Keyframe, KeyframeInterpolation,
    MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS, MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS,
    MotionTiming, Operation, ParamValue, TimeCode, value_at_keys,
};

/// The parameters that place the single shape, which windows leave unused.
const SINGLE_SHAPE_KEYS: [&str; 6] = [
    "shape_token",
    "center_x_percent",
    "center_y_percent",
    "width_percent",
    "height_percent",
    "feather_percent",
];

/// The half extent of the window that draws a shape `percent` wide and
/// feathered inwards by `feather` percent.
fn half_extent([percent, feather]: [i64; 2]) -> i64 {
    rounded(percent * (400 - feather), 8).clamp(
        MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS,
        MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS,
    )
}

/// The feather of that window.
fn feather_band([feather, _]: [i64; 2]) -> i64 {
    rounded(feather * 10_000, 400 - feather)
}

const fn rounded(value: i64, by: i64) -> i64 {
    (value + by / 2).div_euclid(by)
}

/// A parameter of the single shape, as it is drawn: its neutral while it is not
/// stored, and held to the range the shader draws.
struct Source<'a> {
    fixed: i64,
    curve: Option<&'a AutomationCurve>,
    range: (i64, i64),
}

impl<'a> Source<'a> {
    fn new(effect: &'a Effect, name: &str, neutral: i64, range: (i64, i64)) -> Self {
        Self {
            fixed: effect.static_integer_parameter(name).unwrap_or(neutral),
            curve: effect.keyframes.get(name),
            range,
        }
    }

    fn keys(&self) -> &'a [Keyframe] {
        self.curve.map_or(&[], |curve| &curve.keyframes)
    }

    /// The keys that decide its values from one frame to another, when no key
    /// lies between the two.
    fn around(&self, from: i64) -> Stretch<'a> {
        let keys = self.keys();
        let next = keys.partition_point(|key| key.at.0 <= from);
        Stretch {
            keys: &keys[next.saturating_sub(1)..(next + 1).min(keys.len())],
            fixed: self.fixed,
            range: self.range,
        }
    }
}

/// One source between two neighbouring keys.
struct Stretch<'a> {
    keys: &'a [Keyframe],
    fixed: i64,
    range: (i64, i64),
}

impl Stretch<'_> {
    fn at(&self, frame: i64) -> i64 {
        value_at_keys(self.keys, frame)
            .unwrap_or(self.fixed)
            .clamp(self.range.0, self.range.1)
    }
}

/// What a window's value is made of: the shape's own value, and its feather
/// where that counts too.
struct Recipe<'a> {
    sources: [Source<'a>; 2],
    convert: fn([i64; 2]) -> i64,
    /// Values that jump: every change is a key, and keys hold.
    switches: bool,
}

/// The window's value between two neighbouring keys of its sources.
struct Target<'a> {
    stretches: [Stretch<'a>; 2],
    convert: fn([i64; 2]) -> i64,
    from: i64,
    to: i64,
}

impl Target<'_> {
    fn sources(&self, frame: i64) -> [i64; 2] {
        [self.stretches[0].at(frame), self.stretches[1].at(frame)]
    }

    fn at(&self, frame: i64) -> i64 {
        (self.convert)(self.sources(frame))
    }

    /// The first and last frame of every run of frames on which the shape stays
    /// the same. Between two keys each source only rises or only falls, so
    /// equal ends mean that nothing happens between them.
    fn runs(&self, from: i64, to: i64, frames: &mut Vec<i64>) {
        if self.sources(from) == self.sources(to) {
            return;
        }
        if to - from == 1 {
            frames.extend([from, to]);
            return;
        }
        let middle = from + (to - from) / 2;
        self.runs(from, middle, frames);
        self.runs(middle, to, frames);
    }

    /// How far a window may be from the shape: half a percent of each value
    /// that moves, which is what the shape rounds away itself, and the
    /// window's own rounding.
    fn slack(&self, frame: i64) -> i64 {
        let values = self.sources(frame);
        let mut slack = 2;
        for (index, stretch) in self.stretches.iter().enumerate() {
            if stretch.at(self.from) != stretch.at(self.to) {
                let step = [-1, 1].map(|step| {
                    let mut beside = values;
                    beside[index] = (beside[index] + step).clamp(stretch.range.0, stretch.range.1);
                    ((self.convert)(beside) - (self.convert)(values)).abs()
                });
                slack += step[0].max(step[1]) / 2;
            }
        }
        slack
    }

    /// The easing of a source that brings the window along with the shape all
    /// the way, when there is one.
    fn easing(&self, runs: &[i64]) -> Option<KeyframeInterpolation> {
        let own = |moving: bool| {
            (self.stretches.iter())
                .filter(move |stretch| (stretch.at(self.from) != stretch.at(self.to)) == moving)
                .filter_map(|stretch| stretch.keys.first().map(|key| key.interpolation))
        };
        own(true).chain(own(false)).find(|&interpolation| {
            let ends = [(self.from, interpolation), (self.to, interpolation)]
                .map(|(at, interpolation)| key(at, self.at(at), interpolation));
            runs.iter().all(|&frame| {
                value_at_keys(&ends, frame)
                    .is_some_and(|value| (value - self.at(frame)).abs() <= self.slack(frame))
            })
        })
    }

    /// Straight lines that keep the window beside the shape. Each reaches as
    /// far as it can.
    fn lines(&self, runs: &[i64], keys: &mut Vec<Keyframe>) {
        let mut knots = vec![self.from, self.to];
        knots.extend(runs);
        knots.extend(runs.windows(2).map(|run| run[0] + (run[1] - run[0]) / 2));
        knots.sort_unstable();
        knots.dedup();
        let mut start = 0;
        while start + 1 < knots.len() {
            let (from, value) = (knots[start], self.at(knots[start]));
            keys.push(key(from, value, KeyframeInterpolation::Linear));
            let mut end = start + 1;
            // The steepest fall and rise that pass every knot so far.
            let mut slopes: Option<[Slope; 2]> = None;
            for (index, &frame) in knots.iter().enumerate().skip(start + 1) {
                let slope = |value_there: i64| Slope {
                    rise: i128::from(value_there - value),
                    run: i128::from(frame - from),
                };
                let there = self.at(frame);
                let inside =
                    |[low, high]: [Slope; 2]| !slope(there).below(low) && !high.below(slope(there));
                if slopes.is_none_or(inside) {
                    end = index;
                }
                let slack = self.slack(frame) - 1;
                let [mut low, mut high] = [slope(there - slack), slope(there + slack)];
                if let Some([lowest, highest]) = slopes {
                    low = if low.below(lowest) { lowest } else { low };
                    high = if highest.below(high) { highest } else { high };
                }
                if high.below(low) {
                    break;
                }
                slopes = Some([low, high]);
            }
            start = end;
        }
    }
}

/// How steeply a line climbs. `run` is positive.
#[derive(Clone, Copy)]
struct Slope {
    rise: i128,
    run: i128,
}

impl Slope {
    const fn below(self, other: Self) -> bool {
        self.rise * other.run < other.rise * self.run
    }
}

const fn key(at: i64, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

impl Recipe<'_> {
    fn fixed(&self) -> i64 {
        (self.convert)([0, 1].map(|index| {
            let source = &self.sources[index];
            source.fixed.clamp(source.range.0, source.range.1)
        }))
    }

    /// The window's curve, or `None` while no source has keys.
    fn curve(&self, duration: TimeCode) -> Option<AutomationCurve> {
        let mut frames: Vec<i64> = (self.sources.iter())
            .flat_map(|source| source.keys().iter().map(|key| key.at.0))
            .collect();
        frames.sort_unstable();
        frames.dedup();
        let last = *frames.last()?;
        let mut keyframes = Vec::with_capacity(frames.len());
        for pair in frames.windows(2) {
            self.stretch(pair[0], pair[1], &mut keyframes);
        }
        let interpolation = if self.switches {
            KeyframeInterpolation::Hold
        } else {
            (self.sources.iter())
                .find_map(|source| source.keys().last())
                .map_or(KeyframeInterpolation::Linear, |key| key.interpolation)
        };
        let target = self.target(last, last);
        keyframes.push(key(last, target.at(last), interpolation));
        let mut curve = AutomationCurve {
            keyframes,
            motion: self.timing(),
        };
        let mut sources = self.sources.iter().filter_map(|source| source.curve);
        let same_frames = sources.next().is_some_and(|source| {
            (source.keyframes.iter().map(|key| key.at)).eq(curve.keyframes.iter().map(|key| key.at))
        });
        if sources.next().is_some() || !same_frames {
            curve.reanchor_motion(duration);
        }
        Some(curve)
    }

    /// How the keys follow a change of the clip's length, while every source
    /// with keys follows it the same way.
    fn timing(&self) -> Option<Box<MotionTiming>> {
        let mut curves = self.sources.iter().filter_map(|source| source.curve);
        let motion = curves.next()?.motion.as_ref()?;
        curves
            .all(|curve| {
                (curve.motion.as_ref()).is_some_and(|other| other.protected() == motion.protected())
            })
            .then(|| motion.clone())
    }

    fn target(&self, from: i64, to: i64) -> Target<'_> {
        Target {
            stretches: [self.sources[0].around(from), self.sources[1].around(from)],
            convert: self.convert,
            from,
            to,
        }
    }

    /// Write the keys from one source key up to the next.
    fn stretch(&self, from: i64, to: i64, keys: &mut Vec<Keyframe>) {
        let target = self.target(from, to);
        let mut runs = Vec::new();
        target.runs(from, to, &mut runs);
        if self.switches {
            let hold = |at| key(at, target.at(at), KeyframeInterpolation::Hold);
            keys.push(hold(from));
            keys.extend(
                (runs.iter().copied().skip(1).step_by(2))
                    .filter(|at| *at < to)
                    .map(hold),
            );
        } else if let Some(interpolation) = target.easing(&runs) {
            keys.push(key(from, target.at(from), interpolation));
        } else {
            target.lines(&runs, keys);
        }
    }
}

/// The edits that turn a mask's single shape into window 0 of a mask that
/// looks the same, for a clip that lasts `duration`. Empty when it already
/// holds windows.
///
/// Keys move across with their timing and easing, and keys are added where one
/// easing cannot follow both the size and the feather. While a value moves, the
/// window is within half a percent of it, which is what the single shape itself
/// rounds away; at rest it is the same.
#[must_use]
pub fn mask_window_conversion(clip: ClipId, effect: &Effect, duration: TimeCode) -> Vec<Operation> {
    if effect.name != "mask" || mask_window_reach(effect) > 0 {
        return Vec::new();
    }
    let set = |name: &str, value| Operation::SetEffectParam {
        clip,
        effect: effect.id,
        name: name.to_owned(),
        value: ParamValue::Integer(value),
    };
    let clear = |name: &str| {
        (effect.keyframes.contains_key(name)).then(|| Operation::ClearEffectKeyframes {
            clip,
            effect: effect.id,
            name: name.to_owned(),
        })
    };
    // The windows come first: Core takes a window's values only once it shows.
    let mut operations: Vec<_> = clear(MASK_WINDOW_COUNT_PARAMETER).into_iter().collect();
    operations.push(set(MASK_WINDOW_COUNT_PARAMETER, 1));
    let feather = || Source::new(effect, "feather_percent", 0, (0, 100));
    let nothing = || Source {
        fixed: 0,
        curve: None,
        range: (0, 0),
    };
    let plain = |name, neutral, range, convert, switches| Recipe {
        sources: [Source::new(effect, name, neutral, range), nothing()],
        convert,
        switches,
    };
    let extent = |name| Recipe {
        sources: [Source::new(effect, name, 100, (1, 200)), feather()],
        convert: half_extent,
        switches: false,
    };
    let centre = |[value, _]: [i64; 2]| value * 100;
    let [shape, x, y, width, height, turn, softness, inside_out] = WINDOW_NAMES[0];
    for (name, recipe) in [
        (
            shape,
            plain("shape_token", 1, (1, 2), |[value, _]| value, true),
        ),
        (x, plain("center_x_percent", 50, (0, 100), centre, false)),
        (y, plain("center_y_percent", 50, (0, 100), centre, false)),
        (width, extent("width_percent")),
        (height, extent("height_percent")),
        (
            softness,
            plain("feather_percent", 0, (0, 100), feather_band, false),
        ),
    ] {
        operations.push(set(name, recipe.fixed()));
        operations.extend(recipe.curve(duration).map_or_else(
            || clear(name),
            |curve| {
                Some(Operation::SetEffectKeyframes {
                    clip,
                    effect: effect.id,
                    name: name.to_owned(),
                    curve,
                })
            },
        ));
    }
    // Left behind by windows this mask had before, these would show again.
    for name in [turn, inside_out, MASK_COMBINE_PARAMETER] {
        if effect.parameters.contains_key(name) {
            operations.push(set(name, 0));
        }
        operations.extend(clear(name));
    }
    operations.extend(SINGLE_SHAPE_KEYS.into_iter().filter_map(clear));
    operations
}
