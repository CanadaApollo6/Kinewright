use kinewright_core::{
    CompositeId, CompositeShot, SolidColor, TimeCode, TimelineRevision, TrackId,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};
use crate::graphic_copy::{self, Field, TextOverlap};

/// The most overlapping pairs one response lists.
const MAX_LISTED_OVERLAPS: usize = 4;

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
    fields: Vec<FieldInput>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum FieldInput {
    Layer(Field),
    Text { name: String, text: String },
    Color { name: String, color: SolidColor },
}

impl FieldInput {
    fn resolve(self, shot: &CompositeShot) -> Result<Field, String> {
        Ok(match self {
            Self::Layer(field) => field,
            Self::Text { name, text } => Field::Text {
                clip: graphic_copy::named_part(shot, &name)?.clip,
                value: text,
            },
            Self::Color { name, color } => {
                let part = graphic_copy::named_part(shot, &name)?;
                let (clip, value) = (part.clip, color);
                if part.outline {
                    Field::Outline { clip, value }
                } else {
                    Field::Color { clip, value }
                }
            }
        })
    }
}

impl KinewrightMcp {
    pub(super) fn plan_graphic_copy(&self, request: Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let Some(shot) = document.composite(request.composite) else {
            return Ok(error_text("This shot is no longer in the project."));
        };
        let mut fields = Vec::with_capacity(request.fields.len());
        for (index, input) in request.fields.into_iter().enumerate() {
            match input.resolve(shot) {
                Ok(field) => fields.push(field),
                Err(error) => return Ok(error_text(format!("fields[{index}]. {error}"))),
            }
        }
        let plan = match graphic_copy::plan(
            &document,
            request.composite,
            &request.name,
            request.at,
            request.track_id,
            &fields,
            request.duration,
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let prepared = match self.prepare_operations(revision, &document, plan.operations) {
            Ok(plan) => plan,
            Err(error) => return Ok(error_text(error)),
        };
        let hold = graphic_copy::hold_with_fields(shot, &fields);
        let timing = hold.as_ref().map_or_else(
            ToString::to_string,
            |h| {
                format!(
                    "With these words, the shot holds still from frame {} up to frame {} (exclusive) on its original timeline. Minimum length in frames is {}.",
                    h.start, h.end, h.minimum_duration
                )
            },
        );
        let mut body = json!({
            "timeline_revision":revision, "source_composite":request.composite,
            "source_hold":hold.ok().map(|h| json!({
                "start":h.start, "end_exclusive":h.end, "minimum_duration":h.minimum_duration
            })),
            "placement":{"composite":plan.composite,"clip":plan.clip,"at":request.at,
                "duration":plan.duration,"track_id":plan.track,"creates_track":plan.creates_track},
            "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
        });
        let overlap = overlap_advisory(&mut body, &plan.text_overlaps);
        Ok(success_structured(
            format!(
                "Prepared a {}-frame copy of shot {} as shot {} on track {} at frame {}. {timing}{overlap} Review plan {} before committing.",
                plan.duration,
                request.composite,
                plan.composite,
                plan.track,
                request.at,
                prepared.id
            ),
            body,
        ))
    }
}

/// Keep the original labels in structured data. Quote them for human readers
/// in the same way as `get_composite_shot`.
fn overlap_advisory(body: &mut Value, overlaps: &[TextOverlap]) -> String {
    let Some(pair) = overlaps.first() else {
        return String::new();
    };
    let count = overlaps.len();
    let listed = count.min(MAX_LISTED_OVERLAPS);
    body["text_overlaps"] = overlaps[..listed]
        .iter()
        .map(|pair| {
            json!({
                "first":pair.first, "first_label":pair.first_label,
                "second":pair.second, "second_label":pair.second_label,
                "at":pair.at
            })
        })
        .collect();
    let more = if count > listed {
        body["text_overlaps_total"] = json!(count);
        format!(" Listed the first {listed} of {count} pairs.")
    } else if count > 1 {
        format!(" See text_overlaps for all {count} pairs.")
    } else {
        String::new()
    };
    format!(
        " At frame {} of the copy, the text boxes for {:?} (original clip {}) and {:?} (original clip {}) overlap more than in the template.{more} Shorten the text or check this frame after placing the copy.",
        pair.at, pair.first_label, pair.first, pair.second_label, pair.second,
    )
}

#[cfg(test)]
mod tests {
    use kinewright_core::{ClipId, TEMPLATE_FIELD_NAME_MAX_BYTES};

    use super::*;

    #[test]
    fn overlap_warnings_stay_small_with_the_longest_field_names() {
        let pair = |second| TextOverlap {
            first: ClipId(1),
            second: ClipId(second),
            first_label: "\"".repeat(TEMPLATE_FIELD_NAME_MAX_BYTES),
            second_label: "\u{202e}".repeat(TEMPLATE_FIELD_NAME_MAX_BYTES / 3),
            at: TimeCode(6),
        };
        let overlaps: Vec<_> = (2..102).map(pair).collect();
        let mut body = json!({});
        let note = overlap_advisory(&mut body, &overlaps);
        assert_eq!(
            body["text_overlaps"].as_array().unwrap().len(),
            MAX_LISTED_OVERLAPS
        );
        assert_eq!(body["text_overlaps_total"], 100);
        let bytes = note.len() + body.to_string().len();
        assert!(bytes < 4096, "{bytes}");
    }
}
