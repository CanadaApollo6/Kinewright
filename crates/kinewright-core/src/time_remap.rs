//! MO4: which source frame a clip shows at each of its own frames.
//!
//! A clip plays at one constant speed, or follows a curve. Every mapping
//! between a clip's frames and its source's goes through [`ClipTimeMap`], so
//! code that only knows the constant case does not compile.

use std::{cmp::Ordering, ops::Range};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AutomationCurve, Clip, FrameRounding, Keyframe, KeyframeInterpolation, OpError, Rational,
    TimeCode, TimeMappingError, map_frames_with_rounding, map_source_range_to_project,
    speed_scaled_fps,
};

/// Source positions are stored in thousandths of a source frame.
pub const MILLI_FRAMES: i64 = 1_000;
/// The most points one speed curve may have.
pub const TIME_REMAP_KEYS_MAX: usize = 4_096;
/// How far a point may lie from the clip's first frame, about 25 days at 30 fps.
pub const TIME_REMAP_FRAMES_MAX: i64 = 1 << 26;
/// How far into a source a point may reach, in thousandths of a frame.
pub const TIME_REMAP_POSITION_MAX: i64 = 1 << 36;

/// The timing curve a change of speed is stored as: elapsed time runs evenly
/// and only progress bends, so a cubic draws an exact parabola or cubic.
pub(crate) const EVEN_TIME: (u8, u8) = (85, 170);

const BEFORE_SOURCE: &str = "the speed curve plays past the start of the source";
const PAST_SOURCE: &str = "the speed curve plays past the end of the source";

/// What a clip shows between two source frames.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrameSampling {
    /// The frame it has reached.
    #[default]
    Nearest,
    /// A mix of the frame it has reached and the next one.
    Blend,
}

impl FrameSampling {
    // Serde's `skip_serializing_if` callbacks receive references to the fields.
    #[allow(clippy::trivially_copy_pass_by_ref)]
    const fn is_nearest(&self) -> bool {
        matches!(self, Self::Nearest)
    }
}

/// Fractions of a thousandth of a source frame at each speed point.
/// Each remainder belongs to the point at the same index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimeRemapFractions {
    pub divisor: u64,
    pub remainders: Vec<u64>,
}

impl TimeRemapFractions {
    pub(super) fn for_points(
        divisor: u64,
        remainders: impl Iterator<Item = u64>,
    ) -> Option<Box<Self>> {
        if divisor <= 1 {
            return None;
        }
        let remainders = remainders.collect::<Vec<_>>();
        remainders.iter().any(|&part| part != 0).then(|| {
            Box::new(Self {
                divisor,
                remainders,
            })
        })
    }
}

/// A clip's changing speed.
///
/// `curve` gives a position in the source, in thousandths of a source frame,
/// for each frame of the clip. A steeper line plays faster, a flat one holds a
/// frame, and one that falls runs backwards. Points outside the clip are kept,
/// so a trim never changes what plays. The clip lasts `duration`, whatever the
/// curve does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimeRemap {
    /// Points in frames from the clip's start (negative before it), valued in
    /// thousandths of a source frame from the start of the source.
    pub curve: AutomationCurve,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fractions: Option<Box<TimeRemapFractions>>,
    /// How long the clip lasts, in frames of its timeline.
    pub duration: TimeCode,
    #[serde(default, skip_serializing_if = "FrameSampling::is_nearest")]
    #[schemars(default)]
    pub sampling: FrameSampling,
}

/// What a clip shows at one of its frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceMoment {
    pub frame: TimeCode,
    /// How much of the next source frame to mix in, in thousandths. Zero
    /// unless the clip blends.
    pub next: u16,
}

/// How a clip's own frames map to its source's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipTimeMap<'a> {
    /// The source runs at this rate, speed included.
    Constant(Rational),
    /// The source follows a curve.
    Remap(&'a TimeRemap),
}

/// How `clip` maps its frames to a source running at `source_fps`. Every
/// mapping for a clip goes through this. Never scale a rate at a call site.
///
/// # Errors
/// Returns [`TimeMappingError`] when the clip's speed gives an invalid rate.
pub fn clip_time_map(
    source_fps: Rational,
    clip: &Clip,
) -> Result<ClipTimeMap<'_>, TimeMappingError> {
    match &clip.time_remap {
        Some(remap) => Ok(ClipTimeMap::Remap(remap)),
        None => crate::speed_scaled_fps(source_fps, clip.speed_percent).map(ClipTimeMap::Constant),
    }
}

