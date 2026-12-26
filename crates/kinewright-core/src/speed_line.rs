//! MO4: a clip's speed as a line with points on it, which is how a person
//! draws a speed ramp.
//!
//! The line says how fast the clip plays at each of its frames. Between two
//! points it is straight, so the clip's place in its source, which is what a
//! [`TimeRemap`] stores, is a parabola there. Edits keep the pictures: a
//! stretch that gets slower lasts longer, and everything after it moves.

use crate::{
    AutomationCurve, Clip, Document, FrameSampling, Keyframe, KeyframeInterpolation, MILLI_FRAMES,
    OpError, Rational, TIME_REMAP_FRAMES_MAX, TIME_REMAP_KEYS_MAX, TimeCode, TimeRemap,
    time_remap::{
        EVEN_TIME, SourceClock, TIME_REMAP_POSITION_MAX, refused, source_position,
        source_position_up,
    },
};

mod eased;
mod linked;

pub use linked::make_room;

/// Real time. Speeds are in hundredths of a percent, negative backwards.
pub const REAL_TIME: i64 = 10_000;
/// The fastest a point can be, either way.
pub const SPEED_POINT_MAX: i64 = 100_000;
/// How far a line runs on past its clip, so a trim can bring the rest back.
const REACH: i64 = 1 << 20;
/// No place, speed or number of frames is worked out past this. It is far more
/// than a curve may hold, and leaves room to add and multiply.
const FARTHEST: i64 = 1 << 40;
/// A trim can hide millions of samples. Bound scans of eased segments.
const MAX_HIDDEN_FRAMES: i64 = 1 << 16;

/// A point of the line a person can see and move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeedPoint {
    /// Which point it is, for an edit.
    pub index: usize,
    /// The clip's own frame it is on.
    pub at: TimeCode,
    /// The speed up to it.
    pub before: i64,
    /// The speed from it on. Different from `before` where the speed jumps.
    pub after: i64,
}

/// Which side of a point an edit takes hold of. Only a jump has two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointSide {
    Both,
    Before,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Knot {
    at: i64,
    /// The place in the source, in thousandths of a frame.
    place: i64,
    remainder: u64,
    before: i64,
    after: i64,
}

/// What an edit asks of the stretch between two knots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stretch {
    /// It plays as it did, drawn this way.
    Kept(KeyframeInterpolation),
    /// It shows the same pictures at its new speed.
    SamePictures,
    /// It lasts this long, and takes pictures from the next stretch.
    Lasts(i64),
}

/// One clip's speed line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedLine {
    /// Thousandths of a source frame for each frame at real time, a fraction.
    rate: (i128, i128),
    source_rate: Rational,
    clock: Option<SourceClock>,
    divisor: u64,
    /// Where the source ends, if it does, in thousandths of a frame.
    end: Option<i64>,
    knots: Vec<Knot>,
    /// One for each two neighbouring knots.
    stretches: Vec<Stretch>,
    duration: i64,
    sampling: FrameSampling,
    /// The curve it was read from.
    opened: Option<Box<Opened>>,
}

/// A stored curve and the line it was read as, so that a line nobody changed
/// gives the very same curve back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opened {
    knots: Vec<Knot>,
    stretches: Vec<Stretch>,
    duration: i64,
    curve: AutomationCurve,
}

fn bounded(value: i128) -> i64 {
    let far = i128::from(FARTHEST);
    i64::try_from(value.clamp(-far, far)).unwrap_or(FARTHEST)
}

fn rounded_up(value: i128, by: i128) -> i64 {
    bounded(value.div_euclid(by) + i128::from(value.rem_euclid(by) != 0))
}

fn nearest(value: i128, by: i128) -> i64 {
    let (value, by) = if by < 0 { (-value, -by) } else { (value, by) };
    bounded((2 * value + by).div_euclid(2 * by))
}

impl SpeedLine {
    /// The line of a clip as it plays now.
    ///
    /// # Errors
    /// Returns [`OpError`] for a clip with no source to play, or one whose
    /// times cannot be worked out.
    pub fn of(document: &Document, clip: &Clip) -> Result<Self, OpError> {
        let Some(source) = document.clip_source(clip)? else {
            return Err(OpError::SpeedOnNonMediaClip(clip.id));
        };
        let (from, to) = (source.fps, document.fps);
        let ratio = |a: Rational, b: Rational| {
            (
                i128::from(a.numerator()) * i128::from(b.denominator()),
                i128::from(a.denominator()) * i128::from(b.numerator()),
            )
        };
        let (numerator, denominator) = ratio(from, to);
        let place = |frame: TimeCode| bounded(i128::from(frame.0) * i128::from(MILLI_FRAMES));
        let mut line = Self {
            rate: (numerator * i128::from(MILLI_FRAMES), denominator),
            source_rate: from,
            clock: SourceClock::new(clip, from, to),
            divisor: 1,
            end: source.end.map(place),
            knots: Vec::new(),
            stretches: Vec::new(),
            duration: document.clip_duration(clip)?.0,
            sampling: FrameSampling::Nearest,
            opened: None,
        };
        if line.duration > TIME_REMAP_FRAMES_MAX {
            return Err(refused(clip, "a clip with a speed curve is too long"));
        }
        let speed = i64::from(clip.speed_percent) * (REAL_TIME / 100);
        if let Some(remap) = &clip.time_remap {
            line.sampling = remap.sampling;
            // A short stretch between rounded positions can suggest another
            // speed even though every point lies on the clip's original line.
            let constant = clip.has_constant_clock(from, to).then_some(speed);
            line.read(remap, constant);
            line.opened = Some(Box::new(Opened {
                knots: line.knots.clone(),
                stretches: line.stretches.clone(),
                duration: line.duration,
                curve: remap.curve.clone(),
            }));
        } else {
            let start = place(clip.source_range.start);
            let knot = |at| Knot {
                remainder: 0,
                at,
                place: start.saturating_add(line.moved(speed, at)),
                before: speed,
                after: speed,
            };
            let shown = Shown {
                start,
                end: knot(line.duration).place,
            };
            line.knots = vec![knot(-1), knot(line.duration)];
            line.stretches = vec![Stretch::SamePictures];
            line.redraw(&[(0, speed, speed, Stretch::SamePictures)], shown);
            if let Some(clock) = line.clock {
                for knot in &mut line.knots {
                    (knot.place, knot.remainder) =
                        clock.position(knot.at).ok_or(OpError::TimeOverflow)?;
                }
                line.divisor = clock.divisor;
            }
        }
        Ok(line)
    }

    /// The common divisor of [`Self::travel`].
    const fn unit(&self) -> i128 {
        2 * REAL_TIME as i128 * self.rate.1
    }

