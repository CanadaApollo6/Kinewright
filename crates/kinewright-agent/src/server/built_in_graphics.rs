use kinewright_core::{
    BuiltInGraphic, Document, GraphicValue, SolidColor, TimeCode, TimelineRevision, TrackId,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    CallToolResult, KinewrightMcp, McpError, error_text, revision_conflict_text, success_structured,
};
use crate::graphic_copy::{self, Field};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    expected_revision: TimelineRevision,
    graphic: BuiltInGraphic,
    /// Unique name for the new shot. Omit for the graphic's own name.
    name: Option<String>,
    /// First frame on the main timeline.
    at: TimeCode,
    /// Length in frames. Omit for the default length.
    duration: Option<TimeCode>,
    /// Optional destination video track. It must be free for the whole graphic.
    track_id: Option<TrackId>,
    #[serde(default)]
    fields: Vec<FieldInput>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum FieldInput {
    Text { name: String, text: String },
    Color { name: String, color: SolidColor },
}

impl KinewrightMcp {
    pub(super) fn list_graphics(&self) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let graphics = match BuiltInGraphic::ALL
            .into_iter()
            .map(|graphic| describe(&document, graphic))
            .collect::<Result<Vec<_>, String>>()
        {
            Ok(graphics) => graphics,
            Err(error) => return Ok(error_text(error)),
        };
        let (width, height) = document.resolution;
        Ok(success_structured(
            format!(
                "{} built-in graphics, laid out for this {width}x{height} project. The values shown are placeholders, so fill in every text field you keep and pass an empty text to leave one out. Place one with plan_graphic.",
                graphics.len()
            ),
            json!({
                "timeline_revision":revision, "resolution":[width, height],
                "fps":[document.fps.numerator(), document.fps.denominator()], "graphics":graphics
            }),
        ))
    }

    pub(super) fn plan_graphic(&self, request: Request) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if revision != request.expected_revision {
            return Ok(revision_conflict_text(request.expected_revision, revision));
        }
        let graphic = request.graphic;
        let template = match graphic_copy::built_in_template(&document, graphic) {
            Ok(template) => template,
            Err(error) => return Ok(error_text(error)),
        };
        let count = graphic.fields().len();
        if request.fields.len() > count {
            return Ok(error_text(format!(
                "Set each field once. {} has {count} fields.",
                graphic.id()
            )));
        }
        let mut fields = Vec::with_capacity(count);
        let mut given = Vec::new();
        for (index, input) in request.fields.into_iter().enumerate() {
            let (FieldInput::Text { name, .. } | FieldInput::Color { name, .. }) = &input;
            let Ok(graphic_copy::Part { clip, .. }) = graphic_copy::named_part(&template, name)
            else {
                return Ok(error_text(format!(
                    "fields[{index}]. {} has no field of that name. Its fields are listed by list_graphics.",
                    graphic.id()
                )));
            };
            given.push(clip);
            fields.push(match input {
                FieldInput::Text { text, .. } => Field::Text { clip, value: text },
                FieldInput::Color { color, .. } => Field::Color { clip, value: color },
            });
        }
        let name = request
            .name
            .unwrap_or_else(|| graphic_copy::built_in_name(&document, graphic));
        let plan = match graphic_copy::plan_built_in(
            &document,
            graphic,
            &name,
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
        let placeholders: Vec<String> = graphic
            .fields()
            .into_iter()
            .zip(1..)
            .filter(|(field, id)| {
                matches!(field.value, GraphicValue::Text(_))
                    && !given.iter().any(|clip| clip.0 == *id)
            })
            .map(|(field, _)| field.name)
            .collect();
        let mut body = json!({
            "timeline_revision":revision, "graphic":graphic,
            "placement":{"composite":plan.composite,"clip":plan.clip,"at":request.at,
                "duration":plan.duration,"track_id":plan.track,"creates_track":plan.creates_track},
            "prepared_edit_plan":{"plan_id":prepared.id,"expected_revision":revision,"preview":prepared.preview}
        });
        let mut notes = String::new();
        if !placeholders.is_empty() {
            body["placeholder_text"] = json!(placeholders);
            notes
                .push_str(" These fields still show placeholder text, listed in placeholder_text.");
        }
        if !plan.tight_text.is_empty() {
            body["tight_text"] = json!(plan.tight_text);
            notes.push_str(
                " The fields in tight_text are too long to read easily at this size. Shorten them.",
            );
        }
        Ok(success_structured(
            format!(
                "Prepared {} as shot {} for {} frames on track {} at frame {}.{notes} Review plan {} before committing.",
                graphic.id(),
                plan.composite,
                plan.duration,
                plan.track,
                request.at,
                prepared.id
            ),
            body,
        ))
    }
}

fn describe(document: &Document, graphic: BuiltInGraphic) -> Result<Value, String> {
    let template = graphic_copy::built_in_template(document, graphic)?;
    let hold = graphic_copy::hold(&template)?;
    let fields: Vec<Value> = graphic
        .fields()
        .into_iter()
        .map(|field| match field.value {
            GraphicValue::Text(text) => json!({"name":field.name, "text":text}),
            GraphicValue::Color(color) => json!({"name":field.name, "color":color}),
        })
        .collect();
    Ok(json!({
        "graphic":graphic, "summary":graphic.summary(),
        "fills_the_frame":graphic.fills_the_frame(), "duration":template.duration,
        "minimum_duration":hold.minimum_duration, "fields":fields
    }))
}
