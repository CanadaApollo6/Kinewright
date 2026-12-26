use std::{collections::BTreeSet, ops::Range};

use crate::{
    AssetId, COMPOSITE_DEPTH_MAX, ClipContent, Document, ExportSettings, FrameRounding, MediaError,
    OpError, TimeCode, TimeMappingError, Timeline, clip_time_map, map_frames_with_rounding,
};

mod shot;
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
                if let crate::ClipTimeMap::Remap(remap) = map {
                    remap
                        .check()
                        .map_err(|reason| invalid(crate::time_remap::refused(clip, reason)))?;
                }
                let clock = shot::Clock {
                    clip,
                    map,
                    fps: timeline.fps,
                    settings,
                    sampled,
                };
                let segments = clock.segments(&runs)?;
                let Some(range) = shot::bounds(&segments) else {
                    continue;
                };
                let shown = |wanted: &Span| clock.shows(&segments, wanted);
                collect(shot, &range, settings, assets, depth + 1, &shown)?;
            }
            _ => {}
        }
    }
    Ok(())
}
