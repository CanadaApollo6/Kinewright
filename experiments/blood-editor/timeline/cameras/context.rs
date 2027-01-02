use std::ops::Range;

use kinewright_core::{
    AnglesAt, AssetId, Clip, ClipId, Document, FrameRounding, MAIN_TIMELINE, MediaAsset, Rational,
    SyncGroup, SyncGroupMember, TimeCode, Track, angles_at, map_frames, map_frames_with_rounding,
    map_source_range_to_project,
};

pub(super) struct Take<'a> {
    pub here: AnglesAt,
    pub group: &'a SyncGroup,
    pub origin: i64,
}

pub(super) fn take_at(doc: &Document, at: TimeCode) -> Result<Take<'_>, String> {
    let here = angles_at(doc, at).ok_or("No synced cameras here")?;
    let group = doc
        .catalog
        .sync_groups
        .iter()
        .find(|group| group.id == here.group)
        .ok_or("Missing sync group")?;
    let first = here.angles.first().ok_or("No synced cameras here")?;
    let member = group_member(group, first.asset).ok_or("Missing sync group member")?;
    let offset = member_offset(doc, member).ok_or("Invalid sync offset")?;
    let origin = first
        .covers
        .start
        .0
        .checked_sub(offset)
        .ok_or("Invalid position")?;
    Ok(Take {
        here,
        group,
        origin,
    })
}

pub(super) fn group_member(group: &SyncGroup, asset: AssetId) -> Option<&SyncGroupMember> {
    group.members.iter().find(|member| member.asset == asset)
}

pub(crate) fn member_offset(doc: &Document, member: &SyncGroupMember) -> Option<i64> {
    if doc.timeline_id() == MAIN_TIMELINE {
        return Some(member.offset.0);
    }
    let length = TimeCode(member.offset.0.checked_abs()?);
    let mapped = map_frames(length, crate::timeline::sync_rate(doc), doc.fps).ok()?;
    mapped.0.checked_mul(member.offset.0.signum())
}

pub(super) fn member_span(
    doc: &Document,
    origin: i64,
    member: &SyncGroupMember,
    asset: &MediaAsset,
) -> Result<Range<i64>, String> {
    let offset = member_offset(doc, member).ok_or("Invalid sync offset")?;
    let start = origin.checked_add(offset).ok_or("Invalid position")?;
    let length = map_frames(asset.duration, asset.fps, doc.fps).map_err(|e| e.to_string())?;
    let end = start.checked_add(length.0).ok_or("Invalid position")?;
    Ok(start..end)
}

pub(super) fn take_span(
    doc: &Document,
    group: &SyncGroup,
    take_origin: i64,
) -> Option<Range<TimeCode>> {
    let mut start: Option<TimeCode> = None;
    let mut end: Option<TimeCode> = None;
    for track in &doc.tracks {
        for clip in &track.clips {
            if origin_matches(doc, group, clip, take_origin)
                && let Ok(range) = clip_range(doc, clip)
            {
                start = Some(start.map_or(range.start, |cur| cur.min(range.start)));
                end = Some(end.map_or(range.end, |cur| cur.max(range.end)));
            }
        }
    }
    Some(start?..end?)
}

pub(super) fn sound_range(
    doc: &Document,
    new_media: &MediaAsset,
    raw_span: Range<i64>,
) -> Result<(TimeCode, Range<TimeCode>), String> {
    if raw_span.end <= 0 {
        return Err("Outside source handles".into());
    }
    let (new_source_in, new_start) = if raw_span.start >= 0 {
        (TimeCode::ZERO, TimeCode(raw_span.start))
    } else {
        let skip = raw_span.start.checked_neg().ok_or("Invalid position")?;
        let source_in = exact_source_start_for_project(new_media, doc.fps, skip)
            .ok_or("Source frame rate cannot start at timeline frame 0")?;
        (source_in, TimeCode::ZERO)
    };
    let new_duration =
        map_source_range_to_project(new_source_in..new_media.duration, new_media.fps, doc.fps)
            .map_err(|e| e.to_string())?;
    let new_end = new_start
        .checked_add(new_duration)
        .ok_or("Invalid position")?;
    if new_end.0 != raw_span.end {
        return Err("Source frame rate cannot start at timeline frame 0".into());
    }

    Ok((new_source_in, new_start..new_end))
}