    /// How far the source moves over `frames` between two speeds, times
    /// [`Self::unit`].
    fn travel(&self, from: i64, to: i64, frames: i64) -> i128 {
        self.within((i128::from(from + to) * i128::from(frames)).saturating_mul(self.rate.0))
    }

    /// A place in units, no farther out than one can be.
    fn within(&self, place: i128) -> i128 {
        let far = i128::from(FARTHEST) * self.unit();
        place.clamp(-far, far)
    }

    /// The frames it takes to move `distance`, in units, between two speeds.
    /// Nothing when they do not go that way.
    fn frames_for(&self, distance: i128, from: i64, to: i64) -> Option<i64> {
        let step = i128::from(from + to) * self.rate.0;
        (step != 0 && distance != 0 && (step > 0) == (distance > 0))
            .then(|| nearest(distance, step).clamp(1, REACH))
    }

    /// Read a stored curve. The handles of a parabola are coarse, but its
    /// average speed is not, so one good neighbour makes a ramp exact.
    /// Where the curve starts after the clip does or stops before it, the line
    /// goes on: it holds the frame there, as the clip does.
    fn read(&mut self, remap: &TimeRemap, constant: Option<i64>) {
        let keys = &remap.curve.keyframes;
        self.divisor = remap.fractions.as_ref().map_or(1, |parts| parts.divisor);
        let mut speeds = Vec::new();
        for pair in keys.windows(2) {
            let frames = i128::from(pair[1].at.0 - pair[0].at.0);
            let travel = i128::from(pair[1].value) - i128::from(pair[0].value);
            let average = nearest(
                travel * i128::from(REAL_TIME) * self.rate.1,
                frames * self.rate.0,
            );
            // What rounding both places to a thousandth can add.
            let slack = nearest(
                i128::from(REAL_TIME) * self.rate.1 * 3,
                frames * self.rate.0,
            ) + 1;
            let mut ends = ends(
                pair[0].interpolation,
                constant.unwrap_or_else(|| neat(average, slack)),
            );
            if !ends.straight
                && matches!(pair[0].interpolation, KeyframeInterpolation::Bezier { .. })
            {
                let span = pair[1].at.0 - pair[0].at.0;
                let at = |offset| eased::speed(pair[0].interpolation, average, offset, span);
                (ends.from, ends.to) = (at(0), at(span - 1));
            }
            speeds.push(ends);
            self.stretches.push(Stretch::Kept(pair[0].interpolation));
        }
        for index in 1..speeds.len() {
            let known = speeds[index - 1];
            meet(&mut speeds[index], known.to, known.sure, false);
        }
        for index in (1..speeds.len()).rev() {
            let known = speeds[index];
            meet(&mut speeds[index - 1], known.from, known.sure, true);
        }
        self.knots = (keys.iter().enumerate())
            .map(|(index, key)| {
                let left = index.checked_sub(1).and_then(|left| speeds.get(left));
                let right = speeds.get(index);
                let after = right.or(left).map_or(0, |ends| ends.from);
                Knot {
                    remainder: remap.remainder(index),
                    at: key.at.0,
                    place: key.value,
                    before: left.map_or(after, |ends| ends.to),
                    after: right.map_or_else(|| left.map_or(0, |ends| ends.to), |ends| ends.from),
                }
            })
            .collect();
        self.cover();
    }

    /// Run the line on to both ends of the clip. One frame is not held, so a
    /// curve from the clip's first frame to its last has its own speed there.
    fn cover(&mut self) {
        let held = |at, source: Knot, speed| Knot {
            remainder: source.remainder,
            at,
            place: source.place,
            before: speed,
            after: speed,
        };
        let level = Stretch::Kept(KeyframeInterpolation::Linear);
        if let Some(first) = self.knots.first_mut().filter(|knot| knot.at >= 0) {
            if first.at > 0 {
                first.before = 0;
            }
            let ahead = held(-1, *first, first.before);
            self.knots.insert(0, ahead);
            self.stretches.insert(0, level);
        }
        let duration = self.duration;
        if let Some(last) = self.knots.last_mut().filter(|knot| knot.at < duration) {
            if last.at < duration - 1 {
                last.after = 0;
            }
            let beyond = held(duration, *last, last.after);
            self.knots.push(beyond);
            self.stretches.push(level);
        }
    }

    /// Whether knot `index` is an end of the line outside the clip. The line
    /// is level up to it, however far away it is.
    fn is_far(&self, index: usize) -> bool {
        let at = self.knots[index].at;
        (index == 0 && at < 0) || (index + 1 == self.knots.len() && at >= self.duration)
    }

