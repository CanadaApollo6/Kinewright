//! What an edit that moves the ends of a clip does to a title's moves.
//!
//! A cut hides a part of a title's entrance or exit, and both halves go on
//! showing what they showed. An edit that moves an end of a clip is no cut: the
//! entrance then starts with the clip again, or the exit ends with it. Every
//! operation that moves an end comes through here. Splitting a clip, breaking
//! up a composite shot and changing a clip's place do not.
use super::{
    ClipContent, ClipId, Document, OpError, TimeCode, TrackId, clear_track_range, find_clip,
    split_clip,
};
use std::ops::Range;

/// Say that an edit moved the start or the end of a clip.
pub(super) fn moved(
    doc: &mut Document,
    clip_id: ClipId,
    start: bool,
    end: bool,
) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, clip_id)?;
    let duration = doc.clip_duration(&doc.tracks[track].clips[index])?;
    if let ClipContent::Title(title) = &mut doc.tracks[track].clips[index].content {
        title.renew_moves(start, end, duration);
    }
    Ok(())
}

/// Split a clip to put something between its halves.
pub(super) fn part(doc: &mut Document, clip_id: ClipId, at: TimeCode) -> Result<(), OpError> {
    let right = doc.next_clip_id()?;
    split_clip(doc, clip_id, at)?;
    moved(doc, clip_id, false, true)?;
    moved(doc, right, true, false)
}

/// Clear a range of a track to put something else there.
pub(super) fn overwrite(
    doc: &mut Document,
    track_id: TrackId,
    range: Range<TimeCode>,
) -> Result<(), OpError> {
    let around = |doc: &Document, found: &dyn Fn(TimeCode, TimeCode) -> bool| {
        let track = doc.tracks.iter().find(|track| track.id == track_id)?;
        let clip = (track.clips.iter())
            .find(|clip| (doc.clip_end(clip)).is_ok_and(|end| found(clip.timeline_start, end)))?;
        Some(clip.id)
    };
    let cut = [range.start, range.end]
        .map(|at| around(doc, &|start, end| start < at && at < end).is_some());
    clear_track_range(doc, track_id, range.clone())?;
    if cut[0]
        && let Some(left) = around(doc, &|_, end| end == range.start)
    {
        moved(doc, left, false, true)?;
    }
    if cut[1]
        && let Some(right) = around(doc, &|start, _| start == range.end)
    {
        moved(doc, right, true, false)?;
    }
    Ok(())
}
