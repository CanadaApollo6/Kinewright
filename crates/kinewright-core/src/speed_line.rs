//! MO4: a clip's speed as a line with points on it, which is how a person
//! draws a speed ramp.
//!
//! The line says how fast the clip plays at each of its frames. Between two
//! points it is straight, so the clip's place in its source, which is what a
//! [`TimeRemap`] stores, is a parabola there. Edits keep the pictures: a
//! stretch that gets slower lasts longer, and everything after it moves.

use crate::{
    AutomationCurve, Clip, ClipContent, ClipId, Document, FrameSampling, Keyframe,
    KeyframeInterpolation, MILLI_FRAMES, OpError, Operation, Rational, TimeCode, TimeRemap,
    TrackId,
    time_remap::{
        EVEN_TIME, TIME_REMAP_POSITION_MAX, refused, source_position, source_position_up,
    },
};

/// Real time. Speeds are in hundredths of a percent, negative backwards.
pub const REAL_TIME: i64 = 10_000;
/// The fastest a point can be, either way.
pub const SPEED_POINT_MAX: i64 = 100_000;
/// How far a line runs on past its clip, so a trim can bring the rest back.
const REACH: i64 = 1 << 20;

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
    /// Where the source ends, if it does, in thousandths of a frame.
    end: Option<i64>,
    knots: Vec<Knot>,
    /// One for each two neighbouring knots.
    stretches: Vec<Stretch>,
    duration: i64,
    sampling: FrameSampling,
}

fn rounded_up(value: i128, by: i128) -> i64 {
    let up = value.div_euclid(by) + i128::from(value.rem_euclid(by) != 0);
    i64::try_from(up).unwrap_or(i64::MAX)
}