    /// The points within the clip.
    pub fn points(&self) -> impl Iterator<Item = SpeedPoint> + '_ {
        (self.knots.iter().enumerate())
            .filter(|(_, knot)| (0..self.duration).contains(&knot.at))
            .map(|(index, knot)| SpeedPoint {
                index,
                at: TimeCode(knot.at),
                before: knot.before,
                after: knot.after,
            })
    }

    /// How long the clip lasts.
    #[must_use]
    pub const fn duration(&self) -> TimeCode {
        TimeCode(self.duration)
    }

    #[must_use]
    pub const fn sampling(&self) -> FrameSampling {
        self.sampling
    }

    pub const fn set_sampling(&mut self, sampling: FrameSampling) {
        self.sampling = sampling;
    }

    /// The stretch frame `at` lies in, if the line is not past an end there.
    fn stretch_at(&self, at: i64) -> Option<usize> {
        let after = self.knots.partition_point(|knot| knot.at <= at);
        (after > 0 && after < self.knots.len()).then(|| after - 1)
    }

    /// Whether the speed runs straight from one end of a stretch to the other.
    fn is_straight(&self, stretch: usize) -> bool {
        match self.stretches[stretch] {
            Stretch::Kept(shape) => ends(shape, REAL_TIME).straight,
            _ => true,
        }
    }

    /// The source frame the clip is at on its frame `at`.
    #[must_use]
    pub fn frame_at(&self, at: TimeCode) -> TimeCode {
        TimeCode(self.whole().position(at).div_euclid(MILLI_FRAMES))
    }

    /// Put a point on the line at frame `at` without changing what plays.
    /// Returns its index, or nothing outside the clip.
    pub fn add_point(&mut self, at: TimeCode) -> Option<usize> {
        let at = at.0;
        if let Some(index) = self.knots.iter().position(|knot| knot.at == at) {
            return Some(index);
        }
        let stretch = self.stretch_at(at)?;
        let speed = self.speed_at(TimeCode(at));
        let mut line = self.whole();
        let (place, remainder) = if let Some(clock) = self.clock.filter(|clock| {
            // Keep reduced units on the exact insertion path below.
            (line.fractions.is_none() || clock.divisor == self.divisor) && clock.matches(&line)
        }) {
            self.divisor = clock.divisor;
            clock.position(at)?
        } else if line.fractions.is_some()
            || self.stretches[stretch] == Stretch::Kept(KeyframeInterpolation::Linear)
        {
            let divisor = line.fractions.as_ref().map_or(1, |parts| parts.divisor);
            let (place, remainder, factor, reduce) = line.inserted_position(TimeCode(at))?;
            let new_unit = (divisor / reduce).checked_mul(factor)?;
            if new_unit != self.divisor {
                for knot in &mut self.knots {
                    knot.remainder = knot.remainder / reduce * factor;
                }
                self.divisor = new_unit;
            }
            (place, remainder)
        } else {
            (source_position_up(&self.keys(), at), 0)
        };
        let (from, to) = (self.knots[stretch], self.knots[stretch + 1]);
        let (left, right) = match self.stretches[stretch] {
            Stretch::Kept(shape) => {
                let (left, right) = cut(shape, at - from.at, to.at - from.at);
                (Stretch::Kept(left), Stretch::Kept(right))
            }
            other => (other, other),
        };
        self.stretches[stretch] = left;
        self.stretches.insert(stretch + 1, right);
        self.knots.insert(
            stretch + 1,
            Knot {
                remainder,
                at,
                place,
                before: speed,
                after: speed,
            },
        );
        Some(stretch + 1)
    }

    /// Set the speed of the stretch at frame `at`, which goes on showing the
    /// same pictures. A ramp moves up or down as a whole. Holding a stretch or
    /// turning it round keeps its length instead.
    pub fn set_speed(&mut self, at: TimeCode, speed: i64) -> bool {
        let Some(stretch) = self.stretch_at(at.0) else {
            return false;
        };
        let (from, to) = (self.knots[stretch].after, self.knots[stretch + 1].before);
        let (from, to) = if from != to && self.is_straight(stretch) {
            let change = speed - self.speed_at(at);
            (from + change, to + change)
        } else {
            (speed, speed)
        };
        let shown = self.shown();
        self.redraw(
            &[(stretch, limited(from), limited(to), Stretch::SamePictures)],
            shown,
        );
        true
    }

    /// Move a point by `frames` and set its speed. Taking one side of a jump
    /// away from the other draws a ramp between them.
    pub fn move_point(&mut self, index: usize, side: PointSide, frames: i64, speed: i64) -> bool {
        if index == 0 || index + 1 >= self.knots.len() {
            return false;
        }
        let knot = self.knots[index];
        let shown = self.shown();
        let speed = limited(speed);
        let (before, after, pulled) = match side {
            PointSide::Both => (speed, speed, false),
            PointSide::Before => (speed, knot.after, frames < 0),
            PointSide::After => (knot.before, speed, frames > 0),
        };
        let frames = self.move_limit(index, frames, before, if pulled { after } else { before });
        if pulled && frames != 0 {
            let twin = Knot {
                before: after,
                after,
                ..knot
            };
            self.knots[index].after = before;
            self.knots.insert(index + 1, twin);
            self.stretches.insert(index, Stretch::SamePictures);
            let mut changes = self.moves(index, frames.min(0), before, before);
            changes[1] = (index, before, after, Stretch::Lasts(frames.abs()));
            let to = self.right_speed(index + 1, after);
            changes.push((index + 1, after, to, Stretch::SamePictures));
            self.redraw(&changes, shown);
            return true;
        }
        let mut changes = self.moves(index, frames, before, after);
        changes.retain(|&(stretch, from, to, _)| {
            let now = (self.knots[stretch].after, self.knots[stretch + 1].before);
            now != (from, to) || frames != 0
        });
        self.redraw(&changes, shown);
        true
    }

    /// The changes on both sides of a point that moves.
    fn moves(&self, index: usize, frames: i64, before: i64, after: i64) -> Vec<Change> {
        let knot = self.knots[index];
        let mut changes = Vec::new();
        if let Some(left) = index.checked_sub(1) {
            let from = if self.is_far(left) {
                before
            } else {
                self.knots[left].after
            };
            let how = if frames == 0 {
                Stretch::SamePictures
            } else {
                Stretch::Lasts(knot.at - self.knots[left].at + frames)
            };
            changes.push((left, from, before, how));
        }
        if index + 1 < self.knots.len() {
            let to = self.right_speed(index, after);
            changes.push((index, after, to, Stretch::SamePictures));
        }
        changes
    }

    /// The speed at the end of the stretch after point `index`.
    fn right_speed(&self, index: usize, after: i64) -> i64 {
        if self.is_far(index + 1) {
            after
        } else {
            self.knots[index + 1].before
        }
    }

    /// How far of `frames` a point can go before it meets a neighbour or uses
    /// up the pictures after it, played between speeds `from` and `to`.
    fn move_limit(&self, index: usize, frames: i64, from: i64, to: i64) -> i64 {
        let knot = self.knots[index];
        let left = match index.checked_sub(1) {
            Some(left) => self.knots[left].at.max(0) + 1 - knot.at,
            None => -knot.at,
        };
        let right = self.knots.get(index + 1).map_or(REACH, |next| {
            let until = if next.at > self.duration {
                self.shown().end
            } else {
                next.place
            };
            let distance = i128::from(until - knot.place) * self.unit();
            self.frames_for(distance, from, to)
                .map_or(REACH, |frames| frames - 1)
        });
        frames.clamp(left.min(0), right.max(0))
    }

    /// Take a point away, leaving the line straight between its neighbours. The
    /// speed at an end of the clip runs on up to the next point. A frame held
    /// there is let go instead.
    pub fn remove_point(&mut self, index: usize) -> bool {
        if index == 0 || index + 1 >= self.knots.len() {
            return false;
        }
        // Solving again from a rounded point can move the two outer keys.
        if let Some(clock) = self.clock {
            let line = self.whole();
            let rounded = clock.rounded_bounds(&line);
            if rounded.is_some() || clock.matches(&line) {
                if let Some(bounds) = rounded
                    && line.fractions.is_some()
                    && !self.rejoin_rounded(&line, bounds, index)
                {
                    return false;
                }
                self.knots.remove(index);
                self.stretches.remove(index);
                return true;
            }
        }
        let shown = self.shown();
        let gone = self.knots[index];
        let (from, to) = (self.knots[index - 1].after, self.knots[index + 1].before);
        let (from, to) = match (self.is_far(index - 1), self.is_far(index + 1)) {
            (true, _) => [if gone.before == 0 {
                gone.after
            } else {
                gone.before
            }; 2]
                .into(),
            (false, true) => [if gone.after == 0 {
                gone.before
            } else {
                gone.after
            }; 2]
                .into(),
            (false, false) => (from, to),
        };
        self.knots.remove(index);
        self.stretches.remove(index);
        self.redraw(&[(index - 1, from, to, Stretch::SamePictures)], shown);
        true
    }

    // Removing a saved anchor changes the chord on which more recent
    // points lie. Move only those points onto the new chord, keeping the
    // cut and every unrelated stretch intact.
    fn rejoin_rounded(&mut self, line: &TimeRemap, bounds: (usize, usize), index: usize) -> bool {
        use crate::audible::gcd;
        let anchors = line.rounded_anchors(bounds).collect::<Vec<_>>();
        let Some(&[left, _, right]) = anchors.windows(3).find(|window| window[1] == index) else {
            return true;
        };
        if right - left == 2 {
            return true;
        }
        let (start, end) = (self.knots[left], self.knots[right]);
        let span = u64::try_from(end.at - start.at).expect("in time order");
        let distance = i128::from(end.place - start.place);
        let reduced = self.knots[..=left]
            .iter()
            .chain(&self.knots[right..])
            .fold(self.divisor, |factor, knot| gcd(factor, knot.remainder));
        let outside = self.divisor / reduced;
        let places = self.knots[left + 1..right]
            .iter()
            .map(|knot| {
                let step = distance * i128::from(knot.at - start.at);
                let whole = i64::try_from(step.div_euclid(i128::from(span)))
                    .expect("between the two source positions");
                let part =
                    u64::try_from(step.rem_euclid(i128::from(span))).expect("less than the span");
                (start.place + whole, part)
            })
            .collect::<Vec<_>>();
        let factor = places
            .iter()
            .enumerate()
            .filter(|(j, _)| j + left + 1 != index)
            .fold(span, |factor, (_, (_, part))| gcd(factor, *part));
        let inside = span / factor;
        let Some(unit) = (outside / gcd(outside, inside)).checked_mul(inside) else {
            return false;
        };
        for (i, knot) in self.knots.iter_mut().enumerate() {
            if i <= left || i >= right {
                knot.remainder = knot.remainder / reduced * (unit / outside);
            } else if i != index {
                let (place, part) = places[i - left - 1];
                knot.place = place;
                knot.remainder = part / factor * (unit / inside);
            }
        }
        self.divisor = unit;
        true
    }

    /// Hold the picture at frame `at` for `frames`, and play on from it after.
    pub fn freeze(&mut self, at: TimeCode, frames: i64) -> bool {
        if frames < 1 || !(0..self.duration).contains(&at.0) {
            return false;
        }
        let clamped = self.clamped_end(at.0, self.duration);
        if clamped.is_some() && at.0 > 0 {
            // The hold can add a point and drop a held endpoint.
            if let Some(mut exact) = self.with_hidden_prefix(at.0, 0)
                && exact.hold_frame(at, frames, clamped)
                && exact.whole().curve.keyframes.len() <= TIME_REMAP_KEYS_MAX
            {
                *self = exact;
                return true;
            }
            if let Some(index) = self.stretch_at(at.0 - 1) {
                self.pin_incoming(index, at.0 - 1, 0);
            }
        }
        self.hold_frame(at, frames, clamped)
    }

    fn clamped_end(&self, at: i64, duration: i64) -> Option<i64> {
        self.end
            .filter(|&end| at == duration - 1 && source_position_up(&self.keys(), at) >= end)
    }

    fn hold_frame(&mut self, at: TimeCode, frames: i64, clamped: Option<i64>) -> bool {
        let Some(index) = self.add_point(at) else {
            return false;
        };
        if let Some(end) = clamped {
            self.pin_last_picture(index, end);
        }
        let knot = self.knots[index];
        self.knots[index].after = 0;
        self.knots.insert(index + 1, Knot { before: 0, ..knot });
        self.stretches
            .insert(index, Stretch::Kept(KeyframeInterpolation::Linear));
        for later in &mut self.knots[index + 1..] {
            later.at += frames;
        }
        self.duration += frames;
        true
    }

    fn pin_last_picture(&mut self, index: usize, end: i64) {
        // Keep cover's held endpoint level so it needs no stored key.
        if self.knots.len() == index + 2
            && self.knots[index + 1].at == self.duration
            && self.knots[index + 1].place == self.knots[index].place
        {
            self.knots[index + 1].place = end - 1;
        }
        self.knots[index].place = end - 1;
    }

    /// Keep the incoming stretch for a later trim. Only the finished
    /// curve tells us whether these extra points fit.
    fn with_hidden_prefix(&self, at: i64, first_visible: i64) -> Option<Self> {
        if at <= 0 {
            return None;
        }
        let index = self.stretch_at(at - 1)?;
        let start = self.knots[index].at;
        let linear = self.stretches[index] == Stretch::Kept(KeyframeInterpolation::Linear);
        if start >= first_visible || (!linear && first_visible - start > MAX_HIDDEN_FRAMES) {
            return None;
        }
        let mut exact = self.clone();
        exact.pin_incoming(index, at - 1, start);
        Some(exact)
    }

    /// Only the last frame may overshoot the source. Moving it back changes
    /// the incoming curve, even when a point is put one frame before it.
    fn pin_incoming(&mut self, index: usize, at: i64, first_frame: i64) {
        let keys = self.keys();
        let (from, to) = (keys[index], keys[index + 1]);
        if from.at.0 == at || from.interpolation == KeyframeInterpolation::Hold {
            return;
        }
        let parts = [self.knots[index].remainder, self.knots[index + 1].remainder];
        let prefix = freeze_prefix([from, to], parts, self.divisor, at, first_frame);
        let pins = prefix[1..]
            .iter()
            .map(|key| {
                let speed = self.speed_at(key.at);
                Knot {
                    remainder: 0,
                    at: key.at.0,
                    place: key.value,
                    before: speed,
                    after: speed,
                }
            })
            .collect::<Vec<_>>();
        let shapes = prefix.iter().map(|key| Stretch::Kept(key.interpolation));
        let next = index + 1;
        self.stretches.splice(index..=index, shapes);
        self.knots.splice(next..next, pins);
    }

    /// Play the whole clip backwards: the same frames in the opposite order.
    ///
    /// # Errors
    /// Returns why the curve cannot be turned round.
    pub fn reverse(&mut self) -> Result<(), &'static str> {
        let mirrored = self.whole().mirrored()?;
        self.stretches.clear();
        self.read(&mirrored, None);
        Ok(())
    }

    /// Slow down to `slow` around the picture at `moment`. `lengths` are the
    /// frames of slowing down, of slow motion and of speeding up again. Returns
    /// the point the slow part starts at.
    ///
    /// # Errors
    /// Returns why the clip has no room for it there.
    pub fn ramp(
        &mut self,
        moment: TimeCode,
        slow: i64,
        lengths: [i64; 3],
    ) -> Result<usize, RampRefusal> {
        let was = self.clone();
        let start = self.place_ramp(moment, slow, lengths)?;
        let missing = self.missing(&was);
        if missing > 0 {
            *self = was;
            return Err(RampRefusal::TooLate(missing));
        }
        Ok(start)
    }

    /// How many frames of the end of `was` this line no longer plays.
    fn missing(&self, was: &Self) -> i64 {
        let last = |line: &Self| {
            let remap = line.remap();
            remap.position(TimeCode(remap.duration.0 - 1))
        };
        let speed = was.speed_at(TimeCode(was.duration - 1));
        let step = self.moved(speed.abs(), 1).max(1);
        (last(was) - last(self)) * speed.signum() / step
    }

    fn place_ramp(
        &mut self,
        moment: TimeCode,
        slow: i64,
        lengths: [i64; 3],
    ) -> Result<usize, RampRefusal> {
        let shown = self.shown();
        let stretch = (0..self.duration)
            .contains(&moment.0)
            .then(|| self.stretch_at(moment.0))
            .flatten()
            .ok_or(RampRefusal::OutsideClip)?;
        let (from, to) = (self.knots[stretch], self.knots[stretch + 1]);
        let speed = from.after;
        if speed == 0 || to.before != speed || !self.is_straight(stretch) {
            return Err(RampRefusal::AlreadyChanging);
        }
        let slow = slow * speed.signum();
        let [slowing, hold, rising] = lengths;
        let before = hold / 2;
        let unit = self.unit();
        let middle = i128::from(source_position_up(&self.keys(), moment.0)) * unit;
        let slow_from = middle - self.travel(slow, slow, before);
        let slow_to = slow_from + self.travel(slow, slow, hold);
        let first = slow_from - self.travel(speed, slow, slowing);
        let last = slow_to + self.travel(slow, speed, rising);
        let start = if from.at < 0 { shown.start } else { from.place };
        // A clip played backwards to the first frame of its source cuts a
        // frame before it, and there is nothing there to play.
        let end = if to.at >= self.duration {
            shown.end.clamp(0, self.end.unwrap_or(FARTHEST))
        } else {
            to.place
        };
        let step = self.travel(speed, speed, 1);
        let whole = |distance: i128| (distance * step.signum()).div_euclid(step.abs());
        let head = whole(first - i128::from(start) * unit);
        let tail = whole(i128::from(end) * unit - last);
        let short = |frames: i128| i64::try_from(1 - frames).unwrap_or(i64::MAX);
        if head < 1 {
            return Err(RampRefusal::TooEarly(short(head)));
        }
        if tail < 1 {
            return Err(RampRefusal::TooLate(short(tail)));
        }
        let knot = |place: i128, before, after| Knot {
            remainder: 0,
            at: moment.0,
            place: rounded_up(place, unit),
            before,
            after,
        };
        let parts = [
            (slowing, first, speed, slow),
            (hold, slow_from, slow, slow),
            (rising, slow_to, slow, speed),
        ];
        let mut knots = Vec::new();
        let mut changes = vec![(stretch, speed, speed, Stretch::SamePictures)];
        let mut reached = speed;
        for (frames, place, from, to) in parts.into_iter().filter(|part| part.0 > 0) {
            knots.push(knot(place, reached, from));
            changes.push((stretch + knots.len(), from, to, Stretch::Lasts(frames)));
            reached = to;
        }
        knots.push(knot(last, reached, speed));
        changes.push((stretch + knots.len(), speed, speed, Stretch::SamePictures));
        let added = knots.len();
        let next = stretch + 1;
        drop(self.knots.splice(next..next, knots));
        let blank = vec![Stretch::SamePictures; added];
        drop(self.stretches.splice(stretch..stretch, blank));
        self.redraw(&changes, shown);
        Ok(stretch + 1 + usize::from(slowing > 0))
    }

    /// How far the source moves in `frames` at one speed, in thousandths.
    fn moved(&self, speed: i64, frames: i64) -> i64 {
        rounded_up(self.travel(speed, speed, frames), self.unit())
    }

    /// The places at the clip's first frame and just past its last.
    fn shown(&self) -> Shown {
        let keys = self.keys();
        Shown {
            start: source_position_up(&keys, 0),
            end: source_position_up(&keys, self.duration),
        }
    }

    /// Draw some stretches again. The clip's first frame stays what it was,
    /// and so does the picture its end cuts at.
    fn redraw(&mut self, changes: &[Change], shown: Shown) {
        for &(stretch, from, to, how) in changes {
            self.knots[stretch].after = from;
            self.knots[stretch + 1].before = to;
            self.stretches[stretch] = how;
        }
        let mut pins = [None; 2];
        for &(stretch, ..) in changes.iter().rev() {
            // The end first, so the start does not move it.
            for (pin, at, place) in [(1, self.duration, shown.end), (0, 0, shown.start)] {
                let (from, to) = (self.knots[stretch].at, self.knots[stretch + 1].at);
                // The far end can lie right where the clip ends.
                if from < at && (at < to || (at == to && self.is_far(stretch + 1))) {
                    self.pin(stretch, at, place);
                    pins[pin] = Some(stretch + 1);
                    if let (0, Some(end)) = (pin, &mut pins[1]) {
                        *end += 1;
                    }
                }
            }
        }
        self.solve();
        if let Some(end) = pins[1] {
            self.duration = self.knots[end].at;
            self.unpin(end);
        }
        if let Some(start) = pins[0] {
            let (left, here, right) = (
                self.knots[start - 1],
                self.knots[start],
                self.knots[start + 1],
            );
            let speed = here.after;
            if [left.after, here.before, right.before] == [speed; 3] {
                self.unpin(start);
            }
        }
        self.settle();
    }

    /// Divide a stretch that is being redrawn where the clip begins or ends.
    fn pin(&mut self, stretch: usize, at: i64, place: i64) {
        let (from, to) = (self.knots[stretch], self.knots[stretch + 1]);
        let (speed, left, right) = match self.stretches[stretch] {
            Stretch::Lasts(frames) => {
                let head = at - from.at;
                (
                    along(from.after, to.before, head, frames),
                    Stretch::Lasts(head),
                    Stretch::Lasts(frames - head),
                )
            }
            other => (
                speed_at_place(
                    (from.after, to.before),
                    i128::from(place - from.place),
                    i128::from(to.place - from.place),
                ),
                other,
                other,
            ),
        };
        self.stretches[stretch] = left;
        self.stretches.insert(stretch + 1, right);
        self.knots.insert(
            stretch + 1,
            Knot {
                remainder: 0,
                at,
                place,
                before: speed,
                after: speed,
            },
        );
    }

    fn unpin(&mut self, index: usize) {
        self.knots.remove(index);
        self.stretches.remove(index);
    }

    /// Work out where every knot lands, outwards from the clip's first frame.
    fn solve(&mut self) {
        let old = self.knots.clone();
        let anchor = (old.partition_point(|knot| knot.at <= 0)).saturating_sub(1);
        let duration = self.duration;
        let far = |index: usize| {
            let at = old[index].at;
            (index == 0 && at < 0) || (index + 1 == old.len() && at >= duration)
        };
        let unit = self.unit();
        let mut place = i128::from(old[anchor].place) * unit;
        // How much later in the source everything ahead now plays.
        let mut shift = 0;
        for index in anchor..old.len() - 1 {
            let next = index + 1;
            let speeds = (self.knots[index].after, self.knots[next].before);
            let lasted = old[next].at - old[index].at;
            let wanted = i128::from(old[next].place) * unit + shift;
            let (frames, travel) = match self.stretches[index] {
                Stretch::Kept(_) => {
                    let travel = i128::from(old[next].place - old[index].place);
                    (lasted, travel * unit)
                }
                Stretch::SamePictures if far(next) => {
                    let frames = self.reach(place, speeds.0, lasted);
                    (frames, self.travel(speeds.0, speeds.1, frames))
                }
                Stretch::SamePictures => {
                    let found = self.frames_for(wanted - place, speeds.0, speeds.1);
                    let frames =
                        found.unwrap_or_else(|| lasted.min(self.reach(place, speeds.0, lasted)));
                    let travel = self.travel(speeds.0, speeds.1, frames);
                    if found.is_none() {
                        shift = self.within(shift + place + travel - wanted);
                    }
                    (frames, travel)
                }
                Stretch::Lasts(frames) => (frames, self.travel(speeds.0, speeds.1, frames)),
            };
            place = self.within(place + travel);
            self.knots[next].at = self.knots[index].at + frames;
            self.knots[next].place = rounded_up(place, unit);
            if !matches!(self.stretches[index], Stretch::Kept(_)) {
                self.knots[next].remainder = 0;
            }
        }
        let after = self.duration;
        if let Some(last) = old.iter().rposition(|knot| knot.at <= after) {
            self.duration = (after + self.knots[last].at - old[last].at).max(1);
        }
        self.solve_before(&old, anchor, far(0));
    }

    fn solve_before(&mut self, old: &[Knot], anchor: usize, far: bool) {
        let unit = self.unit();
        let mut place = i128::from(old[anchor].place) * unit;
        for index in (0..anchor).rev() {
            let next = index + 1;
            let speeds = (self.knots[index].after, self.knots[next].before);
            let lasted = old[next].at - old[index].at;
            let distance = i128::from(old[next].place - old[index].place) * unit;
            let (frames, travel) = match self.stretches[index] {
                Stretch::Kept(_) => (lasted, distance),
                Stretch::SamePictures | Stretch::Lasts(_) if index == 0 && far => {
                    let frames = self.reach(place, -speeds.0, lasted);
                    (frames, self.travel(speeds.0, speeds.1, frames))
                }
                Stretch::Lasts(frames) => (frames, self.travel(speeds.0, speeds.1, frames)),
                Stretch::SamePictures => {
                    let frames = self
                        .frames_for(distance, speeds.0, speeds.1)
                        .unwrap_or(lasted);
                    (frames, self.travel(speeds.0, speeds.1, frames))
                }
            };
            place = self.within(place - travel);
            self.knots[index].at = self.knots[next].at - frames;
            self.knots[index].place = rounded_up(place, unit);
            if !matches!(self.stretches[index], Stretch::Kept(_)) {
                self.knots[index].remainder = 0;
            }
        }
    }

    /// The frames from `place`, in units, to one past the end of the source
    /// that `speed` heads for. `held` where it never gets there.
    fn reach(&self, place: i128, speed: i64, held: i64) -> i64 {
        let step = self.travel(speed, speed, 1);
        if step == 0 {
            return held;
        }
        let most = i128::from(TIME_REMAP_POSITION_MAX / 2) * self.unit();
        let left = if speed < 0 {
            place
        } else {
            (self.end).map_or(most, |end| i128::from(end) * self.unit() - place)
        };
        let frames = left.clamp(0, most) / step.abs() + 1;
        i64::try_from(frames).unwrap_or(REACH).min(REACH)
    }

    /// Give every redrawn stretch the shape its speeds make. One that turns
    /// round gets a point where it stands still.
    fn settle(&mut self) {
        let mut index = 0;
        while index < self.stretches.len() {
            let (from, to) = (self.knots[index], self.knots[index + 1]);
            let (first, last) = (from.after, to.before);
            if matches!(self.stretches[index], Stretch::Kept(_)) {
                index += 1;
                continue;
            }
            let frames = to.at - from.at;
            if first.signum() * last.signum() < 0 && frames > 1 {
                let whole = i128::from(first.abs() + last.abs());
                let head = nearest(i128::from(frames) * i128::from(first.abs()), whole);
                let head = head.clamp(1, frames - 1);
                let moved = rounded_up(self.travel(first, 0, head), self.unit());
                self.knots.insert(
                    index + 1,
                    Knot {
                        remainder: 0,
                        at: from.at + head,
                        place: from.place + moved,
                        before: 0,
                        after: 0,
                    },
                );
                self.stretches[index] = Stretch::Kept(KeyframeInterpolation::EaseOut);
                self.stretches
                    .insert(index + 1, Stretch::Kept(KeyframeInterpolation::EaseIn));
                index += 2;
                continue;
            }
            self.stretches[index] = Stretch::Kept(shape(first, last));
            index += 1;
        }
    }

    fn keys(&self) -> Vec<Keyframe> {
        (self.knots.iter().enumerate())
            .map(|(index, knot)| {
                let shape = match self.stretches.get(index) {
                    Some(Stretch::Kept(shape)) => *shape,
                    _ => KeyframeInterpolation::Linear,
                };
                stored_key((*knot, shape))
            })
            .collect()
    }

    /// Whether nothing but how frames mix has changed since the line was read.
    fn is_as_opened(&self, opened: &Opened) -> bool {
        self.duration == opened.duration
            && self.knots == opened.knots
            && self.stretches == opened.stretches
    }

    /// The curve of the whole line, however far its source goes. A curve holds
    /// its first and last places, so an end that only does that needs no key.
    fn whole(&self) -> TimeRemap {
        let opened = (self.opened.as_deref()).filter(|opened| self.is_as_opened(opened));
        let curve = opened.map_or_else(
            || AutomationCurve {
                keyframes: self.keys(),
                motion: None,
            },
            |opened| opened.curve.clone(),
        );
        let first = self
            .knots
            .partition_point(|knot| knot.at < curve.keyframes[0].at.0);
        let parts = self.knots[first..]
            .iter()
            .take(curve.keyframes.len())
            .map(|knot| knot.remainder);
        let mut remap = TimeRemap {
            fractions: crate::TimeRemapFractions::for_points(self.divisor, parts),
            curve,
            duration: TimeCode(self.duration),
            sampling: self.sampling,
        };
        if opened.is_none() {
            trim_held_ends(&mut remap, self.clock);
        }
        remap
    }

    /// The curve the clip needs to play this line. It is cut short where the
    /// source runs out.
    #[must_use]
    pub fn remap(&self) -> TimeRemap {
        fitted(self.whole(), self.end)
    }
}

