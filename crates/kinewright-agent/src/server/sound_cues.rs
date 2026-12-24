use kinewright_core::{AssetId, ClipId, Document, MarkerId, TimeCode, TimelineRevision, TrackId};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};
use crate::sound_cue::{self, Cue};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    asset_id: AssetId,
    target: Target,
    /// Impact offset in the source at 48 kHz. Defaults to the file start.
    #[serde(default)]
    impact_sample: u64,
    /// Tenths of a dB, from -600 to 120. Defaults to -140.
    gain_tenth_db: Option<i32>,
    #[serde(default)]
    fade_out_frames: TimeCode,
    track_id: Option<TrackId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum Target {
    Frame {
        frame: TimeCode,
    },
    Marker {
        marker_id: MarkerId,
    },
    Clip {
        clip_id: ClipId,
        clip_local_frame: TimeCode,
    },
}

impl Target {
    fn frame(&self, document: &Document) -> Result<TimeCode, String> {
        match *self {
            Self::Frame { frame } => Ok(frame),
            Self::Marker { marker_id } => document
                .marker(marker_id)
                .map(|marker| marker.position)
                .ok_or_else(|| format!("No marker {marker_id} on this timeline.")),
            Self::Clip {
                clip_id,
                clip_local_frame,
            } => {
                let clip = document
                    .clip(clip_id)
                    .ok_or_else(|| format!("No clip {clip_id} on this timeline."))?;
                let duration = document.clip_duration(clip).map_err(|e| e.to_string())?;
                if !(TimeCode::ZERO..duration).contains(&clip_local_frame) {
                    return Err(format!(
                        "Choose a clip_local_frame from 0 through {} for clip {clip_id}.",
                        duration.0 - 1
                    ));
                }
                clip.timeline_start
                    .checked_add(clip_local_frame)
                    .ok_or_else(|| "Target frame exceeds the timeline clock.".into())
            }
        }
    }
}

impl KinewrightMcp {
    pub(super) fn plan_sound_cue(&self, request: &Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if request.expected_revision != revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let frame = match request.target.frame(&document) {
            Ok(frame) => frame,
            Err(error) => return Ok(error_text(error)),
        };
        let cue = Cue {
            asset: request.asset_id,
            target: frame,
            impact_sample: request.impact_sample,
            gain_tenth_db: request
                .gain_tenth_db
                .unwrap_or(sound_cue::DEFAULT_GAIN_TENTH_DB),
            fade_out_frames: request.fade_out_frames,
            track: request.track_id,
        };
        let plan = match sound_cue::plan(&document, cue) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        Ok(success_structured(
            format!(
                "Prepared sound cue {} on track {} at frame {}. Impact error {:+} samples at 48 kHz (positive means late). Review before committing.",
                prepared.id, plan.track, plan.at, plan.alignment_error_samples
            ),
            json!({
                "timeline_revision":revision, "asset_id":cue.asset, "target_frame":frame,
                "impact_sample":cue.impact_sample, "sample_rate":sound_cue::SAMPLE_RATE,
                "alignment_error_samples":plan.alignment_error_samples,
                "placement":{"at":plan.at,"track_id":plan.track,"creates_track":plan.creates_track,
                    "gain_tenth_db":cue.gain_tenth_db,"fade_out_frames":cue.fade_out_frames},
                "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
            }),
        ))
    }
}
