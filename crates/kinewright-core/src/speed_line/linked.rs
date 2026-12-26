//! The edits that make a clip play a line: with the clips linked to it kept in
//! step, and room made for every one that gets longer.

use super::{SpeedLine, fitted, rounded_up, without_held_ends};
use crate::{
    Clip, ClipContent, ClipId, Document, FrameSampling, Keyframe, MILLI_FRAMES, OpError, Operation,
    REAL_TIME, TimeCode, TimeRemap, Track, TrackId,
    time_remap::{range_at_one_speed, refused, source_position_up},
};
use std::{collections::BTreeMap, ops::Range};

/// A changed clip, for the clips linked to it.
struct Leader<'a> {
    was: &'a SpeedLine,
    now: &'a SpeedLine,
    remap: &'a TimeRemap,
}

impl Leader<'_> {
    /// How many frames it got longer.
    const fn grown(&self) -> i64 {
        self.remap.duration.0 - self.was.duration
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
        let lasts = self.remap.duration.0;
        let forward = direction(&old, self.was.duration);
        if forward == 0 || forward != direction(&new, lasts) {
            return (at + self.grown()).clamp(1, lasts);
        }
        let place = source_position_up(&old, at) * forward;
        // A held frame is reached once and left later: keep the same distance
        // into it.
        let reached = |keys: &[Keyframe], lasts: i64, place: i64| {
            first(lasts, |at| source_position_up(keys, at) * forward >= place)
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
        let find = |id: ClipId| document.clip(id).ok_or(OpError::MissingClip(id));
        let primary = find(clip)?;
        let was = Self::of(document, primary)?;
        if *self == was {
            return Ok(Vec::new());
        }
        let remap = self.playable(primary, self.remap())?;
        let leader = Leader {
            was: &was,
            now: self,
            remap: &remap,
        };
        let constant = self.constant();
        let mut changes = Vec::new();
        let mut lasting = Vec::new();
        let mut change = |member: &Clip, line: &Self, remap: TimeRemap, speed: Option<u32>| {
            let mut level = member.clone();
            // One speed plays the clip's range, so a curve that left it wider
            // first gives way to a level one.
            let moved = match (speed, &member.time_remap) {
                (Some(_), Some(_)) => line.moved_range(member, &remap)?,
                _ => None,
            };
            let lasts = match speed {
                Some(speed) => {
                    if let Some(range) = &moved {
                        level.source_range = range.clone();
                    }
                    document.clip_duration_at_speed(&level, speed)?
                }
                None => remap.duration,
            };
            lasting.push((member.id, lasts));
            if speed.is_none() || moved.is_some() {
                changes.push(Operation::SetClipTimeRemap {
                    clip: member.id,
                    remap,
                });
            }
            changes.extend(speed.map(|speed_percent| Operation::SetClipSpeed {
                clip: member.id,
                speed_percent,
            }));
            Ok::<_, OpError>(())
        };
        change(primary, self, remap.clone(), constant)?;
        // How frames mix is each clip's own.
        let mixes_only = constant.is_none()
            && (&self.knots, &self.stretches, self.duration)
                == (&was.knots, &was.stretches, was.duration);
        for id in members.iter().copied().filter(|id| *id != clip) {
            let member = find(id)?;
            let plays = matches!(
                member.content,
                ClipContent::Media | ClipContent::Composite(_)
            );
            if !plays || mixes_only {
                continue;
            }
            let line = Self::of(document, member)?;
            let later = primary.timeline_start.0 - member.timeline_start.0;
            if later >= line.duration || -later >= was.duration {
                // The two never play at the same time.
                continue;
            }
            let remap = line.playable(member, line.following(&leader, later))?;
            let speed = constant.filter(|speed| {
                let speed = i64::from(*speed) * (REAL_TIME / 100);
                line.plays_at(0..later, speed)
                    && line.plays_at(later + was.duration..line.duration, speed)
            });
            change(member, &line, remap, speed)?;
        }
        let mut operations = make_room(document, &lasting)?;
        operations.append(&mut changes);
        Ok(operations)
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

    /// The range `remap` plays, when it is not the one `clip` leaves.
    fn moved_range(
        &self,
        clip: &Clip,
        remap: &TimeRemap,
    ) -> Result<Option<Range<TimeCode>>, OpError> {
        let mut plain = remap.clone();
        plain.sampling = FrameSampling::Nearest;
        let range = plain
            .source_range(self.source_end())
            .map_err(|reason| refused(clip, reason))?;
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

    /// The curve of a linked clip whose line is `self` and which starts
    /// `later` frames before its leader. It plays the leader's speeds while
    /// both play, and its own before and after.
    fn following(&self, leader: &Leader<'_>, later: i64) -> TimeRemap {
        let lasted = leader.was.duration;
        let (starts_early, ends_late) = (later > 0, self.duration + -later > lasted);
        // The first moment both play, where they are in step.
        let meets = (-later).max(0);
        let from = source_position_up(&leader.was.keys(), meets);
        let here = source_position_up(&self.keys(), meets + later);
        let mapped = |place: i64| {
            let (ours, theirs) = (self.source_rate, leader.now.source_rate);
            let moved = i128::from(place - from)
                * i128::from(ours.numerator())
                * i128::from(theirs.denominator());
            let by = i128::from(ours.denominator()) * i128::from(theirs.numerator());
            here.saturating_add(rounded_up(moved, by))
        };
        let end = leader.remap.duration.0;
        let mut theirs = leader.now.clone();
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
                        at: TimeCode(key.at.0 + leader.grown()),
                        ..key
                    }),
            );
        }
        let theirs = theirs.keys().into_iter();
        keys.extend(
            theirs
                .filter(|key| (!starts_early || key.at.0 >= 0) && key.at.0 < until)
                .map(|key| Keyframe {
                    at: TimeCode(key.at.0.saturating_add(later)),
                    value: mapped(key.value),
                    ..key
                }),
        );
        keys.append(&mut tail);
        let duration = leader.end_from(self.duration - later) + later;
        let remap = TimeRemap {
            curve: without_held_ends(keys),
            duration: TimeCode(duration.max(1)),
            sampling: self.sampling,
        };
        fitted(remap, self.end)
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
    let mut grown = Vec::new();
    for (id, lasts) in lasting {
        let holds = |track: &&Track| track.clips.iter().any(|clip| clip.id == *id);
        let track = (document.tracks.iter().find(holds)).ok_or(OpError::MissingClip(*id))?;
        let clip = document.clip(*id).ok_or(OpError::MissingClip(*id))?;
        let lasted = document.clip_duration(clip)?;
        let start = clip.timeline_start;
        let end = start.checked_add(lasted).ok_or(OpError::TimeOverflow)?;
        let more = lasts.checked_sub(lasted).ok_or(OpError::TimeOverflow)?;
        start.checked_add(*lasts).ok_or(OpError::TimeOverflow)?;
        if more > TimeCode::ZERO {
            grown.push((start..end, more, track));
        }
    }
    grown.sort_by_key(|(span, ..)| span.end);
    let next = |track: &Track, end: TimeCode| {
        let starts = track.clips.iter().map(|clip| clip.timeline_start);
        starts.filter(|start| *start >= end).min()
    };
    let mut operations = Vec::new();
    // What the gaps opened so far moved, from which frame on.
    let mut gaps: Vec<(TimeCode, TimeCode)> = Vec::new();
    // Where each clip of the tracks that stay goes, from the first to the last.
    let mut moves: BTreeMap<(TrackId, TimeCode), (ClipId, TimeCode)> = BTreeMap::new();
    for (span, more, track) in grown {
        let Some(next) = next(track, span.end) else {
            continue;
        };
        if !track.sync_lock {
            if next.0 - span.end.0 < more.0 {
                let after = track.clips.iter();
                for clip in after.filter(|clip| clip.timeline_start >= span.end) {
                    let from = clip.timeline_start;
                    let (_, to) = moves.entry((track.id, from)).or_insert((clip.id, from));
                    *to = to.checked_add(more).ok_or(OpError::TimeOverflow)?;
                }
            }
            continue;
        }
        let shifted = |frame: TimeCode| {
            gaps.iter().try_fold(frame, |frame, (at, by)| {
                if frame >= *at {
                    frame.checked_add(*by).ok_or(OpError::TimeOverflow)
                } else {
                    Ok(frame)
                }
            })
        };
        // A clip moves with its first frame.
        let at = shifted(span.start)?
            .checked_add(TimeCode(span.end.0 - span.start.0))
            .ok_or(OpError::TimeOverflow)?;
        let end = at.checked_add(more).ok_or(OpError::TimeOverflow)?;
        let short = end.0 - shifted(next)?.0;
        if short <= 0 {
            continue;
        }
        let duration = if gaps.is_empty() {
            more
        } else {
            TimeCode(short)
        };
        gaps.push((at, duration));
        operations.push(Operation::RippleInsertGap {
            track: track.id,
            at,
            duration,
        });
    }
    // The last goes first, so none lands on one that has yet to move.
    operations.extend(
        moves
            .into_iter()
            .rev()
            .map(|((to_track, _), (clip, to))| Operation::MoveClip { clip, to_track, to }),
    );
    Ok(operations)
}