impl ClipTimeMap<'_> {
    /// What the clip shows at its own frame `local`. `source` is the clip's
    /// range, and `fps` the rate of the timeline it is on.
    ///
    /// # Errors
    /// Returns [`TimeMappingError`] for a frame before the clip or an overflow.
    pub fn moment(
        &self,
        source: &Range<TimeCode>,
        local: TimeCode,
        fps: Rational,
    ) -> Result<SourceMoment, TimeMappingError> {
        let last = source.end.0.saturating_sub(1);
        match self {
            Self::Constant(rate) => {
                let offset = map_frames_with_rounding(local, fps, *rate, FrameRounding::Floor)?;
                let frame = source
                    .start
                    .checked_add(offset)
                    .ok_or(TimeMappingError::Overflow)?;
                Ok(SourceMoment {
                    frame: TimeCode(frame.0.min(last)),
                    next: 0,
                })
            }
            Self::Remap(remap) => Ok(remap.moment(source, local)),
        }
    }

    /// The runs of the clip's own frames that show the `wanted` frames of its
    /// source, which lie in the clip's range `source`. A slowed clip holds each
    /// of them for several frames. A constant speed gives one run, empty when
    /// it skips them all.
    ///
    /// # Errors
    /// Returns [`TimeMappingError`] on overflow.
    pub fn showing(
        &self,
        source: &Range<TimeCode>,
        wanted: &Range<TimeCode>,
        fps: Rational,
    ) -> Result<Vec<Range<TimeCode>>, TimeMappingError> {
        match self {
            Self::Constant(rate) => {
                let at = |frame: TimeCode| {
                    let offset = frame
                        .checked_sub(source.start)
                        .ok_or(TimeMappingError::Overflow)?;
                    map_frames_with_rounding(offset, *rate, fps, FrameRounding::Ceil)
                };
                Ok(vec![at(wanted.start)?..at(wanted.end)?])
            }
            Self::Remap(remap) => Ok(remap.showing(source, wanted)),
        }
    }
}

/// The source clock before the first change of speed. The two rates
/// each have 32-bit parts. Their product fits in 64 bits, and moving a
/// legal point by that many thousandths fits in 128 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SourceClock {
    start: i64,
    step: i128,
    pub(super) divisor: u64,
}

impl SourceClock {
    pub(super) fn new(clip: &Clip, source: Rational, fps: Rational) -> Option<Self> {
        let rate = speed_scaled_fps(source, clip.speed_percent).ok()?;
        let divisor = u64::from(rate.denominator()) * u64::from(fps.numerator());
        (divisor != 0).then_some(Self {
            start: clip.source_range.start.0.checked_mul(MILLI_FRAMES)?,
            step: i128::from(rate.numerator())
                * i128::from(fps.denominator())
                * i128::from(MILLI_FRAMES),
            divisor,
        })
    }

    pub(super) fn position(self, at: i64) -> Option<(i64, u64)> {
        let distance = self.step.checked_mul(i128::from(at))?;
        let unit = i128::from(self.divisor);
        Some((
            self.start
                .checked_add(i64::try_from(distance.div_euclid(unit)).ok()?)?,
            u64::try_from(distance.rem_euclid(unit)).ok()?,
        ))
    }

    // Early speed lines rounded the outside positions up, then sampled
    // their straight chord for each added point. Recognise only that exact
    // construction, so the original unplayed cut can still be reopened.
    pub(super) fn rounded_bounds(self, remap: &TimeRemap) -> Option<(usize, usize)> {
        let keys = &remap.curve.keyframes;
        let [first, .., last] = keys.as_slice() else {
            return None;
        };
        let rounds_to = |&i: &usize| {
            let key = keys[i];
            self.position(key.at.0).is_some_and(|(value, part)| {
                value.checked_add(i64::from(part != 0)) == Some(key.value)
            })
        };
        // Beyond either saved end, playback holds that exact position.
        // Linked points can divide only this hold outside the saved chord.
        let holds = |place| move |&i: &usize| remap.remainder(i) == 0 && keys[i].value == place;
        if first.value >= last.value
            || keys
                .iter()
                .any(|key| key.interpolation != KeyframeInterpolation::Linear)
        {
            return None;
        }
        // Several times can round up to one place at low rates. Keep
        // the bounds closest to the visible clip if the chord still fits.
        let mut starts = (0..keys.len())
            .take_while(holds(first.value))
            .filter(|&i| keys[i].at < TimeCode::ZERO)
            .filter(rounds_to);
        let mut ends = (0..keys.len())
            .rev()
            .take_while(holds(last.value))
            .filter(|&i| keys[i].at >= remap.duration)
            .filter(rounds_to);
        let (first, last) = (starts.next()?, ends.next()?);
        let (left, right) = (starts.last().unwrap_or(first), ends.last().unwrap_or(last));
        [(left, right), (first, right), (left, last), (first, last)]
            .into_iter()
            .find(|&(a, b)| remap.matches_chord(a, b))
    }

