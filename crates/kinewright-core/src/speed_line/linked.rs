//! The edits that make a clip play a line: with the clips linked to it kept in
//! step, and room made for every one that gets longer.

use super::{Knot, SpeedLine, fitted, rounded_up, trim_held_ends};

mod fractions;
use crate::{
    Clip, ClipContent, ClipId, Document, FrameSampling, Keyframe, MILLI_FRAMES, OpError, Operation,
    REAL_TIME, TIME_REMAP_KEYS_MAX, TimeCode, TimeRemap, Track, TrackId,
    time_remap::{range_at_one_speed, refused, source_position_up},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

/// A changed clip, for the clips linked to it.
struct Leader<'a> {
    was: &'a SpeedLine,
    now: &'a SpeedLine,
    duration: i64,
}

#[derive(Clone, Copy)]
enum Timing {
    Primary,
    Follower { first: i64 },
}

impl Leader<'_> {
    /// How many frames it got longer.
    const fn grown(&self) -> i64 {
        self.duration - self.was.duration
    }

    /// Where a linked clip that ended at its frame `at` ends now: after the
    /// same pictures, when it plays them once and in the same direction.
    fn end_from(&self, at: i64) -> i64 {
        // What rounding a place up on either line can add.
        const NEAR: i64 = 2;
        if at >= self.was.duration {
            return at + self.grown();
        }
        let (old, new) = (self.was.keys(), self.now.keys());
        let lasts = self.duration;
        let forward = direction(&old, self.was.duration);
        if forward == 0 || forward != direction(&new, lasts) {
            return (at + self.grown()).clamp(1, lasts);
        }
        let position = |keys: &[Keyframe], at| self.was.anchor(keys, at) * forward;
        let place = position(&old, at);
        // A held frame is reached once and left later: keep the same distance
        // into it.
        let reached = |keys: &[Keyframe], lasts: i64, place: i64| {
            first(lasts, |at| position(keys, at) >= place)
        };
        let into = at - reached(&old, self.was.duration, place - NEAR);
        let start = reached(&new, lasts, place - NEAR);
        let left = reached(&new, lasts, place + NEAR + 1);
        (start + into).min((left - 1).max(start)).max(1)
    }
}

