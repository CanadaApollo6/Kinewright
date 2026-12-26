//! MO4: edits to a clip whose speed follows a curve.
use super::{ClipId, Document, OpError, TimeCode, find_clip, survive_clip_edit};
use crate::{
    AssetId, Clip, ClipContent, ClipSource, FrameSampling, MILLI_FRAMES, MediaKind, Rational,
    TimeRemap, Timeline, TrackKind, time_remap::refused,
};

/// Give a clip a speed curve, replacing its constant speed or earlier curve.
pub(super) fn set(doc: &mut Document, clip_id: ClipId, remap: &TimeRemap) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, clip_id)?;
    let clip = &mut doc.tracks[track].clips[index];
    if clip.content.is_span() {
        return Err(OpError::SpeedOnNonMediaClip(clip_id));
    }
    clip.time_remap = Some(Box::new(remap.clone()));
    survive_clip_edit(doc, track, index, TimeCode::ZERO)
}

/// Move the ends of a clip that has a speed curve. Both are in frames from its
/// present start, so a negative `start` shows more before it.
pub(super) fn trim(
    doc: &mut Document,
    clip_id: ClipId,
    start: TimeCode,
    end: TimeCode,
) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, clip_id)?;
    let clip = &mut doc.tracks[track].clips[index];
    if clip.time_remap.is_none() {
        return Err(refused(clip, "it has no speed curve; use trim_clip"));
    }
    let duration = end.checked_sub(start).ok_or(OpError::TimeOverflow)?;
    if duration <= TimeCode::ZERO {
        return Err(refused(clip, "a trim must leave at least one frame"));
    }
    let placed = clip
        .timeline_start
        .checked_add(start)
        .ok_or(OpError::TimeOverflow)?;
    if placed < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(placed));
    }
    clip.timeline_start = placed;
    set_length(clip, duration);
    survive_clip_edit(doc, track, index, start)
}

/// Set how long a clip with a speed curve lasts. Others last as long as their
/// source range says, so this does nothing to them.
pub(super) fn set_length(clip: &mut Clip, duration: TimeCode) {
    if let Some(remap) = &mut clip.time_remap {
        remap.duration = duration;
    }
}

/// Play a clip with a speed curve from another place in its source.
pub(super) fn slip(clip: &mut Clip, new_source_in: TimeCode) -> Result<(), OpError> {
    let Some(remap) = &mut clip.time_remap else {
        return Ok(());
    };
    let moved = new_source_in
        .0
        .checked_sub(clip.source_range.start.0)
        .and_then(|frames| frames.checked_mul(MILLI_FRAMES))
        .ok_or(OpError::TimeOverflow)?;
    for key in &mut remap.curve.keyframes {
        key.value = key.value.checked_add(moved).ok_or(OpError::TimeOverflow)?;
    }
    Ok(())
}

/// Move a clip's curve by `delta_local`, as its other video curves move.
pub(super) fn rebase(clip: &mut Clip, delta_local: TimeCode) {
    if let Some(remap) = &mut clip.time_remap {
        **remap = remap.trimmed(delta_local, remap.duration);
    }
}

/// Bring `source_range` up to date after an edit to the curve.
pub(super) fn refresh_source(
    doc: &mut Document,
    track: usize,
    index: usize,
) -> Result<(), OpError> {
    if let Some(range) = clip_range(doc.timeline(), &doc.tracks[track].clips[index])? {
        doc.tracks[track].clips[index].source_range = range;
    }
    Ok(())
}

/// Bring the ranges of every clip of `asset` up to date with a new length of
/// it, in shots too: a curve may end one frame past the old one.
pub(super) fn refresh_sources_of(doc: &mut Document, asset: AssetId) -> Result<(), OpError> {
    let media = doc.asset(asset).ok_or(OpError::MissingAsset(asset))?;
    let source = ClipSource {
        fps: media.fps,
        end: Some(media.duration),
    };
    let main = std::iter::once((doc.fps, &mut doc.tracks));
    let shots = doc
        .composites
        .iter_mut()
        .map(|shot| (shot.fps, &mut shot.tracks));
    for (fps, tracks) in main.chain(shots) {
        for clip in tracks.iter_mut().flat_map(|track| &mut track.clips) {
            if clip.asset == asset
                && clip.content.is_media()
                && let Some(remap) = &clip.time_remap
            {
                clip.source_range = source_range(clip, remap, source, fps)?;
            }
        }
    }
    Ok(())
}

fn clip_range(
    timeline: Timeline<'_>,
    clip: &Clip,
) -> Result<Option<std::ops::Range<TimeCode>>, OpError> {
    let Some(remap) = &clip.time_remap else {
        return Ok(None);
    };
    let Some(source) = timeline.project.clip_source(clip)? else {
        return Err(OpError::SpeedOnNonMediaClip(clip.id));
    };
    source_range(clip, remap, source, timeline.fps).map(Some)
}

fn source_range(
    clip: &Clip,
    remap: &TimeRemap,
    source: ClipSource,
    fps: Rational,
) -> Result<std::ops::Range<TimeCode>, OpError> {
    let shown = remap
        .source_range(source.end)
        .map_err(|reason| refused(clip, reason))?;
    // Several source cuts can map to the same timeline frame. Only the
    // original cut records which unplayed frames belong to a straight line.
    if shown.start == clip.source_range.start
        && shown.end < clip.source_range.end
        && clip.has_constant_clock(source.fps, fps)
    {
        return Ok(clip.source_range.clone());
    }
    Ok(shown)
}

/// Whether a clip plays a recording, and not a still, a shot or a title.
fn is_recording(document: &Document, clip: &Clip) -> bool {
    clip.content == ClipContent::Media
        && (document.asset(clip.asset)).is_some_and(|asset| asset.kind != MediaKind::Image)
}

/// Check the curve and the source range it uses.
pub(super) fn validate(
    timeline: Timeline<'_>,
    clip: &Clip,
    kind: TrackKind,
) -> Result<(), OpError> {
    let Some(shown) = clip_range(timeline, clip)? else {
        return Ok(());
    };
    if shown != clip.source_range {
        return Err(refused(
            clip,
            "its source range is not the frames its speed curve shows",
        ));
    }
    let blends = (clip.time_remap.as_ref()).is_some_and(|it| it.sampling == FrameSampling::Blend);
    if blends && !(kind == TrackKind::Video && is_recording(timeline.project, clip)) {
        return Err(refused(clip, "only a recording's picture can blend frames"));
    }
    Ok(())
}
