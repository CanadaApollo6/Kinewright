//! Reviewable colour-window tracking for the editor. No actor or plan store.
use super::{
    Analysis, ClipContent, ClipId, DEFAULT_TRACKING_STEP_FRAMES, Document, EffectId,
    MAX_TRACKING_SAMPLES, Operation, RgbaImage, TimeCode, TrackMatteWindowArgs, TrackingProgress,
    WindowCapture, WindowError, WindowPlan,
};
use crate::tracked_graphics::shared;
use kinewright_core::{MatteParams, MatteWindowParams, MediaAvailabilityKind, MediaKind};

/// An inclusive pair of clip-local frame numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub first: i64,
    pub last: i64,
    pub step: i64,
}

impl Range {
    pub const MAX_STEP: i64 = 120;
    #[must_use]
    pub fn max_span() -> i64 {
        (i64::try_from(MAX_TRACKING_SAMPLES).unwrap_or(i64::MAX) - 1).saturating_mul(Self::MAX_STEP)
    }

    /// Start where the person placed the window. If the playhead is off
    /// the clip or at its last frame, offer the clip from the beginning.
    #[must_use]
    pub fn suggested(duration: TimeCode, playhead: TimeCode) -> Option<Self> {
        let last = duration.0.checked_sub(1).filter(|&last| last > 0)?;
        let first = if (0..last).contains(&playhead.0) {
            playhead.0
        } else {
            0
        };
        let last = last.min(first.saturating_add(Self::max_span()));
        let mut range = Self {
            first,
            last,
            step: DEFAULT_TRACKING_STEP_FRAMES,
        };
        range.step = range.step.max(range.minimum_step());
        Some(range)
    }

    #[must_use]
    pub fn minimum_step(self) -> i64 {
        let span = self.last.abs_diff(self.first);
        i64::try_from(span.div_ceil(MAX_TRACKING_SAMPLES as u64 - 1))
            .unwrap_or(i64::MAX)
            .max(1)
    }

    #[must_use]
    pub fn samples(self) -> u64 {
        self.last
            .abs_diff(self.first)
            .div_ceil(self.step.max(1).unsigned_abs())
            .saturating_add(1)
    }
}

/// The same picture used by the matcher, with the proposed smoothed window
/// in layer coordinates. Even a discarded observation can be inspected.
pub struct Sample {
    pub local: TimeCode,
    pub picture: RgbaImage,
    pub window: MatteWindowParams,
    pub confidence: u16,
    pub skipped: bool,
}

pub struct Proposal {
    pub operations: Vec<Operation>,
    pub samples: Vec<Sample>,
    pub scale: f64,
    pub offset: [f64; 2],
    pub replaced_keys: usize,
}

/// Check again off the UI thread when accepting a reviewed plan.
///
/// # Errors
/// Missing, changed, unreadable or unverified footage cannot be tracked.
pub fn verify_source(
    document: &Document,
    analysis: &dyn Analysis,
    clip: ClipId,
) -> Result<(), String> {
    let asset = document
        .clip(clip)
        .and_then(|clip| document.asset(clip.asset))
        .ok_or("The source is missing.")?;
    match analysis.media_availability(asset).kind {
        MediaAvailabilityKind::OnlineVerified => Ok(()),
        MediaAvailabilityKind::OfflineMissing | MediaAvailabilityKind::Unreadable => {
            Err("Source offline. Relink the clip first.".into())
        }
        MediaAvailabilityKind::OnlineUnverified | MediaAvailabilityKind::Changed => {
            Err("Relink the clip to verify its source.".into())
        }
    }
}

fn refusal(error: WindowError) -> String {
    match error.detail.map(|(code, _)| code) {
        Some("tracking_confidence_too_low") => {
            "Low confidence. Try a shorter range or a closer window.".into()
        }
        Some("matte_track_window_size_unsupported") => {
            "Window width and height must each cover 1–75% of the picture.".into()
        }
        Some("matte_track_layer_transform_unsupported") => {
            "Use a fixed, unrotated layer with uniform scale.".into()
        }
        Some("tracking_seed_outside_composite") => {
            "Move the window centre inside the picture.".into()
        }
        _ => error.message,
    }
}