    pub(super) fn matches(self, remap: &TimeRemap) -> bool {
        let keys = &remap.curve.keyframes;
        let [first, .., last] = keys.as_slice() else {
            return false;
        };
        // A recording-rate conversion may cancel common factors. The
        // clock is determined by the positions, not the spelling of a fraction.
        let unit = remap.fractions.as_ref().map_or(1, |parts| parts.divisor);
        first.at < TimeCode::ZERO
            && last.at >= remap.duration
            && first.value < last.value
            && keys.iter().enumerate().all(|(index, key)| {
                key.interpolation == KeyframeInterpolation::Linear
                    && self.position(key.at.0).is_some_and(|(place, part)| {
                        place == key.value
                            && u128::from(part) * u128::from(unit)
                                == u128::from(remap.remainder(index)) * u128::from(self.divisor)
                    })
            })
    }
}

impl Clip {
    /// Whether the curve only adds points to this clip's constant speed.
    /// Multiple source cuts can give the same duration and the same pictures.
    pub(crate) fn has_constant_clock(&self, source: Rational, fps: Rational) -> bool {
        let Some(remap) = &self.time_remap else {
            return true;
        };
        if remap.sampling != FrameSampling::Nearest || remap.curve.keyframes.len() < 3 {
            return false;
        }
        let Ok(rate) = speed_scaled_fps(source, self.speed_percent) else {
            return false;
        };
        map_source_range_to_project(self.source_range.clone(), rate, fps) == Ok(remap.duration)
            && SourceClock::new(self, source, fps)
                .is_some_and(|clock| clock.matches(remap) || clock.rounded_bounds(remap).is_some())
    }

    /// Whether the clip plays its source at its natural speed throughout. One
    /// that does not is silent, and its words and cuts do not line up with it.
    #[must_use]
    pub const fn plays_in_real_time(&self) -> bool {
        self.speed_percent == 100 && self.time_remap.is_none()
    }
}

/// The source position at frame `at`, in thousandths of a source frame.
///
/// The one kernel behind every remapped frame. It holds the first and last
/// points outside them, and always rounds down, so a line drawn through two
/// exact positions gives the same whole frame a constant speed does.
/// Within the bounds [`TimeRemap::check`] enforces nothing here can overflow.
///
/// # Panics
/// On an empty curve, which [`TimeRemap::check`] refuses.
#[must_use]
pub fn source_position(keys: &[Keyframe], at: i64) -> i64 {
    let (from, moved, whole) = position_parts(keys, at);
    from + i64::try_from(moved.div_euclid(whole)).expect("a position lies between its two points")
}

/// [`source_position`] rounded up. A new point goes here, so that no frame
/// after it plays a hair early.
pub(crate) fn source_position_up(keys: &[Keyframe], at: i64) -> i64 {
    let (from, moved, whole) = position_parts(keys, at);
    let moved = -(-moved).div_euclid(whole);
    from + i64::try_from(moved).expect("a position lies between its two points")
}

/// The value of the point before `at`, and how far past it the position is, as
/// a fraction.
fn position_parts(keys: &[Keyframe], at: i64) -> (i64, i128, i128) {
    let after = keys.partition_point(|key| key.at.0 <= at);
    if after == 0 {
        return (keys[0].value, 0, 1);
    }
    let start = keys[after - 1];
    let Some(end) = keys.get(after) else {
        return (start.value, 0, 1);
    };
    let span = i128::from(end.at.0 - start.at.0);
    let offset = i128::from(at - start.at.0);
    let (part, whole) = progress(start.interpolation, offset, span);
    let travel = i128::from(end.value) - i128::from(start.value);
    (start.value, travel * part, whole)
}