/// End a stretch at its sampled position on `at`, keeping the positions
/// playback rounds down to, including the thousandths used for blending.
fn freeze_prefix(
    original: [Keyframe; 2],
    parts: [u64; 2],
    divisor: u64,
    at: i64,
    first_frame: i64,
) -> Vec<Keyframe> {
    let [from, to] = original;
    let position = |pair: [Keyframe; 2], frame| {
        let left = if pair[0].at == from.at { parts[0] } else { 0 };
        let right = if pair[1].at == to.at { parts[1] } else { 0 };
        if left == 0 && right == 0 {
            source_position(&pair, frame)
        } else {
            TimeRemap::between(pair, [left, right], divisor, TimeCode(frame)).0
        }
    };
    let sample = |frame| Keyframe {
        at: TimeCode(frame),
        value: position(original, frame),
        ..from
    };
    let span = to.at.0 - from.at.0;
    let head = at - from.at.0;
    if from.interpolation == KeyframeInterpolation::Linear {
        let start = from.at.0.max(first_frame);
        let unit = i128::from(divisor);
        let span = i128::from(span);
        let den = span * unit;
        let rise =
            i128::from(to.value - from.value) * unit + i128::from(parts[1]) - i128::from(parts[0]);
        // The fractional origin and the travel to the first visible frame
        // share a denominator. Even with a 64-bit divisor, the product
        // of that denominator and a frame offset is below 2^119.
        let bias = (i128::from(start - from.at.0) * rise.rem_euclid(den)
            + i128::from(parts[0]) * span)
            % den;
        let corners = linear_corners(rise, den, bias, i128::from(at - start));
        return (start > from.at.0)
            .then_some(from)
            .into_iter()
            .chain(
                corners.into_iter().map(|offset| {
                    sample(start + i64::try_from(offset).expect("within the stretch"))
                }),
            )
            .collect();
    }

    // A cut rounds the handles of a cubic. Keep each part only if its
    // samples still match, splitting long parts before scanning them.
    let (mut first, mut last) = (from, sample(at));
    (first.interpolation, last.interpolation) = cut(from.interpolation, head, span);
    let mut pending = vec![[first, last]];
    let mut prefix = Vec::new();
    while let Some([mut start, end]) = pending.pop() {
        let span = end.at.0 - start.at.0;
        let first_sample = (start.at.0 + 1).max(first_frame);
        if start.value == end.value
            || (end.at.0 - first_sample < i64::try_from(TIME_REMAP_KEYS_MAX).unwrap()
                && (first_sample..end.at.0)
                    .all(|frame| position(original, frame) == position([start, end], frame)))
        {
            prefix.push(start);
            // Leave the excess point for TimeRemap::check to report.
            if prefix.len() > TIME_REMAP_KEYS_MAX {
                break;
            }
        } else {
            let divide = if start.at.0 < first_frame {
                first_frame - start.at.0
            } else {
                span / 2
            };
            let mut middle = sample(start.at.0 + divide);
            (start.interpolation, middle.interpolation) = cut(start.interpolation, divide, span);
            pending.push([middle, end]);
            pending.push([start, middle]);
        }
    }
    prefix.push(last);
    prefix
}