fn nearest(value: i128, by: i128) -> i64 {
    let (value, by) = if by < 0 { (-value, -by) } else { (value, by) };
    i64::try_from((2 * value + by).div_euclid(2 * by)).unwrap_or(i64::MAX)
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
        let mut line = Self {
            rate: (numerator * i128::from(MILLI_FRAMES), denominator),
            end: source.end.map(|end| end.0.saturating_mul(MILLI_FRAMES)),
            knots: Vec::new(),
            stretches: Vec::new(),
            duration: document.clip_duration(clip)?.0,
            sampling: FrameSampling::Nearest,
        };
        if let Some(remap) = &clip.time_remap {
            line.sampling = remap.sampling;
            line.read(&remap.curve.keyframes);
        } else {
            let speed = i64::from(clip.speed_percent) * (REAL_TIME / 100);
            let start = clip.source_range.start.0.saturating_mul(MILLI_FRAMES);
            let knot = |at| Knot {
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
        i128::from(from + to) * i128::from(frames) * self.rate.0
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
    fn read(&mut self, keys: &[Keyframe]) {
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
            speeds.push(ends(pair[0].interpolation, neat(average, slack)));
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
                    at: key.at.0,
                    place: key.value,
                    before: left.map_or(after, |ends| ends.to),
                    after: right.map_or_else(|| left.map_or(0, |ends| ends.to), |ends| ends.from),
                }
            })
            .collect();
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

    /// The speed at frame `at`. Zero past the ends, where a frame is held.
    #[must_use]
    pub fn speed_at(&self, at: TimeCode) -> i64 {
        let Some(stretch) = self.stretch_at(at.0) else {
            return 0;
        };
        let (from, to) = (self.knots[stretch], self.knots[stretch + 1]);
        if self.is_straight(stretch) {
            return along(from.after, to.before, at.0 - from.at, to.at - from.at);
        }
        let Stretch::Kept(interpolation) = self.stretches[stretch] else {
            return 0;
        };
        let keys = [(from, interpolation), (to, KeyframeInterpolation::Linear)].map(stored_key);
        let place = |at| i128::from(source_position_up(&keys, at));
        nearest(
            (place(at.0 + 1) - place(at.0)) * i128::from(REAL_TIME) * self.rate.1,
            self.rate.0,
        )
    }

    /// The source frame the clip is at on its frame `at`.
    #[must_use]
    pub fn frame_at(&self, at: TimeCode) -> TimeCode {
        TimeCode(source_position(&self.keys(), at.0).div_euclid(MILLI_FRAMES))
    }

    /// Put a point on the line at frame `at` without changing what plays.
    /// Returns its index, or nothing where the line has ended.
    pub fn add_point(&mut self, at: TimeCode) -> Option<usize> {
        let at = at.0;
        if let Some(index) = self.knots.iter().position(|knot| knot.at == at) {
            return Some(index);
        }
        let stretch = self.stretch_at(at)?;
        let speed = self.speed_at(TimeCode(at));
        let place = source_position_up(&self.keys(), at);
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
        let Some(knot) = self.knots.get(index).copied() else {
            return false;
        };
        let shown = self.shown();
        let speed = limited(speed);
        let (before, after, pulled) = match side {
            PointSide::Both => (speed, speed, false),
            PointSide::Before => (speed, knot.after, frames < 0),
            PointSide::After => (knot.before, speed, frames > 0),
        };
        let (first, last) = (index == 0, index + 1 == self.knots.len());
        let pulled = pulled && !first && !last;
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
        if first {
            // Nothing plays before it, so its frame is held for longer.
            for knot in &mut self.knots {
                knot.at += frames;
            }
            self.duration += frames;
        }
        let mut changes = self.moves(index, frames, before, after);
        changes.retain(|&(stretch, from, to, _)| {
            let now = (self.knots[stretch].after, self.knots[stretch + 1].before);
            now != (from, to) || (frames != 0 && !first)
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
    /// speed at an end of the clip runs on up to the next point.
    pub fn remove_point(&mut self, index: usize) -> bool {
        if index == 0 || index + 1 >= self.knots.len() {
            return false;
        }
        let shown = self.shown();
        let gone = self.knots[index];
        let (from, to) = (self.knots[index - 1].after, self.knots[index + 1].before);
        let (from, to) = match (self.is_far(index - 1), self.is_far(index + 1)) {
            (true, _) => (gone.before, gone.before),
            (false, true) => (gone.after, gone.after),
            (false, false) => (from, to),
        };
        self.knots.remove(index);
        self.stretches.remove(index);
        self.redraw(&[(index - 1, from, to, Stretch::SamePictures)], shown);
        true
    }

    /// Hold the picture at frame `at` for `frames`, and play on from it after.
    pub fn freeze(&mut self, at: TimeCode, frames: i64) -> bool {
        if frames < 1 || !(0..self.duration).contains(&at.0) {
            return false;
        }
        let Some(index) = self.add_point(at) else {
            return false;
        };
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

    /// Play the whole clip backwards: the same frames in the opposite order.
    pub fn reverse(&mut self) {
        let mirrored = self.stored().mirrored();
        self.stretches.clear();
        self.read(&mirrored.curve.keyframes);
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
        let end = if to.at > self.duration {
            shown.end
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
                        shift += place + travel - wanted;
                    }
                    (frames, travel)
                }
                Stretch::Lasts(frames) => (frames, self.travel(speeds.0, speeds.1, frames)),
            };
            place += travel;
            self.knots[next].at = self.knots[index].at + frames;
            self.knots[next].place = rounded_up(place, unit);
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
            place -= travel;
            self.knots[index].at = self.knots[next].at - frames;
            self.knots[index].place = rounded_up(place, unit);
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

    fn stored(&self) -> TimeRemap {
        TimeRemap {
            curve: AutomationCurve {
                keyframes: self.keys(),
                motion: None,
            },
            duration: TimeCode(self.duration),
            sampling: self.sampling,
        }
    }

    /// The curve the clip needs to play this line. It is cut short where the
    /// source runs out.
    #[must_use]
    pub fn remap(&self) -> TimeRemap {
        fitted(self.stored(), self.end)
    }

    /// The one speed of a clip that no longer changes it, in percent.
    fn constant(&self) -> Option<u32> {
        let [from, to] = self.knots.as_slice() else {
            return None;
        };
        let speed = from.after;
        let whole = speed == to.before && speed % 100 == 0 && self.is_straight(0);
        let plain = speed == REAL_TIME || self.sampling == FrameSampling::Nearest;
        let covers = from.at < 0 && to.at >= self.duration;
        u32::try_from(speed / 100)
            .ok()
            .filter(|speed| whole && plain && covers && (10..=1_000).contains(speed))
    }

    /// The edits that make clip `clip` play this line, with the clips linked
    /// to it that `members` names. Those play the same speeds at the same time,
    /// so they stay in step. When the clip grows into another, room is made.
    ///
    /// # Errors
    /// Returns [`OpError`] when a clip is missing or cannot change speed.
    pub fn operations(
        &self,
        document: &Document,
        clip: ClipId,
        members: &[ClipId],
    ) -> Result<Vec<Operation>, OpError> {
        let find = |id: ClipId| document.clip(id).ok_or(OpError::MissingClip(id));
        let primary = find(clip)?;
        let was = Self::of(document, primary)?;
        let start = was.shown().start;
        let remap = self.remap();
        let constant = self.constant();
        let duration = match constant {
            Some(speed) => {
                let mut level = primary.clone();
                if let Some(range) = self.moved_range(primary, &remap)? {
                    level.source_range = range;
                    level.time_remap = None;
                }
                document.clip_duration_at_speed(&level, speed)?
            }
            None => remap.duration,
        };
        let grown = duration.0 - was.duration;
        let mut changes = Vec::new();
        for id in std::iter::once(clip).chain(members.iter().copied().filter(|id| *id != clip)) {
            let member = find(id)?;
            if !matches!(
                member.content,
                ClipContent::Media | ClipContent::Composite(_)
            ) {
                continue;
            }
            let line = Self::of(document, member)?;
            let remap = if id == clip {
                remap.clone()
            } else {
                let later = primary.timeline_start.0 - member.timeline_start.0;
                line.following(&remap, (start, self.rate), later, grown)
            };
            // One speed plays the clip's range, so a curve that left it wider
            // first gives way to a level one.
            if constant.is_none() || line.moved_range(member, &remap)?.is_some() {
                changes.push(Operation::SetClipTimeRemap { clip: id, remap });
            }
            if let Some(speed_percent) = constant {
                changes.push(Operation::SetClipSpeed {
                    clip: id,
                    speed_percent,
                });
            }
        }
        let gap = room(document, &changes, grown)?;
        Ok(gap.into_iter().chain(changes).collect())
    }

    /// The range `remap` plays, when it is not the one `clip`'s curve leaves.
    fn moved_range(
        &self,
        clip: &Clip,
        remap: &TimeRemap,
    ) -> Result<Option<std::ops::Range<TimeCode>>, OpError> {
        if clip.time_remap.is_none() {
            return Ok(None);
        }
        let mut plain = remap.clone();
        plain.sampling = FrameSampling::Nearest;
        let range = plain
            .source_range(self.end.map(|end| TimeCode(end / MILLI_FRAMES)))
            .map_err(|reason| refused(clip, reason))?;
        // A place is rounded to a thousandth, which can add a frame at an end.
        let near = |a: TimeCode, b: TimeCode| (a.0 - b.0).abs() <= 1;
        let now = crate::time_remap::range_at_one_speed(clip);
        let same = near(range.start, now.start) && near(range.end, now.end);
        Ok((!same).then_some(range))
    }

    /// `leader` for a linked clip whose line is `self` and which starts
    /// `later` frames before it. `from` is the leader's old first place and
    /// its rate.
    fn following(
        &self,
        leader: &TimeRemap,
        from: (i64, (i128, i128)),
        later: i64,
        grown: i64,
    ) -> TimeRemap {
        let (start, rate) = from;
        let here = source_position_up(&self.keys(), later);
        let mut remap = leader.clone();
        for key in &mut remap.curve.keyframes {
            let moved = i128::from(key.value - start) * self.rate.0 * rate.1;
            key.value = here.saturating_add(rounded_up(moved, self.rate.1 * rate.0));
            key.at.0 += later;
        }
        remap.duration = TimeCode((self.duration + grown).max(1));
        remap.sampling = self.sampling;
        fitted(remap, self.end)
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
        Shape::Hold | Shape::EaseInOut => made(0, 0, false, true),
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
            let near = (from + to - 2 * average).abs() <= average.abs() / 40 + 2;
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

/// `remap`, no longer than the source lasts.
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
    remap.duration = TimeCode(good.max(1));
    remap
}

/// The gap to open when clips that grow by `grown` frames would run into the
/// next one, as a change of constant speed opens it.
fn room(
    document: &Document,
    changes: &[Operation],
    grown: i64,
) -> Result<Option<Operation>, OpError> {
    if grown <= 0 {
        return Ok(None);
    }
    for change in changes {
        let (Operation::SetClipSpeed { clip, .. } | Operation::SetClipTimeRemap { clip, .. }) =
            change
        else {
            continue;
        };
        let holds = |track: &&crate::Track| track.clips.iter().any(|other| other.id == *clip);
        let Some(track) = document.tracks.iter().find(holds) else {
            continue;
        };
        let id: TrackId = track.id;
        let clip = document.clip(*clip).ok_or(OpError::MissingClip(*clip))?;
        let end = clip.timeline_start.0 + document.clip_duration(clip)?.0;
        let next = (track.clips.iter())
            .map(|other| other.timeline_start.0)
            .filter(|start| *start >= end)
            .min();
        if next.is_some_and(|next| next < end + grown) {
            return Ok(Some(Operation::RippleInsertGap {
                track: id,
                at: TimeCode(end),
                duration: TimeCode(grown),
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "speed_line_tests.rs"]
mod tests;