pub(super) fn clip_end(doc: &Document, clip: &Clip) -> Result<TimeCode, String> {
    let duration = doc.clip_duration(clip).map_err(|e| e.to_string())?;
    clip.timeline_start
        .checked_add(duration)
        .ok_or_else(|| "Invalid position".into())
}

pub(super) fn clip_range(doc: &Document, clip: &Clip) -> Result<Range<TimeCode>, String> {
    Ok(clip.timeline_start..clip_end(doc, clip)?)
}

pub(super) fn ranges_overlap(a: Range<TimeCode>, b: Range<TimeCode>) -> bool {
    a.start < b.end && b.start < a.end
}

pub(super) fn clip_contains(doc: &Document, clip: &Clip, at: TimeCode) -> bool {
    clip.timeline_start <= at && clip_end(doc, clip).is_ok_and(|end| at < end)
}

pub(super) fn frames_per_source_frame(doc: &Document, source: Rational) -> u64 {
    map_frames_with_rounding(TimeCode(1), source, doc.fps, FrameRounding::Ceil)
        .map_or(1, |frames| frames.0.unsigned_abs())
}

pub(super) fn clip_origin(doc: &Document, group: &SyncGroup, clip: &Clip) -> Option<(i64, u64)> {
    if !clip.content.is_media() || !clip.plays_in_real_time() {
        return None;
    }
    let member = group_member(group, clip.asset)?;
    let asset = doc.asset(clip.asset)?;
    let offset = member_offset(doc, member)?;
    let into = map_frames(clip.source_range.start, asset.fps, doc.fps).ok()?;
    let origin = clip
        .timeline_start
        .0
        .checked_sub(into.0)?
        .checked_sub(offset)?;
    let tolerance = if doc.fps == asset.fps {
        0
    } else {
        frames_per_source_frame(doc, asset.fps).saturating_add(1)
    };
    Some((origin, tolerance))
}

pub(super) fn origin_matches(doc: &Document, group: &SyncGroup, clip: &Clip, target: i64) -> bool {
    clip_origin(doc, group, clip).is_some_and(|(origin, tol)| origin.abs_diff(target) <= tol)
}

pub(super) fn track_by_id(doc: &Document, id: kinewright_core::TrackId) -> Option<&Track> {
    doc.tracks.iter().find(|track| track.id == id)
}

pub(super) fn plays_own_sound(
    doc: &Document,
    track_id: kinewright_core::TrackId,
    clip: &Clip,
) -> bool {
    doc.clip_plays_media(clip) && doc.track_audible(track_id)
}

pub(super) fn has_clip_edits(clip: &Clip) -> bool {
    !clip.enabled
        || !clip.blend_mode.is_normal()
        || !clip.effects.is_empty()
        || clip.transition_in.is_some()
        || clip.enabled_curve.is_some()
        || clip.track_matte.is_some()
        || clip.parent.is_some()
        || clip.audio_gain_tenth_db != 0
        || clip.audio_fade_in_frames != TimeCode::ZERO
        || clip.audio_fade_out_frames != TimeCode::ZERO
        || clip.audio_gain_curve.is_some()
}

pub(super) fn clip_referenced(doc: &Document, clip: ClipId) -> bool {
    doc.tracks
        .iter()
        .flat_map(|track| &track.clips)
        .any(|other| other.parent_clip() == Some(clip))
        || doc.motion_tracks.values().any(|track| {
            track.timeline == doc.timeline_id()
                && (track.source_clip == Some(clip)
                    || track.followers.iter().any(|follower| follower.clip == clip))
        })
}

