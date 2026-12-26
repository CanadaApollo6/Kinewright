//! What an edit did to layers through the clips they follow.
//!
//! The question is always what the parents do to a layer at each of its own
//! frames, before the edit and after it. That is worked out and compared, at
//! the frames where it can differ.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::cuts::{Index, ramp_offset, same_motion, same_transforms, shows_the_same, transforms};
use super::{PARENT_DEPTH_MAX, ParentLink, ParentOffset, Placement};
use crate::composite::Timeline;
use crate::{
    AutomationCurve, Clip, ClipId, Document, Effect, KeyframeInterpolation, TimeCode, TrackId,
};

/// One link up from a layer.
#[derive(Clone, Copy)]
pub(super) struct Step<'a> {
    pub(super) offset: ParentOffset,
    /// The effects of the clip that is followed, and where it starts.
    pub(super) parent: Option<(&'a [Effect], i64)>,
}

/// Every link from `link` up, with `find` to look clips up.
pub(super) fn steps<'a>(
    mut link: Option<ParentLink>,
    find: impl Fn(ClipId) -> Option<&'a Clip>,
) -> impl Iterator<Item = Step<'a>> {
    (0..=PARENT_DEPTH_MAX).map_while(move |_| {
        let up = link.take()?;
        let parent = up.clip.and_then(&find);
        link = parent.and_then(|clip| clip.parent.as_deref().copied());
        Some(Step {
            offset: up.offset,
            parent: parent.map(|clip| (clip.effects.as_slice(), clip.timeline_start.0)),
        })
    })
}

/// What a step follows, moved in time by `by` frames.
fn along<'a>(step: &Step<'a>, by: i64) -> Option<(&'a [Effect], i64)> {
    let (effects, start) = step.parent?;
    Some((effects, start.saturating_add(by)))
}

/// Take a picture up a chain of links at a frame of the timeline.
pub(super) fn carry<'a>(
    mut picture: Placement,
    steps: impl IntoIterator<Item = Step<'a>>,
    at: TimeCode,
    frame: (u32, u32),
) -> Placement {
    for step in steps {
        if step.offset != ParentOffset::NONE {
            picture = step.offset.placement(frame).after(&picture);
        }
        if let Some((effects, start)) = step.parent {
            let local = TimeCode(at.0.saturating_sub(start));
            picture = Placement::of(effects, local, frame).after(&picture);
        }
    }
    picture
}

/// The layers that an edit moved in time against what carries them, so that
/// their parents now take them elsewhere. A parent that another part took over
/// from counts, and so do keys that were fitted to a new clip length. Layers
/// that were given another parent or offset are left out, and so is what new
/// values of a parent do: both are asked for.
#[must_use]
pub fn slipped_layers(before: &Document, after: &Document) -> Vec<ClipId> {
    let mut slipped = Vec::new();
    for change in changes(before, after) {
        slipped.extend(
            (change.new.timeline.video_clips())
                .filter(|layer| layer.parent.is_some())
                .filter(|layer| change.slipped(layer))
                .map(|layer| layer.id),
        );
    }
    slipped
}

/// What an edit did to layers that were there before, only through the clips
/// they follow.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CarriedLayers {
    /// Seen elsewhere at one of their own frames, for whatever reason.
    pub moved: Vec<ClipId>,
    /// Following another part of the same clip, without having moved.
    pub repointed: Vec<ClipId>,
}

impl CarriedLayers {
    #[must_use]
    pub fn between(before: &Document, after: &Document) -> Self {
        let mut layers = Self::default();
        for change in changes(before, after) {
            for layer in change.new.timeline.video_clips() {
                let Some(was) = change.old.clip(layer.id) else {
                    continue;
                };
                if was.parent.is_none() && layer.parent.is_none() {
                    continue;
                }
                let [old, new] = [(&change.old, was), (&change.new, layer)].map(|(side, clip)| {
                    steps(clip.parent.as_deref().copied(), |id| side.clip(id)).collect::<Vec<_>>()
                });
                if change.differs(was, layer, &old, &new) {
                    layers.moved.push(layer.id);
                } else if let (Some(old), Some(new)) = (was.parent.as_deref(), &layer.parent)
                    && old.clip != new.clip
                    && change.same_link(*old, **new)
                {
                    layers.repointed.push(layer.id);
                }
            }
        }
        layers
    }
}

/// A piece that fits just one original, though it may also be a copy.
struct Claim {
    cut: Range<TimeCode>,
    moved: u64,
    /// Farthest end among this claim and all those starting earlier.
    through: TimeCode,
}