/// Corners of the upper hull of floor((rise * x + bias) / span) through
/// `last`. Each chord stays above the sampled points and below the real line,
/// so rounding it down reproduces every sample.
fn linear_corners(rise: i128, span: i128, bias: i128, last: i128) -> Vec<i128> {
    // Remove the integer slope. Only the first frame of each level can be
    // a corner. Read those frames backwards with the axes swapped to reduce
    // the denominator by one step of Euclid's algorithm.
    let rise = rise.rem_euclid(span);
    let top = (rise * last + bias) / span;
    let mut corners = vec![0];
    if top > 0 {
        let offset = (bias - top * span).rem_euclid(rise);
        for down in linear_corners(span, rise, offset, top - 1)
            .into_iter()
            .rev()
        {
            corners.push(((top - down) * span - bias + rise - 1) / rise);
        }
    }
    if corners.last() != Some(&last) {
        corners.push(last);
    }
    corners
}

// Strip a repeated endpoint only when the whole source position matches.
fn trim_held_ends(line: &mut TimeRemap, clock: Option<SourceClock>) {
    let keys = &line.curve.keyframes;
    let n = keys.len();
    if n < 2 {
        return;
    }
    let repeats =
        |i: usize| keys[i].value == keys[i + 1].value && line.remainder(i) == line.remainder(i + 1);
    let (left, right) = (repeats(0), repeats(n - 2));
    // A linked point outside the saved chord holds its endpoint.
    if !(left || right) || clock.is_some_and(|clock| clock.rounded_bounds(line).is_some()) {
        return;
    }
    if left {
        line.curve.keyframes.remove(0);
        if let Some(parts) = &mut line.fractions {
            parts.remainders.remove(0);
        }
    }
    if right && line.curve.keyframes.len() > 1 {
        line.curve.keyframes.pop();
        if let Some(parts) = &mut line.fractions {
            parts.remainders.pop();
        }
    }
}

