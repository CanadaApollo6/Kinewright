use std::{collections::BTreeSet, ops::Range};

use crate::{
    AssetId, COMPOSITE_DEPTH_MAX, ClipContent, Document, ExportSettings, FrameRounding, MediaError,
    OpError, TimeCode, TimeMappingError, Timeline, TrackKind, clip_time_map,
    map_frames_with_rounding,
};

impl ExportSettings {
    /// Visual sources sampled by the output grid in a half-open project interval.
    /// The first output frame maps to the start of the interval.
    ///
    /// # Errors
    /// Refuses invalid clip timing, missing shots and cancelled exports.
    pub fn delivery_visual_assets(
        &self,
        document: &Document,
        range: Range<TimeCode>,
    ) -> Result<BTreeSet<AssetId>, MediaError> {
        let mut assets = BTreeSet::new();
        collect(document.timeline(), range, self, &mut assets, 0)?;
        Ok(assets)
    }
}

fn invalid(error: impl Into<OpError>) -> MediaError {
    MediaError::InvalidDocument(Box::new(error.into()))
}

fn collect(
    timeline: Timeline<'_>,
    range: Range<TimeCode>,
    settings: &ExportSettings,
    assets: &mut BTreeSet<AssetId>,
    depth: usize,
) -> Result<(), MediaError> {
    if settings.cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    if depth > COMPOSITE_DEPTH_MAX {
        return Err(invalid(OpError::CompositeTooDeep {
            limit: COMPOSITE_DEPTH_MAX,
        }));
    }
    let overflow = || invalid(TimeMappingError::Overflow);
    // A composite receives one already-sampled frame in its own time base.
    let output_rate = if depth == 0 {
        settings.fps
    } else {
        timeline.fps
    };
    for track in timeline
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
    {
        for clip in &track.clips {
            if settings.cancellation.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            if clip.timeline_start >= range.end || (!clip.enabled && clip.enabled_curve.is_none()) {
                continue;
            }
            let duration = timeline.clip_duration(clip).map_err(invalid)?;
            let start = range.start.0.saturating_sub(clip.timeline_start.0).max(0);
            let end = range
                .end
                .0
                .saturating_sub(clip.timeline_start.0)
                .min(duration.0);
            // The renderer rounds output -> project down. Its inverse on
            // half-open interval boundaries rounds up, even for a one-frame run.
            let output_at = |local: TimeCode| {
                let offset = clip
                    .timeline_start
                    .checked_add(local)
                    .and_then(|at| at.checked_sub(range.start))
                    .ok_or_else(overflow)?;
                map_frames_with_rounding(offset, timeline.fps, output_rate, FrameRounding::Ceil)
                    .map_err(invalid)
            };
            for (left, right) in clip.enabled_runs(TimeCode(start), TimeCode(end)) {
                let frames = output_at(left)?.0..output_at(right)?.0;
                if frames.is_empty() {
                    continue;
                }
                match clip.content {
                    ClipContent::Media | ClipContent::Freeze(_) => {
                        assets.insert(clip.asset);
                        break;
                    }
                    ClipContent::Composite(id) => {
                        let shot = timeline
                            .project
                            .composite_timeline(id)
                            .ok_or_else(|| invalid(OpError::MissingComposite(id)))?;
                        let map = clip_time_map(shot.fps, clip).map_err(invalid)?;
                        for index in frames {
                            let offset = map_frames_with_rounding(
                                TimeCode(index),
                                output_rate,
                                timeline.fps,
                                FrameRounding::Floor,
                            )
                            .map_err(invalid)?;
                            let local = range
                                .start
                                .checked_add(offset)
                                .and_then(|at| at.checked_sub(clip.timeline_start))
                                .ok_or_else(overflow)?;
                            let at = map
                                .moment(&clip.source_range, local, timeline.fps)
                                .map_err(invalid)?
                                .frame;
                            collect(
                                shot,
                                at..at.checked_add(TimeCode(1)).ok_or_else(overflow)?,
                                settings,
                                assets,
                                depth + 1,
                            )?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}
