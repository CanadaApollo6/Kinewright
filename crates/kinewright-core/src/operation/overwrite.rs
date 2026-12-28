//! One timeline drop. All destinations are read from the original timeline,
//! and project automation is clamped only after the whole selection has landed.
use super::{
    ClipId, Document, LinkId, OpError, TimeCode, Timeline, TitleEnds, TrackId, delete_clips,
    find_clip, move_clip, split_clip_beside,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct ClipMove {
    pub clip: ClipId,
    pub to_track: TrackId,
    pub to: TimeCode,
}

/// What to clear from each clip, in time order.
pub(crate) type Covered = BTreeMap<ClipId, Vec<Range<TimeCode>>>;

/// Ranges to clear, in time order. Merge touching destinations so an internal
/// boundary need not be representable in the source being overwritten.
pub(crate) fn coverage(timeline: Timeline<'_>, moves: &[ClipMove]) -> Result<Covered, OpError> {
    if moves.is_empty() {
        return Err(OpError::TooFewLinkedClips { minimum: 1 });
    }
    let clips: BTreeMap<_, _> = timeline
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .map(|clip| (clip.id, clip))
        .collect();
    let mut moving = HashSet::new();
    let mut targets = BTreeMap::<TrackId, Vec<Range<TimeCode>>>::new();
    for movement in moves {
        let ClipMove { clip, to_track, to } = *movement;
        if !moving.insert(clip) {
            return Err(OpError::DuplicateClipSelection(clip));
        }
        if to < TimeCode::ZERO {
            return Err(OpError::NegativeTimelinePosition(to));
        }
        let duration =
            timeline.clip_duration(clips.get(&clip).ok_or(OpError::MissingClip(clip))?)?;
        let end = to.checked_add(duration).ok_or(OpError::TimeOverflow)?;
        targets.entry(to_track).or_default().push(to..end);
    }
    covered_by(timeline, &moving, targets)
}

/// The parts of the clips not in `landing` that `targets` cover.
pub(crate) fn covered_by(
    timeline: Timeline<'_>,
    landing: &HashSet<ClipId>,
    mut targets: BTreeMap<TrackId, Vec<Range<TimeCode>>>,
) -> Result<Covered, OpError> {
    let mut covered = BTreeMap::new();
    for track in timeline.tracks {
        let Some(ranges) = targets.get_mut(&track.id) else {
            continue;
        };
        ranges.sort_unstable_by_key(|range| range.start);
        ranges.dedup_by(|next, previous| {
            if next.start > previous.end {
                return false;
            }
            previous.end = previous.end.max(next.end);
            true
        });
        for clip in &track.clips {
            if landing.contains(&clip.id) {
                continue;
            }
            let end = clip
                .timeline_start
                .checked_add(timeline.clip_duration(clip)?)
                .ok_or(OpError::TimeOverflow)?;
            let first = ranges.partition_point(|range| range.end <= clip.timeline_start);
            let last = ranges.partition_point(|range| range.start < end);
            if first < last {
                covered.insert(clip.id, ranges[first..last].to_vec());
            }
        }
    }
    Ok(covered)
}

// Only pieces of the same link cut at the same boundaries stay paired.
// A whole audio clip therefore never acquires two separate picture partners.
type Survivors = BTreeMap<(LinkId, Option<TimeCode>, Option<TimeCode>), Vec<ClipId>>;

pub(super) fn apply(
    doc: &mut Document,
    moves: &[ClipMove],
    cuts: &mut super::CompoundCuts,
) -> Result<(), OpError> {
    let covered = coverage(doc.timeline(), moves)?;
    clear(doc, covered, &[], &HashSet::new(), cuts)?;
    for movement in moves {
        move_clip(doc, movement.clip, movement.to_track, movement.to)?;
    }
    Ok(())
}

/// Cut the covered parts out, keeping matching pieces of a link together, and
/// take the clips in `whole` away with them. The ones in `pasted` are already
/// on the tracks.
pub(super) fn clear(
    doc: &mut Document,
    covered: Covered,
    whole: &[ClipId],
    pasted: &HashSet<ClipId>,
    cuts: &mut super::CompoundCuts,
) -> Result<(), OpError> {
    let mut survivors = Survivors::new();
    let mut removed: HashSet<_> = whole.iter().copied().collect();
    for (id, ranges) in covered {
        let original = doc.clip(id).ok_or(OpError::MissingClip(id))?;
        original.require_frame_edit()?;
        let start = original.timeline_start;
        let mut end = doc.clip_end(original)?;
        let link = original.link;
        let mut keep = |piece, left: Option<TimeCode>, right: Option<TimeCode>| {
            if let Some(link) = link {
                survivors
                    .entry((link, left, right))
                    .or_default()
                    .push(piece);
            }
        };
        let mut next = None;
        // The original id stays on the prefix. Defer deletion until after
        // every split so a fresh piece never reuses a removed clip's id.
        for range in ranges.iter().rev() {
            if range.end < end {
                let right = split_clip_beside(doc, id, range.end, pasted, TitleEnds::Restart)?;
                cuts.split(id, right);
                keep(right, Some(range.end), next);
            }
            if range.start <= start {
                removed.insert(id);
                break;
            }
            let discarded = split_clip_beside(doc, id, range.start, pasted, TitleEnds::Restart)?;
            cuts.split(id, discarded);
            removed.insert(discarded);
            end = range.start;
            next = Some(end);
        }
        if !removed.contains(&id) {
            keep(id, None, next);
            let (track, index) = find_clip(doc, id)?;
            if let Some(transition) = &mut doc.tracks[track].clips[index].transition_in {
                transition.duration = transition
                    .duration
                    .min(end.checked_sub(start).ok_or(OpError::TimeOverflow)?);
            }
        }
    }
    cuts.remove(&removed);
    delete_clips(doc, &removed, pasted);
    for group in survivors.values() {
        let link = if group.len() > 1 {
            Some(doc.next_link_id()?)
        } else {
            None
        };
        for id in group {
            let (track, index) = find_clip(doc, *id)?;
            doc.tracks[track].clips[index].link = link;
        }
    }
    Ok(())
}
