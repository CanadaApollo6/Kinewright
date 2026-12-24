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
    /// Optional destination video track. It must be free for the whole shot.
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
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        Ok(success_structured(
            format!(
                "Prepared a copy of shot {} as shot {} on track {} at frame {}. Review plan {} before committing.",
                request.composite, plan.composite, plan.track, request.at, prepared.id
            ),
            json!({
                "timeline_revision":revision, "source_composite":request.composite,
                "placement":{"composite":plan.composite,"clip":plan.clip,"at":request.at,
                    "duration":plan.duration,"track_id":plan.track,"creates_track":plan.creates_track},
                "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
            }),
        ))
    }
}