/// How far along a segment is after `offset` of its `span` frames, as a
/// fraction. Exact for every kind except a hand-drawn timing curve, which has
/// the millionth steps every other curve in the project has.
pub(crate) fn progress(kind: KeyframeInterpolation, offset: i128, span: i128) -> (i128, i128) {
    let left = span - offset;
    match kind {
        KeyframeInterpolation::Hold => (0, 1),
        KeyframeInterpolation::Linear => (offset, span),
        KeyframeInterpolation::EaseIn => (offset * offset, span * span),
        KeyframeInterpolation::EaseOut => (offset * (span + left), span * span),
        KeyframeInterpolation::EaseInOut => (
            offset * offset * (3 * span - 2 * offset),
            span * span * span,
        ),
        KeyframeInterpolation::Bezier { x1, y1, x2, y2 } if (x1, x2) == EVEN_TIME => {
            let (y1, y2) = (i128::from(y1), i128::from(y2));
            let bend = 3 * offset * left * (left * y1 + offset * y2);
            let full = i128::from(u8::MAX);
            (
                bend + full * offset * offset * offset,
                full * span * span * span,
            )
        }
        KeyframeInterpolation::Bezier { x1, y1, x2, y2 } => {
            let scale = i128::from(crate::CURVE_SCALE);
            let eased = |kind, offset: i128| {
                let elapsed = i64::try_from(offset * scale / span).unwrap_or(crate::CURVE_SCALE);
                i128::from(crate::ease_kernel(elapsed, kind))
            };
            // The steps round down, so a curve and the same curve read from its
            // other end are both worked out from the same one of the two. The
            // clip then shows exactly the same frames either way.
            let (full, turned) = (u8::MAX, backwards(kind));
            let mine = (x1, y1, x2, y2);
            let other = (full - x2, full - y2, full - x1, full - y1);
            match mine.cmp(&other).then(offset.cmp(&left)) {
                Ordering::Less => (eased(kind, offset), scale),
                Ordering::Equal => (1, 2),
                Ordering::Greater => (scale - eased(turned, left), scale),
            }
        }
    }
}

/// The whole source frame a position lies in.
#[must_use]
pub(crate) const fn frame_of(position: i64) -> i64 {
    position.div_euclid(MILLI_FRAMES)
}

/// Quotient and remainder of weight × units / full. A cubic's largest
/// weight is 255 × (2²⁷)³, below 2⁸⁹. Multiplying it by the high and low
/// 32 bits separately keeps even the widest valid divisor within i128.
pub(super) fn weighted_units(weight: i128, units: u64, full: i128) -> (i128, i128) {
    const BASE: i128 = 1 << 32;
    if let Some(value) = weight.checked_mul(i128::from(units)) {
        return (value / full, value % full);
    }
    let high = weight * (i128::from(units) / BASE);
    let low = (high % full) * BASE + weight * (i128::from(units) % BASE);
    (high / full * BASE + low / full, low % full)
}

impl TimeRemap {
    /// The position at clip frame `local`, in thousandths of a source frame.
    #[must_use]
    pub fn position(&self, local: TimeCode) -> i64 {
        self.split_position(local).0
    }

    /// Whether this frame belongs to an explicit Hold segment.
    #[must_use]
    pub fn holds_at(&self, local: TimeCode) -> bool {
        let keys = &self.curve.keyframes;
        let next = keys.partition_point(|key| key.at <= local);
        next > 0 && next < keys.len() && keys[next - 1].interpolation == KeyframeInterpolation::Hold
    }

    /// Explicit Hold segments clipped to the requested half-open frame range.
    pub fn held_intervals(&self, frames: Range<TimeCode>) -> impl Iterator<Item = Range<TimeCode>> {
        let keys = &self.curve.keyframes;
        let start = keys
            .partition_point(|key| key.at <= frames.start)
            .saturating_sub(1);
        keys[start..]
            .windows(2)
            .take_while(move |pair| pair[0].at < frames.end)
            .filter(|pair| pair[0].interpolation == KeyframeInterpolation::Hold)
            .map(move |pair| pair[0].at.max(frames.start)..pair[1].at.min(frames.end))
            .filter(|range| !range.is_empty())
    }

    fn audio_boundary(&self, local: TimeCode) -> i64 {
        let previous = TimeCode(local.0.saturating_sub(1));
        let here = self.position(local);
        if self.holds_at(previous) {
            here
        } else {
            here.max(self.position(previous))
        }
    }