/// One timeline before and after an edit.
struct Change<'a> {
    /// Additional work to prove equal placements between keys, shared by
    /// the layers on this timeline. A constant interval needs one comparison.
    remaining: Cell<usize>,
    old: Index<'a>,
    new: Index<'a>,
    /// Clips there were that no longer show all they did, by track.
    cut: OnceCell<HashMap<TrackId, Vec<&'a Clip>>>,
    /// Several candidates can follow pieces of the same freshly cut parent.
    origins: RefCell<HashMap<ClipId, Option<&'a Clip>>>,
    /// Old timeline intervals that can only have gone to one of the new pieces.
    taken: RefCell<HashMap<usize, Vec<Claim>>>,
    /// Which cut clip each clip of a track was a part of, for tracks asked about.
    runs: RefCell<HashMap<usize, HashMap<ClipId, usize>>>,
}

// Compare at the original cut, before either piece was moved. Authored
// keys on the right count from its new local zero, including hidden keys.
fn keeps_effects(whole: &Clip, piece: &Clip, at: TimeCode) -> bool {
    let shift = at.0 - whole.timeline_start.0;
    let same_curve = |a: &AutomationCurve, b: &AutomationCurve| {
        a.keyframes.len() == b.keyframes.len()
            && a.keyframes.iter().zip(&b.keyframes).all(|(a, b)| {
                crate::Keyframe {
                    at: TimeCode(a.at.0.saturating_sub(shift)),
                    ..*a
                } == *b
            })
    };
    let same_enable = |a: Option<&AutomationCurve>, b: Option<&AutomationCurve>| match (a, b) {
        (Some(a), Some(b)) => same_curve(a, b),
        _ => a.is_none() && b.is_none(),
    };
    whole.blend_mode == piece.blend_mode
        && whole.enabled == piece.enabled
        && whole.track_matte == piece.track_matte
        && same_enable(
            whole.enabled_curve.as_deref(),
            piece.enabled_curve.as_deref(),
        )
        && whole.effects.len() == piece.effects.len()
        && whole.effects.iter().zip(&piece.effects).all(|(a, b)| {
            a.name == b.name
                && a.parameters == b.parameters
                && a.enabled == b.enabled
                && same_enable(a.enabled_curve.as_ref(), b.enabled_curve.as_ref())
                && a.keyframes.keys().eq(b.keyframes.keys())
                && a.keyframes
                    .values()
                    .zip(b.keyframes.values())
                    .all(|(a, b)| same_curve(a, b))
        })
}

/// The timelines that exist on both sides and hold linked layers.
fn changes<'a>(before: &'a Document, after: &'a Document) -> impl Iterator<Item = Change<'a>> {
    let linked = |timeline: Timeline<'_>| timeline.video_clips().any(|clip| clip.parent.is_some());
    (after.timelines()).filter_map(move |new| {
        let old = before.timelines().find(|timeline| timeline.id == new.id)?;
        (linked(new) || linked(old)).then(|| Change {
            remaining: Cell::new(1_000_000),
            old: Index::of(old),
            new: Index::of(new),
            cut: OnceCell::new(),
            origins: RefCell::default(),
            taken: RefCell::default(),
            runs: RefCell::default(),
        })
    })
}

impl<'a> Change<'a> {
    fn slipped(&self, layer: &'a Clip) -> bool {
        self.origin(layer).is_some_and(|was| {
            (self.old_steps(was, layer)).is_some_and(|old| {
                let link = layer.parent.as_deref().copied();
                let new: Vec<_> = steps(link, |id| self.new.clip(id)).collect();
                self.differs(was, layer, &old, &new)
            })
        })
    }

