use std::{collections::BTreeSet, ops::Range};

use crate::{
    AssetId, COMPOSITE_DEPTH_MAX, ClipContent, Document, ExportSettings, FrameRounding, MediaError,
    OpError, TimeCode, TimeMappingError, Timeline, clip_time_map, map_frames_with_rounding,
};

mod visibility;

#[cfg(test)]
mod tests;

type Span = Range<TimeCode>;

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
        // The renderer rounds output -> project down. Its inverse on
        // half-open interval boundaries rounds up, even for a one-frame run.
        let output_at = |at: TimeCode| {
            let offset = at.checked_sub(range.start).ok_or_else(overflow)?;
            map_frames_with_rounding(offset, document.fps, self.fps, FrameRounding::Ceil)
                .map_err(invalid)
        };
        let sampled = |run: &Span| Ok(output_at(run.start)? < output_at(run.end)?);
        collect(document.timeline(), &range, self, &mut assets, 0, &sampled)?;
        Ok(assets)
    }
}

fn invalid(error: impl Into<OpError>) -> MediaError {
    MediaError::InvalidDocument(Box::new(error.into()))
}

fn overflow() -> MediaError {
    invalid(TimeMappingError::Overflow)
}

fn check_cancelled(settings: &ExportSettings) -> Result<(), MediaError> {
    if settings.cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    Ok(())
}

fn collect(
    timeline: Timeline<'_>,
    range: &Span,
    settings: &ExportSettings,
    assets: &mut BTreeSet<AssetId>,
    depth: usize,
    sampled: &dyn Fn(&Span) -> Result<bool, MediaError>,
) -> Result<(), MediaError> {
    check_cancelled(settings)?;
    if depth > COMPOSITE_DEPTH_MAX {
        return Err(invalid(OpError::CompositeTooDeep {
            limit: COMPOSITE_DEPTH_MAX,
        }));
    }
    for (clip, runs) in visibility::visits(timeline, range, settings, sampled)? {
        check_cancelled(settings)?;
        match clip.content {
            ClipContent::Media | ClipContent::Freeze(_) => {
                assets.insert(clip.asset);
            }
            ClipContent::Composite(id) => {
                let shot = timeline
                    .project
                    .composite_timeline(id)
                    .ok_or_else(|| invalid(OpError::MissingComposite(id)))?;
                let map = clip_time_map(shot.fps, clip).map_err(invalid)?;
                // Invert the shot clock one level at a time. A speed ramp may
                // visit the same source interval several times or skip it.
                let shown = |wanted: &Span| {
                    #[cfg(test)]
                    tests::clock_probe(settings);
                    let at = |local| clip.timeline_start.checked_add(local).ok_or_else(overflow);
                    for local in map
                        .showing(&clip.source_range, wanted, timeline.fps)
                        .map_err(invalid)?
                    {
                        check_cancelled(settings)?;
                        if local.is_empty() {
                            continue;
                        }
                        let start = at(local.start)?;
                        let end = at(local.end)?;
                        let first = runs.partition_point(|run| run.end <= start);
                        for run in &runs[first..] {
                            if run.start >= end {
                                break;
                            }
                            if sampled(&(start.max(run.start)..end.min(run.end)))? {
                                return Ok(true);
                            }
                        }
                    }
                    Ok(false)
                };
                collect(
                    shot,
                    &clip.source_range,
                    settings,
                    assets,
                    depth + 1,
                    &shown,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}