    fn audio_turn(&self, at: TimeCode) -> Option<i64> {
        let previous = TimeCode(at.0 - 1);
        if self.holds_at(at) || self.holds_at(previous) {
            return None;
        }
        let here = i128::from(self.position(at));
        let left = i128::from(self.position(previous)) - here;
        let right = i128::from(self.position(TimeCode(at.0 + 1))) - here;
        if left * right <= 0 {
            return None;
        }
        let crossing = here + (left * right * left.signum()).div_euclid((left + right).abs());
        i64::try_from(crossing).ok()
    }

    /// Bounds of the sound between two clip frames, in thousandths of a
    /// source frame. Reverse sound starts at the trailing edge of the picture.
    /// At a turn the forward and reverse edges can cross between frames.
    #[must_use]
    pub fn audio_bounds(&self, first: TimeCode, last: TimeCode) -> (i64, i64) {
        let a = self.audio_boundary(first);
        let b = self.audio_boundary(last);
        let (mut low, mut high) = (a.min(b), a.max(b));
        let keys = &self.curve.keyframes;
        let start = keys.partition_point(|k| k.at < first);
        for key in keys[start..].iter().take_while(|k| k.at <= last) {
            if key.at < last
                && let Some(crossing) = self.audio_turn(key.at)
            {
                low = low.min(crossing);
            }
            for at in [key.at.0 - 1, key.at.0, key.at.0 + 1] {
                if first.0 < at && at < last.0 {
                    let edge = self.audio_boundary(TimeCode(at));
                    low = low.min(edge);
                    high = high.max(edge);
                }
            }
        }
        (low, high)
    }

    pub(super) fn split_position(&self, local: TimeCode) -> (i64, u64) {
        let (place, part, ..) = self.position_with_residue(local);
        (place, part)
    }

    fn matches_chord(&self, left: usize, right: usize) -> bool {
        let keys = &self.curve.keyframes;
        // Later insertions can divide the chord between two saved points
        // exactly, including below one thousandth. Check every such split
        // against those two points before accepting the saved cut.
        let divisor = self
            .fractions
            .as_ref()
            .map_or(1, |parts| i128::from(parts.divisor));
        let mut start = left;
        for i in self.rounded_anchors((left, right)).skip(1) {
            let key = &keys[i];
            for j in start + 1..i {
                let (base, travel, span) = position_parts(&[keys[start], *key], keys[j].at.0);
                if i128::from(keys[j].value - base) != travel.div_euclid(span)
                    || i128::from(self.remainder(j)) * span != travel.rem_euclid(span) * divisor
                {
                    return false;
                }
            }
            start = i;
        }
        start == right
    }

