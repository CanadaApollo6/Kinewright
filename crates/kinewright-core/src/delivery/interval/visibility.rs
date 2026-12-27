//! Resolve the same layer chains as the renderer's `timeline_matte::shaped_layers`.
//! A chain stays fixed between enable changes, cuts and the end of a Push.

use std::collections::{BTreeMap, BTreeSet};

use super::{Span, check_cancelled, invalid, overflow};
use crate::{
    Clip, ClipContent, ExportSettings, MediaError, OpError, TRACK_MATTE_DEPTH_MAX, TimeCode,
    Timeline, TrackId, TrackKind, TransitionShading, transition_descriptor,
};

fn push_end(clip: &Clip) -> Option<TimeCode> {
    let transition = clip.transition_in.as_ref()?;
    let descriptor = transition_descriptor(&transition.name)?;
    if transition.duration.0 > 1 && matches!(descriptor.shading, TransitionShading::Push { .. }) {
        clip.timeline_start
            .checked_add(TimeCode(transition.duration.0 - 1))
    } else {
        None
    }
}

fn shaped(
    active: &BTreeMap<TrackId, &Clip>,
    track: TrackId,
    at: TimeCode,
    depth: usize,
    visited: &mut BTreeSet<TrackId>,
) -> Result<bool, MediaError> {
    let Some(clip) = active.get(&track) else {
        return Ok(false);
    };
    // A matte is rendered in isolation. An adjustment has no picture
    // there, and its own matte is discarded with it.
    if depth > 0 && matches!(clip.content, ClipContent::Adjustment) {
        return Ok(false);
    }
    if let Some(matte) = clip.track_matte {
        if depth >= TRACK_MATTE_DEPTH_MAX {
            return Err(invalid(OpError::InvalidTrackMatte {
                clip: clip.id,
                reason: "too many mattes in a row",
            }));
        }
        let source = shaped(active, matte.track, at, depth + 1, visited)?;
        if !source && !matte.invert && push_end(clip).is_none_or(|end| at >= end) {
            return Ok(false);
        }
    }
    visited.insert(track);
    Ok(true)
}

pub(super) fn visits<'a>(
    timeline: Timeline<'a>,
    range: &Span,
    settings: &ExportSettings,
    sampled: &dyn Fn(&Span) -> Result<bool, MediaError>,
) -> Result<impl Iterator<Item = (&'a Clip, Vec<Span>)>, MediaError> {
    let mut changes = BTreeMap::<TimeCode, Vec<_>>::new();
    for track in timeline
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
    {
        for clip in &track.clips {
            check_cancelled(settings)?;
            if clip.timeline_start >= range.end {
                break;
            }
            if !clip.enabled && clip.enabled_curve.is_none() {
                continue;
            }
            let duration = timeline.clip_duration(clip).map_err(invalid)?;
            let start = range.start.0.saturating_sub(clip.timeline_start.0).max(0);
            let end = range
                .end
                .0
                .saturating_sub(clip.timeline_start.0)
                .min(duration.0);
            let at = |local| clip.timeline_start.checked_add(local).ok_or_else(overflow);
            for (left, right) in clip.enabled_runs(TimeCode(start), TimeCode(end)) {
                check_cancelled(settings)?;
                let span = at(left)?..at(right)?;
                changes
                    .entry(span.start)
                    .or_default()
                    .push((track.id, Some(clip)));
                changes.entry(span.end).or_default().push((track.id, None));
                if let Some(end) = push_end(clip).filter(|end| span.contains(end)) {
                    changes.entry(end).or_default();
                }
            }
        }
    }

    let mut visits = BTreeMap::new();
    let mut active = BTreeMap::new();
    let mut changes = changes.into_iter().peekable();
    while let Some((start, updates)) = changes.next() {
        check_cancelled(settings)?;
        let Some(&(end, _)) = changes.peek() else {
            break;
        };
        for (id, update) in updates {
            if let Some(clip) = update {
                active.insert(id, clip);
            } else {
                active.remove(&id);
            }
        }
        if active.is_empty() || !sampled(&(start..end))? {
            continue;
        }
        let used: BTreeSet<_> = active
            .values()
            .filter_map(|clip| clip.matte_track())
            .collect();
        let mut visited = BTreeSet::new();
        for &id in active.keys() {
            if !used.contains(&id) {
                shaped(&active, id, start, 0, &mut visited)?;
            }
        }
        for id in visited {
            let clip = active[&id];
            let (_, runs) = visits
                .entry(clip.id)
                .or_insert_with(|| (clip, Vec::<Span>::new()));
            if let Some(previous) = runs.last_mut().filter(|run| run.end == start) {
                previous.end = end;
            } else {
                runs.push(start..end);
            }
        }
    }
    Ok(visits.into_values())
}