/// Fit the two existing CC5 curves, preserving all keys outside the selection.
///
/// # Errors
/// Refuses unavailable, disabled or linked targets, invalid or excessive
/// ranges, tracking failures and cancellation. This may render up to 120
/// thumbnails and must run on a worker.
pub fn plan(
    document: &Document,
    analysis: &dyn Analysis,
    clip_id: ClipId,
    effect_id: EffectId,
    window: u8,
    range: Range,
    progress: &TrackingProgress,
) -> Result<Proposal, String> {
    progress.check_cancelled()?;
    let clip = document
        .timeline()
        .video_clips()
        .find(|clip| clip.id == clip_id)
        .ok_or("Select a video clip.")?;
    if !matches!(clip.content, ClipContent::Media)
        || !document
            .asset(clip.asset)
            .is_some_and(|a| matches!(a.kind, MediaKind::Video | MediaKind::AudioVideo))
    {
        return Err("Select a video clip.".into());
    }
    if clip.parent.is_some() {
        return Err("Clear the clip’s parent or parent offset first.".into());
    }
    let effect = clip
        .effects
        .iter()
        .find(|e| e.id == effect_id && e.name != "mask" && e.has_stored_matte_window(window))
        .ok_or("Select a colour window.")?;
    let duration = document
        .clip_duration(clip)
        .map_err(|error| error.to_string())?;
    if range.first < 0
        || range.first >= range.last
        || range.last >= duration.0
        || !(range.minimum_step()..=Range::MAX_STEP).contains(&range.step)
    {
        return Err("Choose a shorter range or a larger step.".into());
    }
    let first = TimeCode(range.first);
    let last = TimeCode(range.last);
    shared::check_colour_window(document, clip, effect, window, first, last)?;
    verify_source(document, analysis, clip_id)?;
    progress.check_cancelled()?;
    let args = TrackMatteWindowArgs {
        expected_revision: None,
        clip_id,
        effect_id,
        window_index: window,
        start_local_frame: Some(first),
        end_local_frame: Some(TimeCode(range.last + 1)),
        step_frames: Some(range.step),
        search_radius_percent: None,
        max_width: None,
        minimum_confidence_basis_points: None,
    };
    let mut capture = WindowCapture {
        progress,
        pictures: Vec::new(),
    };
    let mut fit =
        WindowPlan::fit(document, analysis, &args, false, Some(&mut capture)).map_err(refusal)?;
    progress.check_cancelled()?;
    let mut replaced_keys = 0;
    for (name, curve) in fit.names.into_iter().zip(&mut fit.curves) {
        if let Some(old) = effect.keyframes.get(name) {
            for key in &old.keyframes {
                if (first..=last).contains(&key.at) {
                    replaced_keys += 1;
                } else {
                    curve.keyframes.push(*key);
                }
            }
            curve.keyframes.sort_unstable_by_key(|key| key.at);
        }
    }
    let operations = fit.operations(clip_id);
    let mut proposed = document.clone();
    kinewright_core::apply_batch(&mut proposed, &operations).map_err(|error| error.to_string())?;
    let applied = proposed
        .clip(clip_id)
        .and_then(|clip| clip.effects.iter().find(|e| e.id == effect_id))
        .ok_or("The correction is missing.")?;
    let samples = capture
        .pictures
        .into_iter()
        .zip(fit.tracked.observations)
        .map(|(picture, observation)| {
            let local = observation.local_frame;
            let matte = MatteParams::from_effect(&applied.evaluated_at(local));
            Sample {
                local,
                picture,
                window: matte.windows[usize::from(window)],
                confidence: observation.confidence_basis_points,
                skipped: i64::from(observation.confidence_basis_points) < fit.minimum_confidence,
            }
        })
        .collect();
    Ok(Proposal {
        operations,
        samples,
        scale: fit.transform.scale,
        offset: [fit.transform.offset_x, fit.transform.offset_y],
        replaced_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_stay_on_the_clip_and_within_the_sample_budget() {
        assert_eq!(Range::suggested(TimeCode(1), TimeCode::ZERO), None);
        for duration in [2, 14, 596, 597, 9_000, 14_281, 14_282, i64::MAX] {
            for playhead in [-1, 0, 8, duration - 2, duration - 1, duration] {
                let range = Range::suggested(TimeCode(duration), TimeCode(playhead)).unwrap();
                assert!(range.first < range.last && range.last < duration);
                assert_eq!(
                    range.first,
                    if (0..duration - 1).contains(&playhead) {
                        playhead
                    } else {
                        0
                    }
                );
                let actual = super::super::tracking_sample_frames(
                    TimeCode(range.first)..TimeCode(range.last + 1),
                    range.step,
                );
                assert_eq!(actual.len() as u64, range.samples());
                assert!((2..=MAX_TRACKING_SAMPLES).contains(&actual.len()));
                assert!((DEFAULT_TRACKING_STEP_FRAMES..=Range::MAX_STEP).contains(&range.step));
            }
        }
    }
}
