use kinewright_core::{AngleChange, AngleCut, TimeCode, TimelineRevision, plan_angle_cuts};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};

/// The most switches one plan takes, so its reply stays readable.
const MAX_CUTS: usize = 128;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    /// 1 to 128 switches, made in order.
    cuts: Vec<Cut>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Cut {
    /// Frame on the main timeline.
    at: TimeCode,
    /// Angle name from the sync group, or its number counted over the cameras from 1.
    angle: String,
    /// Change the shot already there instead of adding a cut.
    #[serde(default)]
    whole_shot: bool,
}

impl KinewrightMcp {
    pub(super) fn plan_angle_cuts(&self, request: Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        if request.cuts.is_empty() || request.cuts.len() > MAX_CUTS {
            return Ok(error_text(format!("Give 1 to {MAX_CUTS} cuts.")));
        }
        let cuts: Vec<_> = request
            .cuts
            .into_iter()
            .map(|cut| AngleCut {
                at: cut.at,
                angle: cut.angle,
                change: if cut.whole_shot {
                    AngleChange::WholeShot
                } else {
                    AngleChange::CutHere
                },
            })
            .collect();
        let plan = match plan_angle_cuts(&document, &cuts) {
            Ok(plan) => plan,
            Err((index, error)) => return Ok(error_text(format!("cuts[{index}]: {error}"))),
        };
        if plan.operations.is_empty() {
            return Ok(error_text(
                "Every camera asked for is already showing, so there is nothing to change.",
            ));
        }
        let prepared = match self.prepare_operations(revision, &document, plan.operations.clone()) {
            Ok(prepared) => prepared,
            Err(error) => return Ok(error_text(error)),
        };
        Ok(success_structured(
            format!(
                "Prepared {} camera switches as plan {}. The sound is not changed. Review the plan before committing it at timeline revision {revision}.",
                plan.switches.len(),
                prepared.id
            ),
            json!({
                "timeline_revision":revision,
                "switches":plan.switches, "already_showing":plan.already_showing,
                "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
            }),
        ))
    }
}