    // The unrounded points were added later between the saved anchors.
    pub(super) fn rounded_anchors(
        &self,
        (left, right): (usize, usize),
    ) -> impl Iterator<Item = usize> + '_ {
        let keys = &self.curve.keyframes;
        let ends = [keys[left], keys[right]];
        (left..=right).filter(move |&i| {
            self.remainder(i) == 0 && keys[i].value == source_position_up(&ends, keys[i].at.0)
        })
    }

    // The divisor is shared by every point, so only a factor of all
    // remainders can cancel without changing a position.
    pub(super) fn reduce_units(&mut self) -> u64 {
        let mut reduce = 1;
        if let Some(parts) = &mut self.fractions {
            reduce = parts
                .remainders
                .iter()
                .copied()
                .fold(parts.divisor, crate::audible::gcd);
            if reduce > 1 {
                parts.divisor /= reduce;
                for part in &mut parts.remainders {
                    *part /= reduce;
                }
            }
        }
        reduce
    }

    // A point between stored positions can require a finer unit. Cancel
    // factors common to all the old points before expanding their unit.
    pub(super) fn inserted_position(&mut self, at: TimeCode) -> Option<(i64, u64, u64, u64)> {
        let reduce = self.reduce_units();
        let (place, part, residue, span) = self.position_with_residue(at);
        let common = crate::time::gcd_i128(residue, span);
        let factor = u64::try_from(span / common).ok()?;
        let unit = self.fractions.as_ref().map_or(1, |parts| parts.divisor);
        unit.checked_mul(factor)?;
        Some((
            place,
            part * factor + u64::try_from(residue / common).ok()?,
            factor,
            reduce,
        ))
    }

    // Whole thousandths, whole units of the stored divisor, and the
    // remaining fraction of one such unit. Playback needs only the first.
    pub(super) fn position_with_residue(&self, local: TimeCode) -> (i64, u64, i128, i128) {
        let keys = &self.curve.keyframes;
        let Some(parts) = self.fractions.as_deref() else {
            let (from, moved, full) = position_parts(keys, local.0);
            return (
                from + i64::try_from(moved.div_euclid(full)).expect("bounded travel"),
                0,
                moved.rem_euclid(full),
                full,
            );
        };
        let next = keys.partition_point(|key| key.at <= local);
        if next == 0 || next == keys.len() {
            let i = next.saturating_sub(1);
            return (keys[i].value, parts.remainders[i], 0, 1);
        }
        let (left, right) = (keys[next - 1], keys[next]);
        if left.at == local {
            return (left.value, parts.remainders[next - 1], 0, 1);
        }
        Self::between(
            [left, right],
            [parts.remainders[next - 1], parts.remainders[next]],
            parts.divisor,
            local,
        )
    }

    pub(super) fn between(
        [left, right]: [Keyframe; 2],
        [first, last]: [u64; 2],
        divisor: u64,
        local: TimeCode,
    ) -> (i64, u64, i128, i128) {
        if local == right.at {
            return (right.value, last, 0, 1);
        }
        let span = i128::from(right.at.0 - left.at.0);
        let at = i128::from(local.0 - left.at.0);
        let (part, full) = progress(left.interpolation, at, span);
        let travel = i128::from(right.value - left.value) * part;
        let unit = i128::from(divisor);
        // Apply the same easing to each endpoint's fractional part.
        let weights = [
            (travel.rem_euclid(full), divisor),
            (full - part, first),
            (part, last),
        ];
        let mut units = 0;
        let mut residue = 0;
        for (weight, count) in weights {
            let (whole, rest) = weighted_units(weight, count, full);
            units += whole;
            residue += rest;
        }
        units += residue / full;
        let moved = travel.div_euclid(full) + units / unit;
        (
            left.value + i64::try_from(moved).expect("between the two source positions"),
            u64::try_from(units % unit).expect("less than one unit"),
            residue % full,
            full,
        )
    }

    pub(super) fn remainder(&self, index: usize) -> u64 {
        self.fractions
            .as_ref()
            .map_or(0, |parts| parts.remainders[index])
    }

    fn moment(&self, source: &Range<TimeCode>, local: TimeCode) -> SourceMoment {
        let position = self.position(local);
        let last = source.end.0.saturating_sub(1);
        let frame = frame_of(position);
        let part = u16::try_from(position.rem_euclid(MILLI_FRAMES)).unwrap_or(0);
        let mixes = self.sampling == FrameSampling::Blend && frame >= source.start.0;
        SourceMoment {
            frame: TimeCode(frame.min(last).max(source.start.0)),
            next: if mixes && frame < last { part } else { 0 },
        }
    }

    /// Check the curve by itself, whatever clip it is on.
    ///
    /// # Errors
    /// Returns what is wrong with it.
    pub fn check(&self) -> Result<(), &'static str> {
        let keys = &self.curve.keyframes;
        if keys.is_empty() {
            return Err("a speed curve needs at least one point");
        }
        if keys.len() > TIME_REMAP_KEYS_MAX {
            return Err("a speed curve can have at most 4096 points");
        }
        if let Some(parts) = &self.fractions
            && (parts.divisor == 0
                || parts.remainders.len() != keys.len()
                || parts.remainders.iter().any(|&value| value >= parts.divisor))
        {
            return Err("each speed point needs a fraction between zero and one");
        }
        if self.curve.motion.is_some() {
            return Err("a speed curve cannot refit itself to a new length");
        }
        if keys
            .iter()
            .any(|key| (key.tangent_in, key.tangent_out) != (0, 0))
        {
            return Err("the points of a speed curve have no tangents");
        }
        if keys.windows(2).any(|pair| pair[1].at <= pair[0].at) {
            return Err("the points of a speed curve must be in time order");
        }
        if self.duration.0 < 1 {
            return Err("a clip with a speed curve must last at least one frame");
        }
        if self.duration.0 > TIME_REMAP_FRAMES_MAX {
            return Err("a clip with a speed curve is too long");
        }
        if keys
            .iter()
            .any(|key| key.at.0.unsigned_abs() > TIME_REMAP_FRAMES_MAX.unsigned_abs())
        {
            return Err("a point of the speed curve is too far from the clip");
        }
        if keys
            .iter()
            .any(|key| key.value.unsigned_abs() > TIME_REMAP_POSITION_MAX.unsigned_abs())
        {
            return Err("a point of the speed curve is too far into the source");
        }
        Ok(())
    }

    /// The lowest and highest source positions reached up to the clip's frame
    /// `last`, however far out of the source they lie. A segment never leaves
    /// the span of its two ends, so only the points and the edges matter.
    fn places_reached(&self, last: i64) -> (i64, i64) {
        let mut low = self.position(TimeCode(0));
        let mut high = low;
        if last == 0 {
            return (low, high);
        }
        let mut include = |place| {
            low = low.min(place);
            high = high.max(place);
        };
        include(self.position(TimeCode(last)));

        let keys = &self.curve.keyframes;
        let first = keys.partition_point(|key| key.at.0 <= 0);
        let past = keys.partition_point(|key| key.at.0 <= last);
        let mut previous = 0;
        for key in &keys[first..past] {
            // The frame before a point ends a hold. Consecutive points already cover it.
            let before = key.at.0 - 1;
            if before > previous {
                include(self.position(TimeCode(before)));
            }
            // At a point, even a fractional position rounds down to its stored value.
            include(key.value);
            previous = key.at.0;
        }
        (low, high)
    }

    /// The source frames the clip shows, first to one past the last, with the
    /// frame mixed into the last one. `end` is where the source stops, if it
    /// does.
    ///
    /// The clip's last frame may round one past the end, and then shows the
    /// source's last frame. No frame before it may.
    ///
    /// # Errors
    /// Returns what is wrong with the curve, or that it leaves the source.
    pub fn source_range(&self, end: Option<TimeCode>) -> Result<Range<TimeCode>, &'static str> {
        self.check()?;
        let last = self.duration.0 - 1;
        let (lowest, highest) = self.places_reached(last);
        let (low, high) = (frame_of(lowest), frame_of(highest));
        if low < 0 {
            return Err(BEFORE_SOURCE);
        }
        let leaves = |end: TimeCode| {
            high > end.0 || (last > 0 && frame_of(self.places_reached(last - 1).1) >= end.0)
        };
        if end.is_some_and(leaves) {
            return Err(PAST_SOURCE);
        }
        let past = high + 1;
        let mixes = self.sampling == FrameSampling::Blend && highest.rem_euclid(MILLI_FRAMES) != 0;
        let past = match end {
            Some(end) => (past + i64::from(mixes)).min(end.0),
            None => past + i64::from(mixes),
        };
        if past <= low {
            return Err(PAST_SOURCE);
        }
        Ok(TimeCode(low)..TimeCode(past))
    }

    /// Every run of clip frames that shows one of the `wanted` source frames,
    /// in order.
    fn showing(&self, source: &Range<TimeCode>, wanted: &Range<TimeCode>) -> Vec<Range<TimeCode>> {
        let shown = |local| self.moment(source, TimeCode(local)).frame;
        let end = self.duration.0;
        // The curve only turns at a point, and a held stretch ends the frame
        // before one, so between these it goes one way.
        let mut stops: Vec<i64> = (self.curve.keyframes.iter())
            .flat_map(|key| [key.at.0, key.at.0 + 1])
            .filter(|at| (1..end).contains(at))
            .chain([end])
            .collect();
        stops.dedup();
        let mut runs: Vec<Range<TimeCode>> = Vec::new();
        let mut from = 0;
        for to in stops {
            let rising = shown(from) <= shown(to - 1);
            let first = |reached: &dyn Fn(TimeCode) -> bool| {
                let (mut low, mut high) = (from, to);
                while low < high {
                    let middle = low + (high - low) / 2;
                    if reached(shown(middle)) {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                TimeCode(low)
            };
            let run = if rising {
                first(&|at| at >= wanted.start)..first(&|at| at >= wanted.end)
            } else {
                first(&|at| at < wanted.end)..first(&|at| at < wanted.start)
            };
            from = to;
            if run.is_empty() {
                continue;
            }
            match runs.last_mut() {
                Some(last) if last.end == run.start => last.end = run.end,
                _ => runs.push(run),
            }
        }
        runs
    }

    /// The same frames in the opposite order.
    ///
    /// # Errors
    /// Returns why the curve cannot be turned round. A held stretch takes one
    /// more point backwards, and a point far before the clip lands after it.
    pub fn mirrored(&self) -> Result<Self, &'static str> {
        self.check()?;
        let last = self.duration.0 - 1;
        let keys = &self.curve.keyframes;
        let mut keyframes = Vec::with_capacity(keys.len());
        let mut fractions = self.fractions.as_ref().map(|parts| {
            Box::new(TimeRemapFractions {
                divisor: parts.divisor,
                remainders: Vec::with_capacity(keys.len()),
            })
        });
        for (index, key) in keys.iter().enumerate().rev() {
            if let Some(parts) = &mut fractions {
                parts.remainders.push(self.remainder(index));
            }
            // The segment that led up to this point now leads away from it.
            let before = index.checked_sub(1).map(|before| keys[before]);
            let shape = before.map_or(KeyframeInterpolation::Linear, |key| key.interpolation);
            let at = TimeCode(last - key.at.0);
            keyframes.push(Keyframe {
                at,
                interpolation: backwards(shape),
                ..*key
            });
            if let Some(before) = before
                && shape == KeyframeInterpolation::Hold
                && key.at.0 - before.at.0 > 1
            {
                // It held the other end's frame right up to this one.
                if let Some(parts) = &mut fractions {
                    parts.remainders.push(self.remainder(index - 1));
                }
                keyframes.push(Keyframe {
                    at: TimeCode(at.0 + 1),
                    value: before.value,
                    interpolation: KeyframeInterpolation::Hold,
                    ..*key
                });
            }
        }
        if keyframes.len() > TIME_REMAP_KEYS_MAX {
            return Err("reversed, the speed curve would need more than 4096 points");
        }
        let mirrored = Self {
            fractions,
            curve: AutomationCurve {
                keyframes,
                motion: None,
            },
            duration: self.duration,
            sampling: self.sampling,
        };
        mirrored.check()?;
        Ok(mirrored)
    }

    /// How many more frames an end of the clip could show, up to `most`, before
    /// the curve leaves the source, which stops at `end` if it does.
    #[must_use]
    pub fn spare(&self, end: Option<TimeCode>, at_start: bool, most: i64) -> i64 {
        let plays = |more: i64| {
            let delta = TimeCode(if at_start { -more } else { 0 });
            let duration = TimeCode(self.duration.0.saturating_add(more));
            self.trimmed(delta, duration).source_range(end).is_ok()
        };
        let (mut good, mut bad) = (0, most.clamp(0, TIME_REMAP_FRAMES_MAX) + 1);
        while bad - good > 1 {
            let middle = good + (bad - good) / 2;
            if plays(middle) {
                good = middle;
            } else {
                bad = middle;
            }
        }
        good
    }

    /// The same curve for a clip whose first frame moves by `delta` and that
    /// lasts `duration`. Every frame it still has shows what it showed.
    #[must_use]
    pub fn trimmed(&self, delta: TimeCode, duration: TimeCode) -> Self {
        Self {
            fractions: self.fractions.clone(),
            curve: crate::rebase_clip_curve_keep_outside(&self.curve, delta),
            duration,
            sampling: self.sampling,
        }
    }
}