    // A split can reuse the highest ID just removed. A new piece on a
    // different track from an unrelated recording can have that ID.
    fn kept_id(&self, layer: &Clip) -> Option<&'a Clip> {
        let (old_track, old) = self.old.place(layer.id)?;
        if layer.time_remap.is_some() && old.asset != layer.asset {
            let (new_track, _) = self.new.place(layer.id)?;
            if self.old.timeline.tracks[old_track].id != self.new.timeline.tracks[new_track].id {
                return None;
            }
        }
        Some(old)
    }

    /// The clip as it was before the edit, or the one it was cut from.
    fn origin(&self, layer: &Clip) -> Option<&'a Clip> {
        if let Some(was) = self.kept_id(layer) {
            return Some(was);
        }
        if let Some(&found) = self.origins.borrow().get(&layer.id) {
            return found;
        }
        let found = self.cut_from(layer).or_else(|| self.old.clip(layer.id));
        self.origins.borrow_mut().insert(layer.id, found);
        found
    }

    fn cut_from(&self, layer: &Clip) -> Option<&'a Clip> {
        let (track, _) = self.new.place(layer.id)?;
        let left_of = |whole: &Clip| self.new.clip(whole.id);
        let cut = self.cut.get_or_init(|| {
            let shows_less = |whole: &&Clip| {
                left_of(whole).is_none_or(|left| {
                    if let (Some(a), Some(b)) = (&whole.time_remap, &left.time_remap) {
                        return b.duration < a.duration;
                    }
                    left.source_range.start > whole.source_range.start
                        || left.source_range.end < whole.source_range.end
                })
            };
            (self.old.timeline.tracks.iter())
                .map(|track| (track.id, track.clips.iter().filter(shows_less).collect()))
                .collect()
        });
        // A copy looks the same, but the clip it was made from still shows it.
        let originals = cut.get(&self.new.timeline.tracks[track].id)?;
        if layer.time_remap.is_none() {
            let shown = &layer.source_range;
            return originals.iter().copied().find(|whole| {
                whole.time_remap.is_none()
                    && shows_the_same(whole, layer)
                    && whole.source_range.start <= shown.start
                    && shown.end <= whole.source_range.end
                    && left_of(whole).is_none_or(|left| {
                        left.source_range.end <= shown.start || shown.end <= left.source_range.start
                    })
            });
        }
        let mut candidates = originals
            .iter()
            .filter_map(|whole| self.part_of(whole, layer));
        let first = candidates.next()?;
        let Some(second) = candidates.next() else {
            return Some(first.0);
        };
        // Two freezes can show the same frame. First account for pieces
        // whose duration or curve leaves them only one possible origin.
        // A remaining tail can meet a prefix or the end of an overwrite.
        [first, second]
            .into_iter()
            .chain(candidates)
            .min_by_key(|(whole, adjoining, cut)| {
                let same_parent = self.same_parent(whole, layer);
                let meets_cut = *adjoining || self.cover_ends_at_cut(track, cut.start, layer.id);
                // A pasted copy can be closer than the moved original.
                // Prefer the parent and effects inherited at the cut.
                // Distance breaks ties between otherwise identical pieces.
                let distance = cut.start.0.abs_diff(layer.timeline_start.0);
                let claimed = self.claimed_by(track, originals, cut);
                (
                    !same_parent,
                    !(meets_cut && distance == 0),
                    !self.follows_at_cut(whole, layer, cut.start),
                    !keeps_effects(whole, layer, cut.start),
                    claimed.is_some_and(|other| other <= distance),
                    !meets_cut,
                    claimed.is_some(),
                    distance,
                )
            })
            .map(|(whole, _, _)| whole)
    }

    // A child cut at a join between two parts of its parent follows
    // the next part. A later cut in the parent can change its ID again.
    fn follows_at_cut(&self, whole: &Clip, piece: &Clip, at: TimeCode) -> bool {
        if whole.parent == piece.parent {
            return true;
        }
        let Some(parent) = whole.parent_clip().and_then(|id| self.old.clip(id)) else {
            return false;
        };
        piece
            .parent_clip()
            .and_then(|id| self.new.clip(id))
            .and_then(|parent| self.origin(parent))
            .is_some_and(|was| {
                parent.id == was.id
                    || self.can_inherit(whole, parent, was, at)
                    || (self.old.end(parent) == Some(at) && was.timeline_start == at)
            })
    }

    // On deletion a child follows the nearest surviving part on either
    // side. It may have moved before or after that handover. The only
    // further step is a cut at that part's end, which takes the right
    // child to the next part of the parent. The left child must have
    // followed the intervening part for that cut to reach the next one.
    fn can_inherit(&self, whole: &Clip, gone: &Clip, heir: &Clip, at: TimeCode) -> bool {
        if self
            .new
            .clip(gone.id)
            .is_some_and(|piece| self.kept_id(piece).is_some())
        {
            return false;
        }
        let Some((track, _)) = self.old.place(gone.id) else {
            return false;
        };
        let first = gone.timeline_start.min(heir.timeline_start);
        let last = gone.timeline_start.max(heir.timeline_start);
        let parts = &self.old.timeline.tracks[track].clips;
        let start = parts.partition_point(|clip| clip.timeline_start <= first);
        parts[start..]
            .iter()
            .take_while(|clip| clip.timeline_start < last)
            .all(|clip| {
                self.new.clip(clip.id).is_none()
                    || (heir.timeline_start == at
                        && self.old.end(clip) == Some(at)
                        && self
                            .new
                            .clip(whole.id)
                            .is_none_or(|left| left.parent_clip() == Some(clip.id)))
            })
    }

    /// The part of the original curve this piece would consume, measured
    /// on the old timeline where the originals do not overlap.
    fn part_of(&self, whole: &'a Clip, layer: &Clip) -> Option<(&'a Clip, bool, Range<TimeCode>)> {
        if !shows_the_same(whole, layer) {
            return None;
        }
        let a = whole.time_remap.as_ref()?;
        let b = layer.time_remap.as_ref()?;
        let start = ramp_offset(a, b)?;
        let end = start + b.duration.0;
        if start < 0 || end > a.duration.0 {
            return None;
        }
        let adjoining = if let Some(left) = self.new.clip(whole.id) {
            let rest = left.time_remap.as_ref()?;
            let at = ramp_offset(a, rest)?;
            let until = at + rest.duration.0;
            if until > start && end > at {
                return None;
            }
            until == start || end == at
        } else {
            false
        };
        let cut = whole.timeline_start.checked_add(TimeCode(start))?;
        Some((whole, adjoining, cut..cut.checked_add(b.duration)?))
    }

    // A new parent can be another cut on this track. Check whether its
    // source matches here, and resolve its origin only after we know
    // which intervals the other pieces need.
    fn possible_parent(&self, whole: &Clip, piece: &Clip) -> bool {
        let (Some(a), Some(b)) = (whole.parent.as_deref(), piece.parent.as_deref()) else {
            return whole.parent == piece.parent;
        };
        let (Some(old), Some(new)) = (a.clip, b.clip) else {
            return a == b;
        };
        // Replacing a recording and moving it to a different track can
        // leave the parent link intact. No origin lookup is needed.
        if old == new {
            return a == b;
        }
        let (Some(left), Some(right)) = (self.old.clip(old), self.new.clip(new)) else {
            return false;
        };
        // An old ID can now belong to a new split. Only a retained
        // parent can be compared here without resolving another cut.
        if self.kept_id(right).is_some() {
            return self.same_link(*a, *b);
        }
        a.offset == b.offset
            && shows_the_same(left, right)
            && match (&left.time_remap, &right.time_remap) {
                (Some(old), Some(new)) => ramp_offset(old, new).is_some(),
                (old, new) => old == new,
            }
    }

    fn claimed_by(
        &self,
        track: usize,
        originals: &[&'a Clip],
        cut: &Range<TimeCode>,
    ) -> Option<u64> {
        let mut taken = self.taken.borrow_mut();
        let ranges = taken.entry(track).or_insert_with(|| {
            let mut unique = Vec::new();
            for piece in &self.new.timeline.tracks[track].clips {
                if piece.time_remap.is_none() || self.kept_id(piece).is_some() {
                    continue;
                }
                let mut fits = originals
                    .iter()
                    .filter_map(|whole| self.part_of(whole, piece));
                if let Some((whole, _, range)) = fits.next()
                    && fits.next().is_none()
                    && self.possible_parent(whole, piece)
                {
                    unique.push(Claim {
                        moved: range.start.0.abs_diff(piece.timeline_start.0),
                        through: range.end,
                        cut: range,
                    });
                }
            }
            // Keep the farthest end up to each start, including copies.
            unique.sort_unstable_by_key(|claim| claim.cut.start);
            let mut end = TimeCode::ZERO;
            for claim in &mut unique {
                end = end.max(claim.cut.end);
                claim.through = end;
            }
            unique
        });
        let past = ranges.partition_point(|claim| claim.cut.start < cut.end);
        ranges[..past]
            .iter()
            .rev()
            .take_while(|claim| claim.through > cut.start)
            .filter(|claim| claim.cut.end > cut.start)
            .map(|claim| claim.moved)
            .min()
    }

    fn cover_ends_at_cut(&self, track: usize, at: TimeCode, tail: ClipId) -> bool {
        let clips = &self.new.timeline.tracks[track].clips;
        let index = clips.partition_point(|clip| clip.timeline_start < at);
        index > 0 && clips[index - 1].id != tail && self.new.end(&clips[index - 1]) == Some(at)
    }

    /// What carried a layer before, with the new values of any parent that was
    /// given some. `None` when the layer itself was given another parent.
    fn old_steps(&self, was: &'a Clip, layer: &'a Clip) -> Option<Vec<Step<'a>>> {
        let mut found = Vec::new();
        let (mut old, mut new) = (was, layer);
        for depth in 0..=PARENT_DEPTH_MAX {
            let links = [old, new].map(|clip| clip.parent.as_deref().copied());
            let [Some(old_link), Some(new_link)] = links else {
                if links == [None, None] {
                    break;
                }
                if depth == 0 {
                    return None;
                }
                found.extend(steps(links[1], |id| self.new.clip(id)));
                break;
            };
            if !self.same_link(old_link, new_link) {
                if depth == 0 {
                    return None;
                }
                found.extend(steps(Some(new_link), |id| self.new.clip(id)));
                break;
            }
            let pair = (old_link.clip.and_then(|id| self.old.clip(id)))
                .zip(new_link.clip.and_then(|id| self.new.clip(id)));
            found.push(Step {
                offset: old_link.offset,
                parent: pair.map(|(old, new)| {
                    if self.was_given_values(old, new) {
                        let start = new.timeline_start.0 - self.moved_by(old, new);
                        (new.effects.as_slice(), start)
                    } else {
                        (old.effects.as_slice(), old.timeline_start.0)
                    }
                }),
            });
            let Some(pair) = pair else { break };
            (old, new) = pair;
        }
        Some(found)
    }

    fn same_parent(&self, whole: &Clip, piece: &Clip) -> bool {
        match (whole.parent.as_deref(), piece.parent.as_deref()) {
            (Some(a), Some(b)) => self.same_link(*a, *b),
            (a, b) => a == b,
        }
    }

    /// Whether two links are the same but for a cut in what they follow.
    fn same_link(&self, old: ParentLink, new: ParentLink) -> bool {
        old.offset == new.offset
            && match (old.clip, new.clip) {
                (Some(old), Some(new)) => old == new || self.was_one_with(old, new),
                (old, new) => old == new,
            }
    }

    /// Whether `new` is a part of the clip that `old` was a part of.
    fn was_one_with(&self, old: ClipId, new: ClipId) -> bool {
        let Some((track, _)) = self.old.place(old) else {
            return false;
        };
        let origin = self.new.clip(new).and_then(|new| self.origin(new));
        let mut runs = self.runs.borrow_mut();
        let run = runs.entry(track).or_insert_with(|| {
            (self.old.runs(track, &HashSet::new()).iter().enumerate())
                .flat_map(|(run, clips)| clips.iter().map(move |clip| (clip.id, run)))
                .collect()
        });
        origin.is_some_and(|origin| run.get(&origin.id).is_some_and(|it| run[&old] == *it))
    }

    /// How far an edit moved a clip in time, by the frames it shows. Trimming
    /// or cutting one moves nothing.
    fn moved_by(&self, old: &Clip, new: &Clip) -> i64 {
        let start = new.timeline_start.0 - old.timeline_start.0;
        match (&old.time_remap, &new.time_remap) {
            (Some(a), Some(b)) => {
                let offset = ramp_offset(a, b).unwrap_or(0);
                // Trimming can rebase a single held key and keep the same
                // duration. Edits to that key alone cannot move the hold.
                if offset != start
                    && a.duration == b.duration
                    && a.curve.keyframes.len() == 1
                    && b.curve.keyframes.len() == 1
                {
                    return start;
                }
                return start - offset;
            }
            (None, None) => {}
            _ => return start,
        }
        let [from, to] = [old, new].map(|clip| clip.source_range.start);
        if start == 0 && from == to {
            return 0;
        }
        if self.old.end(old) == self.new.end(new) {
            // Rolling a cut resizes the span on the right without changing
            // its source in-point. Moving it and trimming its tail instead
            // leaves the same end, but does not roll the preceding clip.
            let preceding = |index: &Index<'_>, clip: &Clip| {
                let (track, _) = index.place(clip.id)?;
                let track = &index.timeline.tracks[track];
                let before = track
                    .clips
                    .partition_point(|other| other.timeline_start < clip.timeline_start);
                let left = track.clips.get(before.checked_sub(1)?)?;
                (index.end(left)? == clip.timeline_start).then_some((track.id, left.id))
            };
            if from != to
                || preceding(&self.old, old)
                    .is_some_and(|left| Some(left) == preceding(&self.new, new))
            {
                return 0;
            }
        }
        if from == to {
            return start;
        }
        if old.speed_percent != new.speed_percent {
            return start;
        }
        let between = Clip {
            asset: old.asset,
            speed_percent: old.speed_percent,
            ..Clip::showing(
                old.id,
                old.content.clone(),
                from.min(to)..from.max(to),
                from,
            )
        };
        let between = (self.old.timeline.clip_duration(&between)).map_or(0, |length| length.0);
        start - if from < to { between } else { -between }
    }

    /// Whether a parent has other values or keys than before, and not only keys
    /// that went along with the clip, stayed in place under a trim, or were
    /// fitted to its new length.
    fn was_given_values(&self, old: &Clip, new: &Clip) -> bool {
        let start = new.timeline_start.0 - old.timeline_start.0;
        let shifts = [0, start, self.moved_by(old, new)];
        !same_transforms(&old.effects, &new.effects, |old, new| {
            let same_values = old.keyframes.len() == new.keyframes.len()
                && (old.keyframes.iter().zip(&new.keyframes)).all(|(old, new)| {
                    old.value == new.value && old.interpolation == new.interpolation
                });
            let fitted = old.motion.is_some() && (new.motion.is_none() || old.motion == new.motion);
            let shifted = |by: i64| {
                (old.keyframes.iter().zip(&new.keyframes))
                    .all(|(old, new)| new.at.0 + start - old.at.0 == by)
            };
            same_values && (fitted || old.keyframes.len() < 2 || shifts.into_iter().any(shifted))
        })
    }

    /// Whether the parents take a layer elsewhere than before at one of the
    /// frames it shows.
    fn differs(&self, was: &Clip, layer: &Clip, old: &[Step<'_>], new: &[Step<'_>]) -> bool {
        let moved_by = self.moved_by(was, layer);
        let same = |old: &Step<'_>, new: &Step<'_>| {
            old.offset == new.offset
                && match (along(old, moved_by), new.parent) {
                    (Some(old), Some(new)) => same_motion(old, new),
                    (old, new) => old.is_none() && new.is_none(),
                }
        };
        if old.len() == new.len() && old.iter().zip(new).all(|(old, new)| same(old, new)) {
            return false;
        }
        let first = layer.timeline_start.0;
        let last = (self.new.end(layer)).map_or(first, |end| (end.0 - 1).max(first));
        let frame = self.new.timeline.resolution;
        let place = |steps: &[Step<'_>], at: i64| {
            carry(
                Placement::FULL_FRAME,
                steps.iter().copied(),
                TimeCode(at),
                frame,
            )
        };
        let mut at = first;
        loop {
            let then = at.saturating_sub(moved_by);
            if place(old, then) != place(new, at) {
                return true;
            }
            if at == last {
                return false;
            }
            let mut span = last - at + 1;
            let mut cost = 1;
            constrain_run(old, then, &mut span, &mut cost);
            constrain_run(new, at, &mut span, &mut cost);
            if span > last - at {
                return false;
            }
            // An edit must never be authorized on a sample of frames. If
            // comparing the rest would be too costly, require the layer.
            let Some(left) = self.remaining.get().checked_sub(cost) else {
                return true;
            };
            self.remaining.set(left);
            at += span;
        }
    }
}

