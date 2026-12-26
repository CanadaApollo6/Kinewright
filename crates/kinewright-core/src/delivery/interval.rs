use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use crate::{
    AssetId, COMPOSITE_DEPTH_MAX, ClipContent, Document, ExportSettings, FrameRounding, MediaError,
    OpError, TimeCode, TimeMappingError, Timeline, clip_time_map, map_frames_with_rounding,
};

mod compatibility;
mod shot;
mod visibility;

#[cfg(test)]
mod tests;

type Span = Range<TimeCode>;

#[derive(Default)]
pub(super) struct Pictures {
    pub assets: BTreeSet<AssetId>,
    pub incompatible: BTreeMap<crate::ClipId, MediaError>,
}

impl ExportSettings {
    /// Visual sources sampled by the output grid in a half-open project interval.
    /// The first output frame maps to the start of the interval.
    ///
    /// # Errors
    /// Refuses invalid clip timing, missing shots, cancelled exports and
    /// sampled compatibility effects that cannot render in HDR.
    pub fn delivery_visual_assets(
        &self,
        document: &Document,
        range: Range<TimeCode>,
    ) -> Result<BTreeSet<AssetId>, MediaError> {
        let pictures = self.delivery_pictures(document, range)?;
        if let Some(error) = pictures.incompatible.into_values().next() {
            return Err(error);
        }
        Ok(pictures.assets)
    }

    pub(super) fn delivery_pictures(
        &self,
        document: &Document,
        range: Span,
    ) -> Result<Pictures, MediaError> {
        let mut pictures = Pictures::default();
        // The renderer rounds output -> project down. Its inverse on
        // half-open interval boundaries rounds up, even for a one-frame run.
        let output_at = |at: TimeCode| {
            let offset = at.checked_sub(range.start).ok_or_else(overflow)?;
            map_frames_with_rounding(offset, document.fps, self.fps, FrameRounding::Ceil)
                .map_err(invalid)
        };
        let sampled = |run: &Span| Ok(output_at(run.start)? < output_at(run.end)?);
        collect(
            document.timeline(),
            &range,
            self,
            &mut Selection::Footage(&mut pictures),
            0,
            &sampled,
        )?;
        Ok(pictures)
    }
}

impl Document {
    /// LUTs enabled on at least one sampled picture, including trimmed and
    /// retimed placements of nested shots.
    ///
    /// # Errors
    /// Returns an error if a clip or a shot has invalid timing.
    pub fn active_video_luts(&self) -> Result<BTreeSet<crate::LutAssetId>, MediaError> {
        if self.lut_assets.is_empty() {
            return Ok(BTreeSet::new());
        }
        let settings = crate::DeliveryProfile::SourceMaster.export_settings(
            self,
            crate::DeliveryEncodeDepth::Eight,
            crate::ExportCancellation::default(),
        );
        let mut luts = BTreeSet::new();
        collect(
            self.timeline(),
            &(TimeCode::ZERO..self.duration),
            &settings,
            &mut Selection::Looks(&mut luts),
            0,
            &|_| Ok(true),
        )?;
        Ok(luts)
    }
}

enum Selection<'a> {
    Footage(&'a mut Pictures),
    Looks(&'a mut BTreeSet<crate::LutAssetId>),
}

impl Selection<'_> {
    fn visit(
        &mut self,
        timeline: Timeline<'_>,
        clip: &crate::Clip,
        visible: &[Span],
        settings: &ExportSettings,
        sampled: &dyn Fn(&Span) -> Result<bool, MediaError>,
    ) -> Result<(), MediaError> {
        match self {
            Self::Footage(pictures) => {
                if matches!(clip.content, ClipContent::Media | ClipContent::Freeze(_)) {
                    pictures.assets.insert(clip.asset);
                }
                let working = timeline.project.color_context.management.working_reference;
                if working.space == crate::WorkingSpace::Hdr2020
                    && !pictures.incompatible.contains_key(&clip.id)
                    && let Some(error) = compatibility::refusal(clip, visible, settings, sampled)?
                {
                    pictures.incompatible.insert(clip.id, error);
                }
            }
            Self::Looks(looks) => {
                let at = |time| clip.timeline_start.checked_add(time).ok_or_else(overflow);
                for (id, local) in
                    clip.active_lut_runs(timeline.clip_duration(clip).map_err(invalid)?)
                {
                    if looks.contains(&id) {
                        continue;
                    }
                    let range = at(local.start)?..at(local.end)?;
                    if sampled_overlap(visible, &range, sampled)? {
                        looks.insert(id);
                    }
                }
            }
        }
        Ok(())
    }
}

fn sampled_overlap(
    visible: &[Span],
    range: &Span,
    sampled: &dyn Fn(&Span) -> Result<bool, MediaError>,
) -> Result<bool, MediaError> {
    let first = visible.partition_point(|run| run.end <= range.start);
    for run in visible[first..]
        .iter()
        .take_while(|run| run.start < range.end)
    {
        let overlap = range.start.max(run.start)..range.end.min(run.end);
        if overlap == *run || sampled(&overlap)? {
            return Ok(true);
        }
    }
    Ok(false)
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
    selection: &mut Selection<'_>,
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
        selection.visit(timeline, clip, &runs, settings, sampled)?;
        if let ClipContent::Composite(id) = clip.content {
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
            collect(shot, &range, settings, selection, depth + 1, &shown)?;
        }
    }
    Ok(())
}
