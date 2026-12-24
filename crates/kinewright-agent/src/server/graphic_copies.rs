use kinewright_core::{CompositeId, TimeCode, TimelineRevision, TrackId};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};
use crate::graphic_copy::{self, Field};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    /// Original shot ID from `get_timeline_state`.
    composite: CompositeId,
    /// Unique name for the new shot.
    name: String,
    /// First frame on the main timeline.
    at: TimeCode,
    /// Copy length in frames. Omit to keep the original length.
    duration: Option<TimeCode>,
    /// Optional destination video track. It must be free for the whole copy.
    track_id: Option<TrackId>,
    #[serde(default)]
    fields: Vec<Field>,
}

impl KinewrightMcp {
    pub(super) fn plan_graphic_copy(&self, request: &Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let plan = match graphic_copy::plan(
            &document,
            request.composite,
            &request.name,
            request.at,
            request.track_id,
            &request.fields,
            request.duration,
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let shot = document
            .composite(request.composite)
            .expect("planned source shot");
        let hold = graphic_copy::hold_with_fields(shot, &request.fields);
        let timing = hold.as_ref().map_or_else(
            ToString::to_string,
            |h| {
                format!(
                    "With these words, the shot holds still from frame {} up to frame {} (exclusive) on its original timeline. Minimum length in frames is {}.",
                    h.start, h.end, h.minimum_duration
                )
            },
        );
        Ok(success_structured(
            format!(
                "Prepared a {}-frame copy of shot {} as shot {} on track {} at frame {}. {timing} Review plan {} before committing.",
                plan.duration,
                request.composite,
                plan.composite,
                plan.track,
                request.at,
                prepared.id
            ),
            json!({
                "timeline_revision":revision, "source_composite":request.composite,
                "source_hold":hold.ok().map(|h| json!({
                    "start":h.start, "end_exclusive":h.end, "minimum_duration":h.minimum_duration
                })),
                "placement":{"composite":plan.composite,"clip":plan.clip,"at":request.at,
                    "duration":plan.duration,"track_id":plan.track,"creates_track":plan.creates_track},
                "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
            }),
        ))
    }
}