fn stored_key((knot, interpolation): (Knot, KeyframeInterpolation)) -> Keyframe {
    Keyframe {
        at: TimeCode(knot.at),
        value: knot.place,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

/// A stretch, its new speeds at both ends, and what it keeps.
type Change = (usize, i64, i64, Stretch);

#[derive(Debug, Clone, Copy)]
struct Shown {
    start: i64,
    end: i64,
}

/// Why a clip has no room for a ramp. The numbers are the frames missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RampRefusal {
    OutsideClip,
    AlreadyChanging,
    TooEarly(i64),
    TooLate(i64),
}

/// The speeds at the two ends of a stretch.
#[derive(Debug, Clone, Copy)]
struct Ends {
    from: i64,
    to: i64,
    average: i64,
    /// Whether the speed runs straight between them.
    straight: bool,
    /// Whether they are exact, not read off coarse handles.
    sure: bool,
}

fn ends(shape: KeyframeInterpolation, average: i64) -> Ends {
    use KeyframeInterpolation as Shape;
    let made = |from, to, straight, sure| Ends {
        from,
        to,
        average,
        straight,
        sure,
    };
    let full = i64::from(u8::MAX);
    match shape {
        Shape::Hold => made(0, 0, true, true),
        Shape::EaseInOut => made(0, 0, false, true),
        Shape::Linear => made(average, average, true, true),
        Shape::EaseIn => made(0, 2 * average, true, true),
        Shape::EaseOut => made(2 * average, 0, true, true),
        Shape::Bezier { x1, y1, x2, y2 } => {
            let slope = |rise: i64, run: i64| {
                nearest(
                    i128::from(average) * i128::from(rise),
                    i128::from(run.max(1)),
                )
            };
            let from = slope(y1.into(), x1.into());
            let to = slope(full - i64::from(y2), full - i64::from(x2));
            // A parabola's two handles rise a third of the way between them.
            let near = (i64::from(y1) + 85 - i64::from(y2)).abs() <= 2;
            if (x1, x2) == EVEN_TIME && near {
                let from = if y2 == u8::MAX { 2 * average } else { from };
                made(from, 2 * average - from, true, y1 == 0 || y2 == u8::MAX)
            } else {
                made(limited(from), limited(to), false, false)
            }
        }
    }
}

/// Take the exact speed of the stretch beside a ramp, when they meet.
fn meet(ramp: &mut Ends, known: i64, sure: bool, at_end: bool) {
    if ramp.sure || !sure || !ramp.straight {
        return;
    }
    let mine = if at_end { ramp.to } else { ramp.from };
    if (mine - known).abs() <= ramp.average.abs() / 40 + 2 {
        let other = 2 * ramp.average - known;
        (ramp.from, ramp.to) = if at_end {
            (other, known)
        } else {
            (known, other)
        };
        ramp.sure = true;
    }
}

/// The half percent a speed was rounded away from, if there is one.
fn neat(speed: i64, slack: i64) -> i64 {
    let half = nearest(i128::from(speed), 50) * 50;
    if (half - speed).abs() <= slack {
        half
    } else {
        speed
    }
}

fn limited(speed: i64) -> i64 {
    speed.clamp(-SPEED_POINT_MAX, SPEED_POINT_MAX)
}

/// The value `part` of `whole` along a straight line.
fn along(from: i64, to: i64, part: i64, whole: i64) -> i64 {
    from + nearest(
        i128::from(to - from) * i128::from(part),
        i128::from(whole.max(1)),
    )
}

/// The speed after moving `part` of the way through a stretch's pictures.
fn speed_at_place((from, to): (i64, i64), part: i128, whole: i128) -> i64 {
    if from == to || whole == 0 {
        return from;
    }
    let (part, whole) = if whole < 0 {
        (-part, -whole)
    } else {
        (part, whole)
    };
    let part = part.clamp(0, whole);
    if from.signum() * to.signum() < 0 {
        let moved = i128::from(to - from) * part;
        return from + nearest(moved, whole);
    }
    // Speed is even in time, so its square is even in distance.
    let (first, last) = (i128::from(from).pow(2), i128::from(to).pow(2));
    let square = (first * whole + (last - first) * part) / whole;
    let speed = i64::try_from(square.unsigned_abs().isqrt()).unwrap_or(SPEED_POINT_MAX);
    speed * (from + to).signum()
}

/// The curve between two speeds: exactly a parabola, up to its handles.
fn shape(from: i64, to: i64) -> KeyframeInterpolation {
    let sum = from + to;
    if from == to || sum == 0 {
        return KeyframeInterpolation::Linear;
    }
    let handle = |speed: i64| {
        let part = nearest(170 * i128::from(speed), i128::from(sum));
        u8::try_from(part.clamp(0, 255)).unwrap_or(u8::MAX)
    };
    let (x1, x2) = EVEN_TIME;
    KeyframeInterpolation::Bezier {
        x1,
        y1: handle(from),
        x2,
        y2: u8::MAX - handle(to),
    }
}

/// The two halves of a stretch divided after `part` of its `whole` frames.
fn cut(
    shape: KeyframeInterpolation,
    part: i64,
    whole: i64,
) -> (KeyframeInterpolation, KeyframeInterpolation) {
    use KeyframeInterpolation as Shape;
    let (x1, y1, x2, y2) = match shape {
        Shape::Hold | Shape::Linear => return (shape, shape),
        Shape::EaseIn => (85, 0, 170, 85),
        Shape::EaseOut => (85, 170, 170, 255),
        Shape::EaseInOut => (85, 0, 170, 255),
        Shape::Bezier { x1, y1, x2, y2 } => (x1, y1, x2, y2),
    };
    let one = i128::from(1_i64 << 30);
    let full = i128::from(u8::MAX);
    let handles = |first: u8, second: u8| {
        let scaled = |value: u8| i128::from(value) * one / full;
        [0, scaled(first), scaled(second), one]
    };
    let (across, up) = (handles(x1, x2), handles(y1, y2));
    // De Casteljau: the control points of both halves at `u`.
    let halves = |points: [i128; 4], u: i128| {
        let mix = |a: i128, b: i128| a + (b - a) * u / one;
        let [a, b, c, d] = points;
        let (ab, bc, cd) = (mix(a, b), mix(b, c), mix(c, d));
        let (left, right) = (mix(ab, bc), mix(bc, cd));
        ([a, ab, left], [mix(left, right), right, cd, d])
    };
    let wanted = i128::from(part) * one / i128::from(whole);
    let (mut low, mut high) = (0, one);
    while low < high {
        let middle = i128::midpoint(low, high);
        if halves(across, middle).1[0] < wanted {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let handle = |value: i128, from: i128, to: i128| {
        if from == to {
            return 0;
        }
        let part = nearest((value - from) * full, to - from);
        u8::try_from(part.clamp(0, 255)).unwrap_or(u8::MAX)
    };
    let (left, right) = (halves(across, low), halves(up, low));
    let build = |x: [i128; 4], y: [i128; 4]| Shape::Bezier {
        x1: handle(x[1], x[0], x[3]),
        y1: handle(y[1], y[0], y[3]),
        x2: handle(x[2], x[0], x[3]),
        y2: handle(y[2], y[0], y[3]),
    };
    let first = |(head, tail): ([i128; 3], [i128; 4])| [head[0], head[1], head[2], tail[0]];
    (build(first(left), first(right)), build(left.1, right.1))
}

/// `remap`, no longer than the source lasts. Unchanged when no length plays.
fn fitted(mut remap: TimeRemap, end: Option<i64>) -> TimeRemap {
    let end = end.map(|end| TimeCode(end / MILLI_FRAMES));
    let plays = |remap: &mut TimeRemap, frames| {
        remap.duration = TimeCode(frames);
        remap.source_range(end).is_ok()
    };
    let whole = remap.duration.0;
    if plays(&mut remap, whole) {
        return remap;
    }
    let (mut good, mut bad) = (0, whole);
    while bad - good > 1 {
        let middle = good + (bad - good) / 2;
        if plays(&mut remap, middle) {
            good = middle;
        } else {
            bad = middle;
        }
    }
    remap.duration = TimeCode(if good == 0 { whole } else { good });
    remap
}

#[cfg(test)]
#[path = "speed_line_tests.rs"]
mod tests;

#[cfg(test)]
mod freeze_tests;