/// The first of `lasts` frames that `is` holds for, and for every one after.
fn first(lasts: i64, is: impl Fn(i64) -> bool) -> i64 {
    let (mut low, mut high) = (0, lasts);
    while low < high {
        let middle = low + (high - low) / 2;
        if is(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

/// Which way the curve goes over its first `lasts` frames, or nothing when it
/// stands still or turns round.
fn direction(keys: &[Keyframe], lasts: i64) -> i64 {
    let inside = keys.iter().map(|key| key.at.0);
    let mut places = std::iter::once(0)
        .chain(inside.filter(|at| (1..lasts).contains(at)))
        .chain([lasts])
        .map(|at| source_position_up(keys, at));
    let mut before = places.next().unwrap_or(0);
    let (mut up, mut down) = (false, false);
    for place in places {
        up |= place > before;
        down |= place < before;
        before = place;
    }
    i64::from(up && !down) - i64::from(down && !up)
}

impl SpeedLine {
    /// The one speed of a clip that no longer changes it, in percent.
    pub(super) fn constant(&self) -> Option<u32> {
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
    /// so they stay in step. One that starts before the clip or ends after it
    /// keeps what it plays there. Room is made for every clip that grows into
    /// another. There are none for a line that plays as the clip does.
    ///
    /// # Errors
    /// Returns [`OpError`] when a clip is missing or cannot change speed.
    pub fn operations(
        &self,
        document: &Document,
        clip: ClipId,
        members: &[ClipId],
    ) -> Result<Vec<Operation>, OpError> {
        let primary = Span::of(document, clip)?;
        let was = Self::of(document, primary.clip)?;
        if *self == was {
            return Ok(Vec::new());
        }
        let constant = self.constant();
        let remap = self.playable(primary.clip, self.remap())?;
        let plain_start = primary
            .clip
            .has_constant_clock(self.source_rate, document.fps);
        let points_only = plain_start && self.only_points(&was, &remap);
        let change = self.change(document, primary.clip, remap, constant, Timing::Primary)?;
        let leader = Leader {
            was: &was,
            now: self,
            duration: change.duration.0,
        };
        // How frames mix is each clip's own.
        let mixes_only = constant.is_none()
            && (&self.knots, &self.stretches, self.duration)
                == (&was.knots, &was.stretches, was.duration);
        let mut spans = vec![(primary, Some(change))];
        for id in members.iter().copied().filter(|id| *id != clip) {
            let span = Span::of(document, id)?;
            let plays = matches!(
                span.clip.content,
                ClipContent::Media | ClipContent::Composite(_)
            );
            if plays && !mixes_only && span.start() < primary.end && span.end > primary.start() {
                spans.push((span, None));
            }
        }
        spans.sort_by_key(|(span, _)| span.end);
        let mut room = Room::default();
        let mut shorten = Vec::new();
        let mut lengthen = Vec::new();
        let mut cuts = BTreeMap::new();
        for (span, change) in spans {
            let mut to = room.position(span)?;
            let edit = if let Some(change) = change {
                change
            } else {
                // Two halves of a split share a single cut, even when the
                // first half shrinks or a different track has already rippled.
                if let Some(&cut) = cuts.get(&span.start()) {
                    let target = primary
                        .start()
                        .checked_add(TimeCode(cut))
                        .ok_or(OpError::TimeOverflow)?;
                    to = room.at_cut(document, span, target)?;
                }
                let line = Self::of(document, span.clip)?;
                let later = primary.start().0 - span.start().0;
                let end = leader.end_from(span.end.0 - primary.start().0);
                cuts.insert(span.end, end);
                let now = (to.0 - primary.start().0)..end;
                if now.is_empty() {
                    return Err(OpError::ZeroProjectDuration(span.clip.id));
                }
                let plain =
                    plain_start && span.clip.has_constant_clock(line.source_rate, document.fps);
                let same_clock = points_only
                    && plain
                    && primary.clip.speed_percent == span.clip.speed_percent
                    && now == (-later..line.duration - later);
                let following = if same_clock {
                    line.with_point_edits(&leader, later)?
                } else {
                    line.following(&leader, later, now)?
                };
                let remap = line.playable(span.clip, following)?;
                let speed = if same_clock {
                    // Either clip can have its own points hidden by a trim.
                    // Restore plain playback when this one has only its ends.
                    (remap.curve.keyframes.len() == 2).then_some(span.clip.speed_percent)
                } else {
                    constant.filter(|speed| {
                        let speed = i64::from(*speed) * (REAL_TIME / 100);
                        line.plays_at(0..later, speed)
                            && line.plays_at(later + was.duration..line.duration, speed)
                    })
                };
                // Drawing a straight line can round its start up a thousandth.
                let first = if same_clock || (plain && later == 0) {
                    span.clip.source_range.start.0.saturating_mul(MILLI_FRAMES)
                } else {
                    remap.position(TimeCode::ZERO)
                };
                let timing = Timing::Follower { first };
                line.change(document, span.clip, remap, speed, timing)?
            };
            let end = to.checked_add(edit.duration).ok_or(OpError::TimeOverflow)?;
            room.place(span, to..end)?;
            if edit.duration.0 < span.end.0 - span.start().0 {
                shorten.extend(edit.operations);
            } else {
                lengthen.extend(edit.operations);
            }
        }
        let mut operations = room.operations(shorten);
        operations.extend(lengthen);
        Ok(operations)
    }

    fn change(
        &self,
        document: &Document,
        member: &Clip,
        remap: TimeRemap,
        speed: Option<u32>,
        timing: Timing,
    ) -> Result<Change, OpError> {
        let clip = member.id;
        let Some(speed_percent) = speed else {
            return Ok(Change::remapped(clip, remap));
        };
        // A cut between fast frames can change both the first source
        // position and the length of a piece at a constant speed.
        let fits = |level: &Clip, duration| match timing {
            Timing::Primary => true,
            Timing::Follower { first } => {
                first == level.source_range.start.0.saturating_mul(MILLI_FRAMES)
                    && duration == remap.duration
            }
        };
        let mut duration = document.clip_duration_at_speed(member, speed_percent)?;
        let range = match timing {
            Timing::Follower { .. } if !fits(member, duration) => {
                Some(self.plain_range(member, &remap)?)
            }
            Timing::Primary if !member.has_constant_clock(self.source_rate, document.fps) => {
                self.moved_range(member, &remap)?
            }
            _ => None,
        };
        let mut operations = Vec::new();
        if let Some(range) = range {
            let mut level = member.clone();
            level.source_range = range;
            level.time_remap = None;
            duration = document.clip_duration_at_speed(&level, speed_percent)?;
            if !fits(&level, duration) {
                return Ok(Change::remapped(clip, remap));
            }
            operations.push(Operation::SetClipTimeRemap { clip, remap });
        }
        if duration <= TimeCode::ZERO {
            return Err(OpError::ZeroProjectDuration(clip));
        }
        operations.push(Operation::SetClipSpeed {
            clip,
            speed_percent,
        });
        Ok(Change {
            duration,
            operations,
        })
    }

    /// `remap`, when clip `clip` can play it.
    fn playable(&self, clip: &Clip, remap: TimeRemap) -> Result<TimeRemap, OpError> {
        remap
            .source_range(self.source_end())
            .map_err(|reason| refused(clip, reason))?;
        Ok(remap)
    }

    fn source_end(&self) -> Option<TimeCode> {
        self.end.map(|end| TimeCode(end / MILLI_FRAMES))
    }

    /// Whether `frames` of the clip, if there are any, all play at `speed`.
    fn plays_at(&self, frames: Range<i64>, speed: i64) -> bool {
        (self.knots.windows(2).enumerate())
            .filter(|(_, pair)| pair[0].at.max(frames.start) < pair[1].at.min(frames.end))
            .all(|(index, pair)| {
                self.is_straight(index) && [pair[0].after, pair[1].before] == [speed; 2]
            })
    }

    fn plain_range(&self, clip: &Clip, remap: &TimeRemap) -> Result<Range<TimeCode>, OpError> {
        let mut plain = remap.clone();
        plain.sampling = FrameSampling::Nearest;
        plain
            .source_range(self.source_end())
            .map_err(|reason| refused(clip, reason))
    }

    /// The range `remap` plays, when it is not the one `clip` leaves.
    fn moved_range(
        &self,
        clip: &Clip,
        remap: &TimeRemap,
    ) -> Result<Option<Range<TimeCode>>, OpError> {
        let range = self.plain_range(clip, remap)?;
        let now = range_at_one_speed(clip);
        // A place is rounded to a thousandth, which can add a frame at an end,
        // and a fast clip does not show the last frames of its range.
        let last = remap.duration.0 - 1;
        let place = |at| remap.position(TimeCode(at));
        let skipped = (place(last) - place(last - 1)).abs() / MILLI_FRAMES;
        let same = (range.start.0 - now.start.0).abs() <= 1
            && (-1..=skipped + 1).contains(&(now.end.0 - range.end.0));
        Ok((!same).then_some(range))
    }

    /// A cut and the piece starting there share the position playback reaches,
    /// even when the last point runs past the end of the source.
    fn anchor(&self, keys: &[Keyframe], at: i64) -> i64 {
        let place = source_position_up(keys, at);
        self.end.map_or(place, |end| place.min(end - 1))
    }

    fn only_points(&self, was: &Self, remap: &TimeRemap) -> bool {
        remap.duration == was.duration()
            && remap.sampling == was.sampling
            && self
                .clock
                .is_some_and(|clock| clock.matches(remap) || clock.rounded_bounds(remap).is_some())
    }

    /// Copy the times of unchanged points. Scaling their rounded source
    /// positions would round twice when the recordings have different rates.
    fn with_point_edits(&self, leader: &Leader<'_>, later: i64) -> Result<TimeRemap, OpError> {
        let mut remap = self.whole();
        let clock = self.clock.expect("a constant clock for unchanged points");
        let rounded = if clock.matches(&remap) {
            None
        } else {
            clock.rounded_bounds(&remap)
        };
        let keys = &mut remap.curve.keyframes;
        let [first, .., last] = keys.as_slice() else {
            return Ok(remap);
        };
        // The recordings can have independent points, including ones hidden
        // by a shorter trim. Only apply the changes made to the leader.
        let (left, right) = rounded.unwrap_or((0, keys.len() - 1));
        let mut times: BTreeSet<_> = keys.iter().map(|key| key.at.0).collect();
        times.remove(&keys[left].at.0);
        times.remove(&keys[right].at.0);
        let mut removed: BTreeSet<_> = leader.was.points().map(|point| point.at.0).collect();
        for point in leader.now.points() {
            if !removed.remove(&point.at.0) {
                times.insert(point.at.0 + later);
            }
        }
        for at in removed {
            times.remove(&(at + later));
        }

        if let Some(bounds) = rounded {
            return self.with_rounded_points(bounds, times);
        }

        // The leader can have points beyond either end of this recording.
        let left = times
            .first()
            .map_or(first.at.0, |at| first.at.0.min(at - 1));
        let right = times.last().map_or(last.at.0, |at| last.at.0.max(at + 1));
        let mut remainders = Vec::with_capacity(times.len() + 2);
        *keys = std::iter::once(left)
            .chain(times)
            .chain([right])
            .map(|at| {
                let (value, part) = clock.position(at).ok_or(OpError::TimeOverflow)?;
                remainders.push(part);
                Ok(Keyframe {
                    at: TimeCode(at),
                    value,
                    ..*first
                })
            })
            .collect::<Result<_, OpError>>()?;
        remap.fractions =
            crate::TimeRemapFractions::for_points(clock.divisor, remainders.into_iter());
        Ok(remap)
    }

    fn with_rounded_points(
        &self,
        (left, right): (usize, usize),
        mut times: BTreeSet<i64>,
    ) -> Result<TimeRemap, OpError> {
        // Inside the saved chord, divide and rejoin the rounded positions
        // exactly as if this recording were edited directly.
        let mut line = self.clone();
        line.knots.truncate(right + 1);
        line.knots.drain(..left);
        line.stretches.truncate(right - left);
        for index in (left + 1..right).rev() {
            if !times.remove(&self.knots[index].at) && !line.remove_point(index - left) {
                return Err(OpError::TimeOverflow);
            }
        }
        let (start, end) = (self.knots[left], self.knots[right]);
        for &at in times.range(start.at + 1..end.at) {
            line.add_point(TimeCode(at)).ok_or(OpError::TimeOverflow)?;
        }
        // The curve holds its endpoint outside each bound. Split that
        // hold at the shared times so the original chord stays intact.
        line.knots.splice(
            0..0,
            times.range(..start.at).map(|&at| Knot { at, ..start }),
        );
        line.knots
            .extend(times.range(end.at + 1..).map(|&at| Knot { at, ..end }));
        line.stretches
            .resize(line.knots.len() - 1, self.stretches[left]);
        Ok(line.whole())
    }

    /// The clip used to start `later` frames before its leader. Its new span
    /// is relative to the leader's start. Only their overlap shares a speed.
    fn following(
        &self,
        leader: &Leader<'_>,
        later: i64,
        now: Range<i64>,
    ) -> Result<TimeRemap, OpError> {
        let start = now.start;
        let clamped = leader.now.clamped_end(start, leader.duration);
        let join = |mut theirs: Self| {
            if let Some(limit) = clamped
                && let Some(cut) = theirs.add_point(TimeCode(start))
            {
                theirs.pin_last_picture(cut, limit);
            }
            self.joined_curve(leader, later, now.clone(), theirs)
        };
        // The right piece can keep the pictures before the cut only if
        // its own tail still fits after the held endpoints drop out.
        if let Some(prefix) = clamped.and_then(|_| leader.now.with_hidden_prefix(start, start)) {
            let remap = join(prefix)?;
            if remap.curve.keyframes.len() <= TIME_REMAP_KEYS_MAX {
                return Ok(fitted(remap, self.end));
            }
        }
        Ok(fitted(join(leader.now.clone())?, self.end))
    }

    fn joined_curve(
        &self,
        leader: &Leader<'_>,
        later: i64,
        now: Range<i64>,
        mut theirs: Self,
    ) -> Result<TimeRemap, OpError> {
        let start = now.start;
        let lasted = leader.was.duration;
        let (starts_early, ends_late) = (later > 0, self.duration + -later > lasted);
        // The first moment both play, where they are in step.
        let meets = (-later).max(0);
        let from = leader.was.anchor(&leader.was.keys(), meets);
        let here = self.anchor(&self.keys(), meets + later);
        let mapped = |place: i64| {
            let (ours, theirs) = (self.source_rate, leader.now.source_rate);
            let moved = i128::from(place - from)
                * i128::from(ours.numerator())
                * i128::from(theirs.denominator());
            let by = i128::from(ours.denominator()) * i128::from(theirs.numerator());
            here.saturating_add(rounded_up(moved, by))
        };
        let end = leader.duration;
        let mut ours = self.clone();
        let mut keys = Vec::new();
        if starts_early {
            theirs.add_point(TimeCode::ZERO);
            ours.add_point(TimeCode(later));
            // Its own pictures up to there, even where its leader then starts
            // on another.
            if (mapped(source_position_up(&theirs.keys(), 0)) - here).abs() > 4 {
                ours.add_point(TimeCode(later - 1));
            }
            keys.extend(ours.keys().into_iter().filter(|key| key.at.0 < later));
        }
        let mut until = i64::MAX;
        let mut tail = Vec::new();
        if ends_late {
            let place = source_position_up(&self.keys(), later + lasted);
            until = end;
            theirs.add_point(TimeCode(end));
            // Its own picture there, even where its leader ends on another.
            if (mapped(source_position_up(&theirs.keys(), end)) - place).abs() > 4 && end > 1 {
                theirs.add_point(TimeCode(end - 1));
            }
            ours.add_point(TimeCode(later + lasted));
            let own = ours.keys().into_iter();
            tail.extend(
                own.filter(|key| key.at.0 >= later + lasted)
                    .map(|key| Keyframe {
                        at: TimeCode(key.at.0 + leader.grown() - start - later),
                        ..key
                    }),
            );
        }
        let moved = theirs.keys().into_iter();
        keys.extend(
            moved
                .filter(|key| (!starts_early || key.at.0 >= 0) && key.at.0 < until)
                .map(|key| Keyframe {
                    at: TimeCode(key.at.0.saturating_sub(start)),
                    value: mapped(key.value),
                    ..key
                }),
        );
        keys.append(&mut tail);
        let mut remap = TimeRemap {
            fractions: None,
            curve: crate::AutomationCurve {
                keyframes: keys,
                motion: None,
            },
            duration: TimeCode(now.end - start),
            sampling: self.sampling,
        };
        // The shared part changes recording rate. The two outside pieces
        // play the follower's own recording at their original positions.
        let shared = if starts_early { 0 } else { i64::MIN }..until;
        fractions::carry(&mut remap, leader, &theirs, &ours, later, start, shared)?;
        trim_held_ends(&mut remap, None);
        Ok(remap)
    }
}

/// The edits that make room for clips that are about to last as long as
/// `lasting` says, each on its own track. Tracks that ripple together move
/// together, once, with the markers. On a track that does not, only the clips
/// after the one that grows move. A track with room enough stays as it is.
///
/// # Errors
/// Returns [`OpError`] when a clip is missing or a time overflows.
pub fn make_room(
    document: &Document,
    lasting: &[(ClipId, TimeCode)],
) -> Result<Vec<Operation>, OpError> {
    let mut spans = Vec::new();
    for &(id, duration) in lasting {
        spans.push((Span::of(document, id)?, duration));
    }
    spans.sort_by_key(|(span, _)| span.end);
    let mut room = Room::default();
    for (span, duration) in spans {
        let start = room.position(span)?;
        let end = start.checked_add(duration).ok_or(OpError::TimeOverflow)?;
        room.place(span, start..end)?;
    }
    Ok(room.operations(Vec::new()))
}

struct Change {
    duration: TimeCode,
    operations: Vec<Operation>,
}

impl Change {
    fn remapped(clip: ClipId, remap: TimeRemap) -> Self {
        Self {
            duration: remap.duration,
            operations: vec![Operation::SetClipTimeRemap { clip, remap }],
        }
    }
}

#[derive(Clone, Copy)]
struct Span<'a> {
    clip: &'a Clip,
    track: &'a Track,
    index: usize,
    end: TimeCode,
}

impl<'a> Span<'a> {
    fn of(document: &'a Document, id: ClipId) -> Result<Self, OpError> {
        let (track, index) = crate::operation::find_clip(document, id)?;
        let track = &document.tracks[track];
        let clip = &track.clips[index];
        let end = document.clip_end(clip)?;
        Ok(Self {
            clip,
            track,
            index,
            end,
        })
    }

    const fn start(self) -> TimeCode {
        self.clip.timeline_start
    }
}

#[derive(Default)]
struct Room {
    gaps: Vec<(TrackId, TimeCode, TimeCode)>,
    moves: BTreeMap<(TrackId, TimeCode), (ClipId, TimeCode)>,
    ends: BTreeMap<ClipId, TimeCode>,
}

impl Room {
    fn shifted(&self, frame: TimeCode) -> Result<TimeCode, OpError> {
        self.gaps.iter().try_fold(frame, |frame, (_, at, by)| {
            if frame >= *at {
                frame.checked_add(*by).ok_or(OpError::TimeOverflow)
            } else {
                Ok(frame)
            }
        })
    }

    fn position(&self, span: Span<'_>) -> Result<TimeCode, OpError> {
        let start = span.start();
        if span.track.sync_lock {
            self.shifted(start)
        } else {
            Ok(self
                .moves
                .get(&(span.track.id, start))
                .map_or(start, |&(_, to)| to))
        }
    }

    /// The other half of a split can be on another track. A cut that
    /// moves left must stop at the preceding clip on this track.
    fn at_cut(
        &self,
        document: &Document,
        span: Span<'_>,
        cut: TimeCode,
    ) -> Result<TimeCode, OpError> {
        let Some(previous) = span.track.clips[..span.index].last() else {
            return Ok(cut);
        };
        let end = match self.ends.get(&previous.id) {
            Some(&end) => end,
            None => self
                .position(Span::of(document, previous.id)?)?
                .checked_add(document.clip_duration(previous)?)
                .ok_or(OpError::TimeOverflow)?,
        };
        Ok(cut.max(end))
    }

    /// Visit the old ends in order. Only open room that earlier gaps have
    /// not already provided, including those opened on other tracks.
    fn place(&mut self, span: Span<'_>, to: Range<TimeCode>) -> Result<(), OpError> {
        self.ends.insert(span.clip.id, to.end);
        let track = span.track;
        let start = span.start();
        let here = self.position(span)?;
        let at = if track.sync_lock {
            self.shifted(span.end)?
        } else {
            here.checked_add(TimeCode(span.end.0 - start.0))
                .ok_or(OpError::TimeOverflow)?
        };
        if here != to.start {
            let from = if track.sync_lock { here } else { start };
            self.moves
                .insert((track.id, from), (span.clip.id, to.start));
        }
        let Some(next) = track.clips.get(span.index + 1) else {
            return Ok(());
        };
        if to.end <= at {
            return Ok(());
        }
        let more = to.end.0 - at.0;
        let short = more - (next.timeline_start.0 - span.end.0);
        if short <= 0 {
            return Ok(());
        }
        if track.sync_lock {
            let duration = if self.gaps.is_empty() {
                TimeCode(more)
            } else {
                TimeCode(short)
            };
            self.gaps.push((track.id, at, duration));
        } else {
            for clip in &track.clips[span.index + 1..] {
                let from = clip.timeline_start;
                let (_, to) = self
                    .moves
                    .entry((track.id, from))
                    .or_insert((clip.id, from));
                *to = to
                    .checked_add(TimeCode(more))
                    .ok_or(OpError::TimeOverflow)?;
            }
        }
        Ok(())
    }

    fn operations(self, shorten: Vec<Operation>) -> Vec<Operation> {
        let mut operations: Vec<_> = self
            .gaps
            .into_iter()
            .map(|(track, at, duration)| Operation::RippleInsertGap {
                track,
                at,
                duration,
            })
            .collect();
        operations.extend(shorten);
        // Move left from the first clip and right from the last so each
        // intermediate edit still leaves the clips in order.
        let mut right = Vec::new();
        for ((to_track, from), (clip, to)) in self.moves {
            let edit = Operation::MoveClip { clip, to_track, to };
            if to < from {
                operations.push(edit);
            } else if to > from {
                right.push(edit);
            }
        }
        operations.extend(right.into_iter().rev());
        operations
    }
}