/// A segment's shape, read from its other end.
const fn backwards(shape: KeyframeInterpolation) -> KeyframeInterpolation {
    match shape {
        KeyframeInterpolation::EaseIn => KeyframeInterpolation::EaseOut,
        KeyframeInterpolation::EaseOut => KeyframeInterpolation::EaseIn,
        KeyframeInterpolation::Bezier { x1, y1, x2, y2 } => KeyframeInterpolation::Bezier {
            x1: u8::MAX - x2,
            y1: u8::MAX - y2,
            x2: u8::MAX - x1,
            y2: u8::MAX - y1,
        },
        other => other,
    }
}

/// The range a clip plays once it has one speed. A curve that mixes frames can
/// reach one more than the clip shows.
pub(crate) fn range_at_one_speed(clip: &Clip) -> Range<TimeCode> {
    let mixing = (clip.time_remap.as_deref()).filter(|it| it.sampling == FrameSampling::Blend);
    mixing
        .and_then(|remap| {
            let mut plain = remap.clone();
            plain.sampling = FrameSampling::Nearest;
            plain.source_range(Some(clip.source_range.end)).ok()
        })
        .unwrap_or_else(|| clip.source_range.clone())
}

/// Why a clip cannot have the speed curve it has or was given.
pub(crate) fn refused(clip: &Clip, reason: &'static str) -> OpError {
    OpError::InvalidTimeRemap {
        clip: clip.id,
        reason,
    }
}

#[cfg(test)]
#[path = "time_remap_tests.rs"]
mod tests;
