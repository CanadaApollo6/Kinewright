use super::{
    ClipId, Document, Operation, ThreePointMode, TimeCode, Timeline, TrackId,
    derive_three_point_ranges, overwrite, paste,
};
use std::collections::HashSet;

impl Operation {
    /// Existing clips cut, resized or shifted by a slide, overwrite or ripple
    /// without being named as inputs. Replay uses the addressed shot's clock.
    /// The ordinary apply path still validates each placement.
    #[must_use]
    pub fn indirect_span_edits(&self, doc: &Document) -> Vec<ClipId> {
        let target = self.timeline(doc.timeline_id());
        let Some(timeline) = doc.timelines().find(|timeline| timeline.id == target) else {
            return vec![];
        };
        match self.edit() {
            Self::SlideClip { clip, .. } => timeline
                .tracks
                .iter()
                .flat_map(|track| track.clips.windows(3))
                .find(|window| window[1].id == *clip)
                .map(|w| vec![w[0].id, w[2].id])
                .unwrap_or_default(),
            Self::OverwriteMove { moves } => covered(overwrite::coverage(timeline, moves)),
            Self::PasteClips {
                mode: ThreePointMode::Overwrite,
                clips,
                remove,
            } => covered(paste::coverage(timeline, clips, remove)),
            Self::PasteClips {
                mode: ThreePointMode::Insert,
                clips,
                ..
            } => {
                let Ok((at, _)) = paste::extent(timeline, clips) else {
                    return vec![];
                };
                ripple(
                    timeline,
                    &clips.iter().map(|clip| clip.track).collect(),
                    at,
                    true,
                )
            }
            Self::RippleInsertGap { track, at, .. } => {
                ripple(timeline, &HashSet::from([*track]), *at, false)
            }
            Self::RippleDeleteClip { clip } => {
                for track in timeline.tracks {
                    if let Some(removed) = track.clips.iter().find(|c| c.id == *clip)
                        && let Ok(duration) = timeline.clip_duration(removed)
                        && let Some(end) = removed.timeline_start.checked_add(duration)
                    {
                        return ripple(timeline, &HashSet::from([track.id]), end, false);
                    }
                }
                vec![]
            }
            edit @ Self::ThreePointEdit { track, .. } => {
                three_point(timeline, edit, HashSet::from([*track]))
            }
            edit @ Self::PatchedThreePointEdit {
                video_track,
                audio_track,
                ..
            } => three_point(
                timeline,
                edit,
                video_track.iter().chain(audio_track).copied().collect(),
            ),
            _ => vec![],
        }
    }
}

fn covered(result: Result<overwrite::Covered, super::OpError>) -> Vec<ClipId> {
    result.unwrap_or_default().into_keys().collect()
}

fn ripple(
    timeline: Timeline<'_>,
    targets: &HashSet<TrackId>,
    at: TimeCode,
    split: bool,
) -> Vec<ClipId> {
    let mut ids = Vec::new();
    for track in timeline.tracks {
        if !track.sync_lock && !targets.contains(&track.id) {
            continue;
        }
        for clip in &track.clips {
            if clip.timeline_start >= at
                || (split
                    && timeline
                        .clip_duration(clip)
                        .ok()
                        .and_then(|duration| clip.timeline_start.checked_add(duration))
                        .is_some_and(|end| end > at))
            {
                ids.push(clip.id);
            }
        }
    }
    ids
}

fn three_point(timeline: Timeline<'_>, edit: &Operation, tracks: HashSet<TrackId>) -> Vec<ClipId> {
    let (Operation::ThreePointEdit {
        asset,
        source_in,
        source_out,
        timeline_in,
        timeline_out,
        mode,
        ..
    }
    | Operation::PatchedThreePointEdit {
        asset,
        source_in,
        source_out,
        timeline_in,
        timeline_out,
        mode,
        ..
    }) = edit
    else {
        return vec![];
    };
    let Some(media) = timeline.project.asset(*asset) else {
        return vec![];
    };
    let Ok((_, span)) = derive_three_point_ranges(
        timeline.fps,
        media,
        *source_in,
        *source_out,
        *timeline_in,
        *timeline_out,
    ) else {
        return vec![];
    };
    match mode {
        ThreePointMode::Insert => ripple(timeline, &tracks, span.start, true),
        ThreePointMode::Overwrite => {
            let targets = tracks
                .into_iter()
                .map(|id| (id, vec![span.clone()]))
                .collect();
            covered(overwrite::covered_by(timeline, &HashSet::new(), targets))
        }
    }
}