/// How many frames, including this one, have the same transform inputs?
/// Between unequal keys even a linear curve can change on a single frame
/// because the renderer rounds each parameter before composing the chain.
fn constrain_run(steps: &[Step<'_>], at: i64, span: &mut i64, cost: &mut usize) {
    for (effects, start) in steps.iter().filter_map(|step| step.parent) {
        let local = TimeCode(at.saturating_sub(start));
        *cost += effects.len();
        for effect in transforms(effects) {
            let mut limit = |curve: &AutomationCurve| {
                *cost += curve.keyframes.len();
                *span = (*span).min(constant_frames(curve, local));
            };
            if let Some(enabled) = &effect.enabled_curve {
                limit(enabled);
            }
            if effect.is_enabled_at(local) {
                for curve in effect.keyframes.values() {
                    limit(curve);
                }
            }
        }
    }
}

fn constant_frames(curve: &AutomationCurve, at: TimeCode) -> i64 {
    let keys = &curve.keyframes;
    let next = keys.partition_point(|key| key.at <= at);
    let Some(end) = keys.get(next) else {
        return i64::MAX;
    };
    if let Some(start) = keys[..next].last()
        && start.interpolation != KeyframeInterpolation::Hold
        && start.value != end.value
    {
        return 1;
    }
    end.at.0.saturating_sub(at.0)
}