pub(super) fn mapped_source_run(
    asset: &MediaAsset,
    project_fps: Rational,
    target_project: i64,
) -> Option<Range<i64>> {
    if target_project < 0 {
        return None;
    }
    let last = asset.duration.0.checked_sub(1)?;
    if asset.fps == project_fps {
        return (target_project <= last).then_some(target_project..target_project + 1);
    }
    let mut lo = 0i64;
    let mut hi = asset.duration.0;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mapped = map_frames(TimeCode(mid), asset.fps, project_fps).ok()?.0;
        if mapped < target_project {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let start = lo;
    let mut hi = asset.duration.0;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mapped = map_frames(TimeCode(mid), asset.fps, project_fps).ok()?.0;
        if mapped <= target_project {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    (start < lo).then_some(start..lo)
}

pub(super) fn exact_source_start_for_project(
    asset: &MediaAsset,
    project_fps: Rational,
    target_project: i64,
) -> Option<TimeCode> {
    let run = mapped_source_run(asset, project_fps, target_project)?;
    let ideal = map_frames(TimeCode(target_project), project_fps, asset.fps)
        .ok()?
        .0;
    let candidate = ideal.clamp(run.start, run.end - 1);
    Some(TimeCode(candidate))
}

pub(super) fn slip_source_in(
    doc: &Document,
    clip: &Clip,
    asset: &MediaAsset,
    delta: i64,
) -> Result<TimeCode, String> {
    let span = clip
        .source_range
        .end
        .0
        .checked_sub(clip.source_range.start.0)
        .ok_or("Invalid position")?;
    let expected_duration = doc.clip_duration(clip).map_err(|e| e.to_string())?;
    if asset.fps == doc.fps {
        let new_in = clip
            .source_range
            .start
            .0
            .checked_sub(delta)
            .ok_or("Invalid position")?;
        let new_out = new_in.checked_add(span).ok_or("Invalid position")?;
        if new_in < 0 || new_out > asset.duration.0 {
            return Err("Outside source handles".into());
        }
        return Ok(TimeCode(new_in));
    }
    let old_mapped = map_frames(clip.source_range.start, asset.fps, doc.fps)
        .map_err(|e| e.to_string())?
        .0;
    let target = old_mapped.checked_sub(delta).ok_or("Invalid position")?;
    if target < 0 {
        return Err("Outside source handles".into());
    }
    let Some(run) = mapped_source_run(asset, doc.fps, target) else {
        let max_mapped = map_frames(asset.duration, asset.fps, doc.fps)
            .map_err(|e| e.to_string())?
            .0;
        if target >= max_mapped {
            return Err("Outside source handles".into());
        }
        return Err("Camera frame rate cannot represent this nudge".into());
    };
    let max_in = asset
        .duration
        .0
        .checked_sub(span)
        .ok_or("Outside source handles")?;
    let lo = run.start;
    let hi = run.end.saturating_sub(1);
    if lo > max_in {
        return Err("Outside source handles".into());
    }
    let hi = hi.min(max_in);
    let ideal = map_frames(TimeCode(target), doc.fps, asset.fps)
        .map_err(|e| e.to_string())?
        .0
        .clamp(lo, hi);
    let fits = |candidate: i64| {
        map_source_range_to_project(
            TimeCode(candidate)..TimeCode(candidate + span),
            asset.fps,
            doc.fps,
        )
        .is_ok_and(|duration| duration == expected_duration)
    };
    if fits(ideal) {
        return Ok(TimeCode(ideal));
    }
    for offset in 1..=(ideal - lo).max(hi - ideal) {
        if let Some(after) = ideal.checked_add(offset)
            && after <= hi
            && fits(after)
        {
            return Ok(TimeCode(after));
        }
        if let Some(before) = ideal.checked_sub(offset)
            && before >= lo
            && fits(before)
        {
            return Ok(TimeCode(before));
        }
    }
    Err("Camera frame rate cannot represent this nudge".into())
}

pub(super) fn sound_clip_is_whole(clip: &Clip, asset: &MediaAsset) -> bool {
    clip.source_range.end == asset.duration
        && (clip.source_range.start == TimeCode::ZERO || clip.timeline_start == TimeCode::ZERO)
}
