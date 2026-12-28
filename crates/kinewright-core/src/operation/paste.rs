//! Whole clips landing in one edit.
use super::{
    ClipId, Document, LinkId, OpError, TimeCode, Timeline, TitleEnds, TrackId, find_clip,
    overwrite::{Covered, clear, covered_by},
    ripple_insert_for_tracks, split_clip_beside, validate_clip_selection,
};
use crate::{Clip, ThreePointMode, parenting::Heirs};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
};

/// A whole clip and the track it goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct PastedClip {
    pub track: TrackId,
    pub clip: Clip,
}

/// What pasting over `timeline` replaces, once the clips in `removed` are gone.
pub(crate) fn coverage(
    timeline: Timeline<'_>,
    pasted: &[PastedClip],
    removed: &[ClipId],
) -> Result<Covered, OpError> {
    let mut targets = BTreeMap::<TrackId, Vec<Range<TimeCode>>>::new();
    for PastedClip { track, clip } in pasted {
        // A sample selection cannot authorize clearing its entire picture
        // frame. Let ordinary track validation reject actual collisions.
        if clip.sample_audio().is_some() {
            continue;
        }
        targets
            .entry(*track)
            .or_default()
            .push(span(timeline, clip)?);
    }
    let mut spared = ids(pasted);
    spared.extend(removed);
    covered_by(timeline, &spared, targets)
}

fn ids(pasted: &[PastedClip]) -> HashSet<ClipId> {
    pasted.iter().map(|pasted| pasted.clip.id).collect()
}

fn span(timeline: Timeline<'_>, clip: &Clip) -> Result<Range<TimeCode>, OpError> {
    if clip.timeline_start < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(clip.timeline_start));
    }
    let end = clip
        .timeline_start
        .checked_add(timeline.clip_duration(clip)?)
        .ok_or(OpError::TimeOverflow)?;
    Ok(clip.timeline_start..end)
}

pub(super) fn apply(
    doc: &mut Document,
    mode: ThreePointMode,
    pasted: &[PastedClip],
    remove: &[ClipId],
    cuts: &mut super::CompoundCuts,
) -> Result<(), OpError> {
    if pasted.is_empty() {
        return Err(OpError::TooFewLinkedClips { minimum: 1 });
    }
    let mut used: HashSet<_> = doc.every_clip().map(|clip| clip.id).collect();
    for PastedClip { clip, .. } in pasted {
        if !used.insert(clip.id) {
            return Err(OpError::DuplicateClip(clip.id));
        }
    }
    validate_clip_selection(doc, remove, 0)?;
    // The new clips are in place before anything is cut, and the removed ones
    // stay until all cuts are made, so a piece cut from another clip can never
    // take one of their ids.
    place(doc, pasted)?;
    let new = ids(pasted);
    match mode {
        ThreePointMode::Overwrite => {
            let covered = coverage(doc.timeline(), pasted, remove)?;
            clear(doc, covered, remove, &new, cuts)
        }
        ThreePointMode::Insert => {
            let (at, duration) = extent(doc.timeline(), pasted)?;
            let gone: HashSet<_> = remove.iter().copied().collect();
            let spared: HashSet<_> = new.union(&gone).copied().collect();
            let mut tracks: Vec<_> = pasted.iter().map(|pasted| pasted.track).collect();
            tracks.sort_unstable();
            tracks.dedup();
            cut_at(doc, &tracks, &spared, &new, at, cuts)?;
            let heirs = Heirs::of(doc, &gone, &new);
            for track in &mut doc.tracks {
                track.clips.retain(|clip| !spared.contains(&clip.id));
            }
            let mut pasted = pasted.to_vec();
            heirs.take_over(doc.tracks.iter_mut().flat_map(|track| &mut track.clips));
            heirs.take_over(pasted.iter_mut().map(|pasted| &mut pasted.clip));
            ripple_insert_for_tracks(doc, &tracks, at, duration, |doc| place(doc, &pasted))
        }
    }
}

/// Where the first clip starts, and how long all of them last together.
pub(crate) fn extent(
    timeline: Timeline<'_>,
    pasted: &[PastedClip],
) -> Result<(TimeCode, TimeCode), OpError> {
    let mut start = TimeCode(i64::MAX);
    let mut end = TimeCode::ZERO;
    for PastedClip { clip, .. } in pasted {
        let span = span(timeline, clip)?;
        start = start.min(span.start);
        end = end.max(span.end);
    }
    let duration = end.checked_sub(start).ok_or(OpError::TimeOverflow)?;
    Ok((start, duration))
}

fn place(doc: &mut Document, pasted: &[PastedClip]) -> Result<(), OpError> {
    for PastedClip { track, clip } in pasted {
        doc.tracks
            .iter_mut()
            .find(|candidate| candidate.id == *track)
            .ok_or(OpError::MissingTrack(*track))?
            .clips
            .push(clip.clone());
    }
    for track in &mut doc.tracks {
        track.clips.sort_by_key(Clip::placement_key);
    }
    Ok(())
}

/// Cut what plays across `at` on every track an insert moves. Pieces after the
/// cut that were linked stay linked to each other, apart from those before it.
fn cut_at(
    doc: &mut Document,
    tracks: &[TrackId],
    spared: &HashSet<ClipId>,
    pasted: &HashSet<ClipId>,
    at: TimeCode,
    cuts: &mut super::CompoundCuts,
) -> Result<(), OpError> {
    let mut straddling = Vec::new();
    for track in &doc.tracks {
        if !track.sync_lock && !tracks.contains(&track.id) {
            continue;
        }
        for clip in &track.clips {
            if clip.timeline_start < at && at < doc.clip_end(clip)? && !spared.contains(&clip.id) {
                straddling.push((clip.id, clip.link));
            }
        }
    }
    let mut pieces = BTreeMap::<LinkId, Vec<ClipId>>::new();
    for (clip, link) in straddling {
        let piece = split_clip_beside(doc, clip, at, pasted, TitleEnds::Restart)?;
        cuts.split(clip, piece);
        if let Some(link) = link {
            pieces.entry(link).or_default().push(piece);
        }
    }
    for group in pieces.values() {
        let link = (group.len() > 1).then(|| doc.next_link_id()).transpose()?;
        for piece in group {
            let (track, clip) = find_clip(doc, *piece)?;
            doc.tracks[track].clips[clip].link = link;
        }
    }
    Ok(())
}
