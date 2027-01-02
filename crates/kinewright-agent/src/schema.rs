use std::{borrow::Cow, fmt::Write, sync::Arc};

use kinewright_core::{
    COLOR_CURVE_COORDINATE_MAX, COLOR_CURVE_COORDINATE_MIN, COLOR_CURVE_MAX_POINTS,
    COLOR_CURVE_MIN_POINTS, COLOR_CURVE_WHITE_BASIS_POINTS, ColorCurveChannel, EFFECT_DESCRIPTORS,
    EffectParameterDescriptor, EffectUniform, LUT_ASSET_ID_PARAMETER, LUT_INPUT_ENCODING_PARAMETER,
    MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES, MATTE_MIX_BASIS_POINTS_MAX, MATTE_PARAMETER_COUNT,
    MATTE_WINDOW_LIMIT, Operation, Rational, TEXT_MOVE_LIMITS, TITLE_PARAMETER_DESCRIPTORS,
    TRACK_AUTOMATION_PARAMETERS, TRANSITION_DESCRIPTORS, TextMovePreset, TimelineRevision,
    is_lut_color_node, is_matte_capable_color_node, is_matte_parameter, is_noise_profile_parameter,
    matte_parameters, matte_window_parameters,
};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value};
use thiserror::Error;

pub const INSPECTOR_TOOL_NAMES: [&str; 111] = [
    "get_timeline_state",
    // IN1 §6.1 rule 1: two internal capabilities, reached only through
    // `invoke_capability` and never added to `COMPACT_TOOL_NAMES`.
    "get_incidents",
    "resolve_incident",
    // IN2 §4.1 rule 2: the third, registered directly after
    // `resolve_incident`, exactly as IN1 placed `get_incidents` after
    // `get_timeline_state`. Registry-only: the served quad does not move.
    "propose_fix",
    "inspect_interchange",
    "get_import_report",
    "search_capabilities",
    "get_capability",
    "invoke_capability",
    "prepare_edit_plan",
    "commit_edit_plan",
    "discard_edit_plan",
    "get_color_context",
    "plan_primary_correction",
    "plan_color_wheels",
    "plan_color_curves",
    "plan_technical_lut",
    "plan_creative_look",
    "list_look_assets",
    "import_lut_asset",
    "convert_legacy_look",
    "render_color_proof",
    "inspect_grade_matte",
    "track_matte_window",
    "plan_secondary_correction",
    "get_color_qc",
    "get_media_status",
    "get_cache_status",
    "clear_media_cache",
    "relink_media",
    "get_clip_info",
    // MO3: registry-only, directly after `get_clip_info`.
    "get_composite_shot",
    "plan_graphic_copy",
    "plan_paste_clips",
    // MO6: registry-only, the graphics that come with the editor.
    "list_graphics",
    "plan_graphic",
    // MO4: registry-only, slow motion around one moment.
    "plan_speed_ramp",
    "plan_camera_match",
    "get_source_info",
    "plan_source_program_edit",
    "get_review_range",
    "get_source_storyboard",
    "get_source_shot_board",
    "get_cut_neighborhoods",
    "search_media",
    "get_frame_at",
    "get_video_scopes",
    "get_video_scopes_v2",
    "analyze_color_shot",
    "plan_shot_match",
    "track_mask_region",
    "track_reframe_subject",
    "track_graphic",
    "motion_track",
    "get_timeline_storyboard",
    "get_transcript",
    "get_transcripts",
    "get_timeline_transcript",
    "get_script_takes",
    "get_silences",
    "get_timeline_silences",
    "get_scene_changes",
    "get_timeline_scene_changes",
    "get_beats",
    "get_timeline_beats",
    "get_music_structure",
    "get_audio_levels",
    "get_audio_spectrum",
    "get_audio_qc",
    "get_audio_repair",
    "plan_dialogue_assembly",
    "plan_beat_pacing",
    "plan_beat_montage",
    "plan_music_fit",
    "plan_audio_ducking",
    "plan_audio_normalization",
    "plan_clip_fades",
    // MO1 R20: registered directly after `plan_clip_fades`, matching the
    // registry position. Registry-only: the served quad does not move.
    "plan_motion",
    // MO2 R24: registry-only, directly after `plan_motion`.
    "preview_solo",
    "plan_dialogue_repair",
    "capture_room_tone",
    "plan_room_tone_fill",
    "plan_sound_cue",
    "get_analysis_status",
    "get_caption_presets",
    "get_captions",
    "plan_caption_corrections",
    "add_styled_captions",
    "get_qa_report",
    "get_delivery_variants",
    "get_delivery_profiles",
    "get_delivery_conformance",
    "get_delivery_variant_storyboard",
    "get_editorial_readiness",
    "plan_speaker_multicam",
    "queue_export",
    "get_export_jobs",
    "cancel_export",
    "request_analysis",
    "cancel_analysis",
    "apply_edit_plan",
    "import_media",
    "import_model",
    "get_model_parts",
    "get_model_cameras",
    "inspect_blender_scene",
    "render_blender_still",
    "render_blender_clip",
    "plan_angle_cuts",
    "queue_transparent_export",
    // Registry-only: the decisions an editor recorded for the open project.
    "get_project_decisions",
];

/// Operation variants deliberately absent from the generated mutator tools.
///
/// Each one is owned by exactly one hand-written capability that does work the
/// generated single-operation tool cannot express:
///
/// - `relink_media` for `RelinkAsset`: the replacement must be probed and
///   hashed by the filesystem-owning media layer first;
/// - `import_lut_asset` for `AddLutAsset`: the `.cube` bytes must be parsed,
///   hashed, and written into the project store first (CC4 §8);
/// - `convert_legacy_look` for `ConvertLegacyLook`: a legacy look whose asset
///   is not registered yet needs the `[AddLutAsset, ConvertLegacyLook]` batch
///   of CC4 §9, and `AddLutAsset` is refused on every plan path by design, so
///   the generated single-operation tool could only ever describe the half of
///   the conversion that happens to already be submittable. The raw
///   `ConvertLegacyLook` operation stays legal in `prepare_edit_plan` for a
///   node whose asset is already registered; nothing new is blocked.
/// - `import_model` owns GLB registration. Catalog updates and removal stay local.
/// - `inspect_blender_scene` owns Blender scene registration.
/// - `OverwriteMove` and `SwapTracks` are reserved for timeline gestures in the editor.
/// - `SetMotionTrack` records samples and link ownership through `motion_track`.
/// - `PasteClips` carries whole clips, which `plan_paste_clips` copies exactly.
/// - Sample edits require a measured recording length.
pub const UNGENERATED_OPERATION_VARIANTS: [&str; 13] = [
    "AddSampleAudio",
    "EditSampleAudio",
    "RelinkAsset",
    "AddLutAsset",
    "AddModelAsset",
    "UpdateModelAsset",
    "RemoveModelAsset",
    "SetBlenderScene",
    "ConvertLegacyLook",
    "OverwriteMove",
    "SetMotionTrack",
    "PasteClips",
    "SwapTracks",
];

/// The shared serde default for a flag whose absence means `true`.
///
/// Shared rather than repeated per module: a second copy is a second place for
/// a default to drift, and every caller means exactly the same thing by it.
#[must_use]
pub(crate) const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct OperationToolDefinition {
    pub variant: String,
    pub tool: Tool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionedOperation {
    pub expected_revision: TimelineRevision,
    pub operation: Operation,
}

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error("Operation schema has no oneOf variants")]
    MissingVariants,
    #[error("Operation schema variant is not an externally tagged object")]
    InvalidVariant,
    #[error("Operation schema for {0} is not an object")]
    InvalidInput(String),
    #[error("could not decode {tool} arguments: {error}")]
    InvalidArguments { tool: String, error: String },
    #[error("unknown Kinewright operation tool: {0}")]
    UnknownTool(String),
}

/// Build one MCP tool definition for every operation variant.
///
/// # Errors
///
/// Returns a schema error when the generated operation schema has an unexpected shape.
///
/// # Panics
///
/// Panics if the statically generated operation schema cannot be serialized.
pub fn operation_tools() -> Result<Vec<OperationToolDefinition>, SchemaError> {
    let root = serde_json::to_value(schemars::schema_for!(Operation))
        .expect("schemars Operation output must serialize");
    let variants = root
        .get("oneOf")
        .and_then(Value::as_array)
        .ok_or(SchemaError::MissingVariants)?;
    let mut definitions = root.get("$defs").cloned();
    if let Some(definitions) = &mut definitions {
        restrict_clip_inputs(definitions);
    }

    variants
        .iter()
        .filter(|variant_schema| {
            variant_schema
                .get("properties")
                .and_then(Value::as_object)
                .and_then(|properties| properties.keys().next())
                .is_none_or(|variant| !UNGENERATED_OPERATION_VARIANTS.contains(&variant.as_str()))
        })
        .map(|variant_schema| operation_tool(variant_schema, definitions.as_ref()))
        .collect()
}

pub fn decode_operation(
    tool_name: &str,
    mut arguments: JsonObject,
) -> Result<RevisionedOperation, SchemaError> {
    let expected_revision =
        arguments
            .remove("expected_revision")
            .ok_or_else(|| SchemaError::InvalidArguments {
                tool: tool_name.to_owned(),
                error: "missing expected_revision from get_timeline_state".to_owned(),
            })?;
    let expected_revision = serde_json::from_value(expected_revision).map_err(|error| {
        SchemaError::InvalidArguments {
            tool: tool_name.to_owned(),
            error: format!("invalid expected_revision: {error}"),
        }
    })?;
    let definition = operation_tools()?
        .into_iter()
        .find(|definition| definition.tool.name == tool_name)
        .ok_or_else(|| SchemaError::UnknownTool(tool_name.to_owned()))?;
    let tagged = Value::Object(Map::from_iter([(
        definition.variant,
        Value::Object(arguments),
    )]));
    let tagged = crate::runtime::normalize_shot_edit(tagged).map_err(|error| {
        SchemaError::InvalidArguments {
            tool: tool_name.to_owned(),
            error,
        }
    })?;
    crate::runtime::decode_edit(tagged)
        .map(|operation| RevisionedOperation {
            expected_revision,
            operation,
        })
        .map_err(|error| SchemaError::InvalidArguments {
            tool: tool_name.to_owned(),
            error: error.to_string(),
        })
}

/// Return every operation and hand-written capability name in the internal registry.
///
/// # Errors
///
/// Returns a schema error when operation tool generation fails.
pub fn capability_tool_names() -> Result<Vec<String>, SchemaError> {
    let mut names = operation_tools()?
        .into_iter()
        .map(|definition| definition.tool.name.into_owned())
        .collect::<Vec<_>>();
    names.extend(INSPECTOR_TOOL_NAMES.into_iter().map(str::to_owned));
    if crate::dialogue_tools::SERVE_DIALOGUE_TOOLS {
        names.extend(
            crate::dialogue_tools::TOOL_NAMES
                .iter()
                .map(|name| (*name).to_owned()),
        );
    }
    Ok(names)
}

#[must_use]
pub fn operation_tool_name(operation: &Operation) -> &'static str {
    match operation {
        Operation::AddAsset { .. } => "add_asset",
        Operation::RelinkAsset { .. } => "relink_asset",
        Operation::SetAssetColorDescription { .. } => "set_asset_color_description",
        Operation::SetColorContext { .. } => "set_color_context",
        Operation::UpsertBin { .. } => "upsert_bin",
        Operation::RemoveBin { .. } => "remove_bin",
        Operation::SetAssetBin { .. } => "set_asset_bin",
        Operation::UpsertStringOut { .. } => "upsert_string_out",
        Operation::RemoveStringOut { .. } => "remove_string_out",
        Operation::UpsertSyncGroup { .. } => "upsert_sync_group",
        Operation::RemoveSyncGroup { .. } => "remove_sync_group",
        Operation::UpsertAudioBus { .. } => "upsert_audio_bus",
        Operation::RemoveAudioBus { .. } => "remove_audio_bus",
        Operation::SetAudioMaster { .. } => "set_audio_master",
        Operation::SetPanLaw { .. } => "set_pan_law",
        Operation::AddTrack { .. } => "add_track",
        Operation::RemoveTrack { .. } => "remove_track",
        Operation::SetTrackSyncLock { .. } => "set_track_sync_lock",
        Operation::SetTrackMix { .. } => "set_track_mix",
        Operation::SetTrackAutomation { .. } => "set_track_automation",
        Operation::AddClip { .. } => "add_clip",
        Operation::AddTitle { .. } => "add_title",
        Operation::SplitClip { .. } => "split_clip",
        Operation::TrimClip { .. } => "trim_clip",
        Operation::MoveClip { .. } => "move_clip",
        Operation::OverwriteMove { .. } => "overwrite_move",
        Operation::SetMotionTrack { .. } => "set_motion_track",
        Operation::ThreePointEdit { .. } => "three_point_edit",
        Operation::PatchedThreePointEdit { .. } => "patched_three_point_edit",
        Operation::SlipClip { .. } => "slip_clip",
        Operation::RollEdit { .. } => "roll_edit",
        Operation::SlideClip { .. } => "slide_clip",
        Operation::ReplaceClip { .. } => "replace_clip",
        Operation::FitToFill { .. } => "fit_to_fill",
        Operation::DeleteClip { .. } => "delete_clip",
        Operation::RippleDeleteClip { .. } => "ripple_delete_clip",
        Operation::RippleInsertGap { .. } => "ripple_insert_gap",
        Operation::LinkClips { .. } => "link_clips",
        Operation::UnlinkClips { .. } => "unlink_clips",
        Operation::AddMarker { .. } => "add_marker",
        Operation::RemoveMarker { .. } => "remove_marker",
        Operation::MoveMarker { .. } => "move_marker",
        Operation::AddEffect { .. } => "add_effect",
        Operation::InsertEffect { .. } => "insert_effect",
        Operation::RemoveEffect { .. } => "remove_effect",
        Operation::SetEffectParam { .. } => "set_effect_param",
        Operation::SetEffectKeyframes { .. } => "set_effect_keyframes",
        Operation::ClearEffectKeyframes { .. } => "clear_effect_keyframes",
        Operation::UpsertEffectKeyframe { .. } => "upsert_effect_keyframe",
        Operation::RemoveEffectKeyframe { .. } => "remove_effect_keyframe",
        Operation::SetEffectEnabled { .. } => "set_effect_enabled",
        Operation::SetClipEnabled { .. } => "set_clip_enabled",
        Operation::SetClipEnabledCurve { .. } => "set_clip_enabled_curve",
        Operation::CopyClipAttributes { .. } => "copy_clip_attributes",
        Operation::ConvertLegacyLook { .. } => "convert_legacy_look",
        Operation::AddLutAsset { .. } => "add_lut_asset",
        Operation::RemoveLutAsset { .. } => "remove_lut_asset",
        Operation::SetTitleParam { .. } => "set_title_param",
        Operation::SetTitleRevealCurve { .. } => "set_title_reveal_curve",
        Operation::SetTitleAnimation { .. } => "set_title_animation",
        Operation::SetClipAudio { .. } => "set_clip_audio",
        Operation::SetClipGainEnvelope { .. } => "set_clip_gain_envelope",
        Operation::AddTransition { .. } => "add_transition",
        Operation::RemoveTransition { .. } => "remove_transition",
        Operation::SetMarkerParam { .. } => "set_marker_param",
        Operation::AddFreezeFrame { .. } => "add_freeze_frame",
        Operation::SetClipSpeed { .. } => "set_clip_speed",
        Operation::SetClipBlendMode { .. } => "set_clip_blend_mode",
        Operation::AddAdjustmentClip { .. } => "add_adjustment_clip",
        Operation::AddSolidClip { .. } => "add_solid_clip",
        Operation::SetSolidColor { .. } => "set_solid_color",
        Operation::AddComposite { .. } => "add_composite",
        Operation::RenameComposite { .. } => "rename_composite",
        Operation::SetTemplateFields { .. } => "set_template_fields",
        Operation::RemoveComposite { .. } => "remove_composite",
        Operation::AddCompositeClip { .. } => "add_composite_clip",
        Operation::MakeComposite { .. } => "make_composite",
        Operation::BreakComposite { .. } => "break_composite",
        Operation::InComposite { .. } => "in_composite",
        Operation::SetClipTrackMatte { .. } => "set_clip_track_matte",
        Operation::SwapTracks { .. } => "swap_tracks",
        Operation::PasteClips { .. } => "paste_clips",
        Operation::AddSampleAudio { .. } => "add_sample_audio",
        Operation::EditSampleAudio { .. } => "edit_sample_audio",
        Operation::SetProjectFormat { .. } => "set_project_format",
        Operation::SetClipTimeRemap { .. } => "set_clip_time_remap",
        Operation::TrimRemappedClip { .. } => "trim_remapped_clip",
        Operation::SetClipParent { .. } => "set_clip_parent",
        Operation::AddShapeClip { .. } => "add_shape_clip",
        Operation::SetShapeKind { .. } => "set_shape_kind",
        Operation::AddModelAsset { .. } => "add_model_asset",
        Operation::UpdateModelAsset { .. } => "update_model_asset",
        Operation::RemoveModelAsset { .. } => "remove_model_asset",
        Operation::SetBlenderScene { .. } => "set_blender_scene",
        Operation::AddModelClip { .. } => "add_model_clip",
        Operation::SetModelScreen { .. } => "set_model_screen",
        Operation::SetModelCamera { .. } => "set_model_camera",
        Operation::AddParticleClip { .. } => "add_particle_clip",
    }
}

pub fn schema_object<T: schemars::JsonSchema>() -> Arc<JsonObject> {
    let value =
        serde_json::to_value(schemars::schema_for!(T)).expect("schemars output must serialize");
    Arc::new(
        value
            .as_object()
            .expect("root JSON schema must be an object")
            .clone(),
    )
}

/// Say what `InComposite` holds.
///
/// `Operation` refers to itself there, and that reference means nothing once
/// this one variant is lifted out into a tool of its own. Repeating the whole
/// vocabulary would make this the largest schema in the registry, so it names
/// the operations and says where to read each one's fields.
fn describe_shot_edit(input: &mut Value) {
    let names = shot_edit_names().collect::<Vec<_>>();
    input["properties"]["operation"] = serde_json::json!({
        "type": "object",
        "description": "One operation as {\"Name\": {its fields}}, the same as an entry in prepare_edit_plan, for example {\"SplitClip\": {\"clip\": 4, \"at\": 30}}. get_capability on the snake_case name (split_clip) shows the fields; leave out expected_revision.",
        "minProperties": 1,
        "maxProperties": 1,
        "propertyNames": {"enum": names},
    });
}

/// Raw plans cannot establish media, model or LUT provenance, or trigger an
/// interactive timeline drop. The checked import tools handle provenance.
/// Whole clips are long to write out and easy to get wrong, so a paste is
/// planned with `plan_paste_clips`.
pub(crate) fn allowed_in_plan(name: &str) -> bool {
    !matches!(
        name,
        "RelinkAsset"
            | "AddLutAsset"
            | "AddModelAsset"
            | "UpdateModelAsset"
            | "RemoveModelAsset"
            | "SetBlenderScene"
            | "OverwriteMove"
            | "SetMotionTrack"
            | "SwapTracks"
            | "PasteClips"
            | "AddSampleAudio"
            | "EditSampleAudio"
    )
}

/// The operations that can be applied inside a shot, as spelled on the wire.
fn shot_edit_names() -> impl Iterator<Item = String> {
    variant_names()
        .into_iter()
        .filter(|name| name != "InComposite" && allowed_in_plan(name))
}

/// Say what a shot operation does, in the one list a Studio task agent gets.
///
/// That agent cannot open a capability to read about it, so an edit inside a
/// shot is written like any other entry of the same list.
#[cfg(any(target_os = "linux", test, feature = "te1-eval"))]
pub(crate) fn describe_task_shot_operation(name: &str, variant: &mut Value) {
    let text = match name {
        "add_composite" => {
            "Add an empty composite shot, a timeline that can be used as a clip. Fill it with in_composite and show it with add_composite_clip."
        }
        "rename_composite" => "Rename a composite shot.",
        "set_template_fields" => {
            "Choose and name the title texts, solid colors and shape colors people can change in copies of a composite shot, in form order. Use the clip ids listed for that shot in the timeline evidence. outline chooses a shape's outline color over its fill; leave it out for a line. \"all\" goes back to every title, solid and shape."
        }
        "remove_composite" => "Remove a composite shot that no clip shows.",
        "add_composite_clip" => {
            "Show a composite shot on a video track, or play its sound on an audio track. It can be placed any number of times; an edit inside it shows everywhere."
        }
        "make_composite" => {
            "Move clips into a new composite shot and show the shot in their place. They keep their ids, order, effects and timing. List a linked picture and sound together."
        }
        "break_composite" => {
            "Replace a composite shot's clips with copies of its contents. List its picture and sound clips together. The shot stays in the project."
        }
        "in_composite" => {
            "Edit inside a composite shot. Frames are the shot's own, and track and clip ids are those listed for that shot in the timeline evidence. Use one in_composite per edit."
        }
        "set_model_screen" => {
            "Show a shot on a model clip using the exact part key for that model. To change shots, reuse the part in the clip’s content. Set screen to null to clear it."
        }
        "set_model_camera" => {
            "View a model clip through a camera from its file, by exact key, or through a matched camera. Set camera to null to return to the fitted view. Screen, shutter and placement stay."
        }
        _ => return,
    };
    variant["description"] = text.into();
    if name == "in_composite" {
        let names = shot_edit_names()
            .map(|name| camel_to_snake(&name))
            .collect::<Vec<_>>();
        variant["properties"]["operation"] = serde_json::json!({
            "type": "object",
            "description": "One other entry of this list, written the same way, for example {\"op\":\"split_clip\",\"clip\":4,\"at\":30}.",
            "properties": {"op": {"enum": names}},
            "required": ["op"],
        });
    }
}

/// `AddTrack` exposes the clip type but accepts only empty tracks. No raw
/// plan can supply a recording's measured sample count.
pub(crate) fn restrict_clip_inputs(definitions: &mut Value) {
    if let Some(kinds) = definitions
        .get_mut("ClipContent")
        .and_then(|clip| clip.get_mut("oneOf"))
        .and_then(Value::as_array_mut)
    {
        kinds.retain(|kind| kind["properties"].get("sample_audio").is_none());
    }
}

/// The definitions a schema refers to, directly or through one another. The
/// whole set is some 25 KB, most of it for other operations.
pub(crate) fn used_definitions(schema: &Value, definitions: &Value) -> Value {
    fn names<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
        match value {
            Value::Object(fields) => {
                found.extend(
                    fields
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|reference| reference.strip_prefix("#/$defs/")),
                );
                fields.values().for_each(|value| names(value, found));
            }
            Value::Array(values) => values.iter().for_each(|value| names(value, found)),
            _ => {}
        }
    }
    let mut next = Vec::new();
    names(schema, &mut next);
    let mut used = serde_json::Map::new();
    while let Some(name) = next.pop() {
        if used.contains_key(name) {
            continue;
        }
        if let Some(definition) = definitions.get(name) {
            used.insert(name.to_owned(), definition.clone());
            names(definition, &mut next);
        }
    }
    Value::Object(used)
}

/// Every `Operation` variant, as spelled on the wire.
fn variant_names() -> Vec<String> {
    let root = serde_json::to_value(schemars::schema_for!(Operation))
        .expect("schemars Operation output must serialize");
    root["oneOf"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|variant| variant["properties"].as_object()?.keys().next().cloned())
        .collect()
}

#[allow(clippy::too_many_lines)]
fn operation_tool(
    variant_schema: &Value,
    definitions: Option<&Value>,
) -> Result<OperationToolDefinition, SchemaError> {
    let properties = variant_schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or(SchemaError::InvalidVariant)?;
    if properties.len() != 1 {
        return Err(SchemaError::InvalidVariant);
    }
    let (variant, input) = properties
        .iter()
        .next()
        .ok_or(SchemaError::InvalidVariant)?;
    let input = input
        .as_object()
        .cloned()
        .ok_or_else(|| SchemaError::InvalidInput(variant.clone()))?;
    let mut operation_schema = Value::Object(input);
    if variant == "InComposite" {
        describe_shot_edit(&mut operation_schema);
    } else if variant == "AddModelClip" {
        operation_schema["properties"]["effects"]["description"] = model_documentation().into();
    } else if variant == "AddParticleClip" {
        operation_schema["properties"]["effects"]["description"] = particle_documentation().into();
    }
    let mut revisioned_input = serde_json::Map::from_iter([
        ("type".to_owned(), Value::String("object".to_owned())),
        ("allOf".to_owned(), Value::Array(vec![operation_schema])),
        (
            "properties".to_owned(),
            serde_json::json!({
                "expected_revision": {
                    "type": "integer",
                    "format": "uint64",
                    "minimum": 0,
                    "description": "Exact revision returned by get_timeline_state before planning this edit."
                }
            }),
        ),
        (
            "required".to_owned(),
            serde_json::json!(["expected_revision"]),
        ),
    ]);
    if let Some(definitions) = definitions {
        let definitions = used_definitions(&revisioned_input["allOf"], definitions);
        revisioned_input.insert("$defs".to_owned(), definitions);
    }
    let input = revisioned_input;
    let name = camel_to_snake(variant);
    let annotations = ToolAnnotations::new()
        .read_only(false)
        // IN2 §6 rule 5: the broker gate covers every destructive
        // `Operation` variants, so every generated tool that raises a
        // confirmation must advertise the hint. Without the three names added
        // here, `remove_bin`, `remove_string_out` and `remove_sync_group`
        // would raise a confirmation while advertising `destructiveHint:
        // false` — a fourth disagreeing population. `destructiveHint` goes
        // 12 -> 15 across the registry. `remove_composite` is destructive in the
        // same way, and `in_composite` is whenever the edit it holds is.
        .destructive(matches!(
            name.as_str(),
            "delete_clip"
                | "ripple_delete_clip"
                | "remove_track"
                | "remove_bin"
                | "remove_string_out"
                | "remove_sync_group"
                | "remove_audio_bus"
                | "remove_composite"
                | "in_composite"
                | "set_project_format"
        ))
        .idempotent(matches!(
            name.as_str(),
            "set_clip_audio"
                | "set_clip_gain_envelope"
                | "set_track_mix"
                | "set_track_automation"
                | "set_effect_keyframes"
                | "upsert_audio_bus"
                | "set_audio_master"
                | "set_pan_law"
                | "set_project_format"
        ))
        .open_world(false);
    let opening_clause = match variant.as_str() {
        "SetTrackAutomation" => format!(
            ", where parameter is exactly one of {} or {} and the required curve replaces the track's whole ride in project frames: null is the only clear, and an omitted curve is an error, never a silent clear",
            TRACK_AUTOMATION_PARAMETERS[0], TRACK_AUTOMATION_PARAMETERS[1],
        ),
        "SetClipGainEnvelope" => ", where the required curve replaces this clip's whole gain envelope in clip-local frames: null is the only clear, and an omitted curve is an error, never a silent clear".to_owned(),
        // MO1 review F6: the copy semantics agents must not guess.
        "CopyClipAttributes" => ", where every copied effect's values, enabled flag, and enable curve are replaced wholesale while its keyframes ride along only when include_keyframes is set; the target clip's own enabled flag and enable curve are never touched".to_owned(),
        "SlipClip" => ", changing the source In (new_source_in in source frames) without moving the clip on the timeline".to_owned(),
        "RollEdit" => ", where `to` is the new timeline frame of a shared cut on one track (for a split edit, roll sound before picture for a J-cut or after it for an L-cut)".to_owned(),
        "SlideClip" => ", where `to` is the new timeline start and both neighbors resize to preserve the outer cuts and the source range of the middle clip".to_owned(),
        // The first sentence is what search shows, so it says what a composite
        // shot is.
        "AddComposite" => ", creating an empty composite shot: a named nested timeline that clips can show, like a compound clip".to_owned(),
        "SetTemplateFields" => ", choosing and naming the title texts, solid colors and shape colors people can change in copies of a composite shot".to_owned(),
        "RemoveComposite" => ", deleting a composite shot and everything inside it".to_owned(),
        "AddCompositeClip" => ", placing a composite shot on a track as one clip".to_owned(),
        "MakeComposite" => ", grouping clips into a new composite shot and showing the shot in their place".to_owned(),
        "BreakComposite" => ", replacing a composite shot's clip with copies of its contents".to_owned(),
        "InComposite" => ", editing inside a composite shot with one ordinary operation".to_owned(),
        "SetClipTrackMatte" => ", giving a clip the shape of another video track: a track matte, such as footage showing through title letters. A null matte is the only clear, and an omitted one is an error".to_owned(),
        "SetProjectFormat" => ", setting the project's picture size and frame rate".to_owned(),
        "SetClipTimeRemap" => ", changing a clip's speed over time: a speed ramp, freeze or reverse inside one clip".to_owned(),
        "TrimRemappedClip" => ", moving the ends of a clip that has a speed curve".to_owned(),
        "SetClipParent" => ", making a clip follow another one, so that it moves, turns and scales with it: layer parenting. A null parent is the only clear".to_owned(),
        "AddShapeClip" => ", drawing a rectangle, rounded rectangle, ellipse, line, arrow or polygon on a video track".to_owned(),
        "SetShapeKind" => ", changing what a shape clip draws while its size and look stay".to_owned(),
        "AddModelClip" => ", placing an imported GLB 3D model on a video track".to_owned(),
        "SetModelScreen" => ", showing a composite shot on a surface of a 3D model, such as footage on a monitor screen. A null screen is the only clear, and an omitted one is an error".to_owned(),
        "SetModelCamera" => ", viewing a 3D model through a camera from its GLB file or one matched to footage. A null camera is the only clear, and an omitted one is an error".to_owned(),
        "AddParticleClip" => ", adding particles (dust, sparks, snow, confetti or embers) from a point or line emitter on a video track".to_owned(),
        _ => String::new(),
    };
    let mut description = format!(
        "Apply Operation::{variant} to the live timeline only at expected_revision from get_timeline_state{opening_clause}. All frame values are exact integers."
    );
    if matches!(
        variant.as_str(),
        "AddEffect"
            | "InsertEffect"
            | "SetEffectParam"
            | "SetEffectKeyframes"
            | "ClearEffectKeyframes"
    ) {
        write!(description, " {}", effect_documentation())
            .expect("writing effect documentation to a String cannot fail");
    }
    if matches!(variant.as_str(), "AddTitle" | "SetTitleParam") {
        description.push_str(" Titles are video-track clips, so move, trim, split, ripple, link, and undo apply normally. Parameters: ");
        for (index, parameter) in TITLE_PARAMETER_DESCRIPTORS.iter().enumerate() {
            if index != 0 {
                description.push_str(", ");
            }
            description.push_str(parameter.name);
        }
        description.push_str(". Use alignment (left, center or right) for each line's horizontal anchor and position for vertical placement. words_revealed counts whole words (256 shows all). Reveal keys override the count. letter_spacing is thousandths of the font size, -200..=1000; its keys override it.");
    }
    if matches!(variant.as_str(), "AddTransition" | "RemoveTransition") {
        write!(description, " {}", transition_documentation())
            .expect("writing transition documentation to a String cannot fail");
    }
    match variant.as_str() {
        "RelinkAsset" => description.push_str(
            " This operation is intentionally not exposed as a generated tool; use relink_media so the media layer probes and hashes the replacement before Core applies it.",
        ),
        "AddLutAsset" => description.push_str(
            " This operation is intentionally not exposed as a generated tool; use import_lut_asset so the media layer parses, hashes, and stores the .cube bytes before Core registers the record.",
        ),
        "InsertEffect" => description.push_str(
            " The positional sibling of AddEffect: index may equal the current effect count, which appends. Managed colour nodes must stay in non-decreasing stage order (technical_lut, then primary_correction/color_wheels/color_curves, then creative_look); a violating index is rejected, never reordered. Prefer plan_technical_lut or plan_creative_look, which compute a legal index for you.",
        ),
        "RemoveLutAsset" => description.push_str(
            " Removes one project LUT asset record. It is rejected while any effect still references the id, including a bypassed node and a Hold keyframe value, and it never deletes the content-addressed store file.",
        ),
        "SetAssetColorDescription" => description.push_str(
            " Source colour overrides must provide the complete typed colour description, nonzero confidence, and user_override provenance. The operation is revision-gated and undoable.",
        ),
        "SetColorContext" => description.push_str(
            " Replaces the project working, monitoring, and delivery colour context as one journaled, undoable edit. Use the current managed SDR context to reset an incompatible legacy or future target explicitly; loading a project never performs this rewrite silently.",
        ),
        "RippleDeleteClip" | "RippleInsertGap" => description.push_str(
            " Ripple shifts the edited track and every other sync-locked track. Unlocked tracks remain fixed. Project markers at or after the ripple point always shift regardless of track sync locks. The delete ripple point is the removed clip's pre-edit end; insert uses its explicit at frame. Only clips starting at or after that point shift, and a straddling clip remains unchanged.",
        ),
        "SetTrackSyncLock" => description.push_str(
            " Sync lock is enabled by default. Disable it only when a track should run free during ripple edits on other tracks.",
        ),
        "SetTrackMix" => description.push_str(
            " gain_tenth_db is an integer number of tenths of a decibel in -600..=120; pan_percent is an integer in -100..=100; -100 is hard left and 100 is hard right. How a position becomes per-channel gains is a document-level setting, set_pan_law: under the default balance law 0 is an exact identity, and under constant_power 0 is -3.01 dB on both channels. mute silences the track everywhere including ducking sidechains; any solo silences every non-solo track. The operation replaces all four values; sending neutral values removes the track's entry.",
        ),
        "SetTrackAutomation" => {
            write!(
                description,
                " parameter is spelled exactly as the set_track_mix field the curve parks on: {} values are integer tenths of a decibel in -600..=120 and {} values are integer percent in -100..=100, hard left to hard right. Keyframes must be non-negative, strictly ordered, and inside the project duration. Outgoing interpolation accepts hold, linear, ease_in, ease_out, ease_in_out or bezier with x1, y1, x2, y2 in 0..255. While a curve exists it replaces the matching set_track_mix scalar, which becomes the parked value the track returns to when the curve is cleared; set_track_mix keeps both curves, so nudging a fader never deletes a ride, and clearing the last curve on an otherwise neutral track removes the entry. Read the current curves from get_timeline_state, which spells them gain_curve:[at:value:Interp,...] and pan_curve:[...] in the track's mix= suffix.",
                TRACK_AUTOMATION_PARAMETERS[0],
                TRACK_AUTOMATION_PARAMETERS[1],
            )
            .expect("writing track automation documentation to a String cannot fail");
        }
        "SetClipGainEnvelope" => description.push_str(
            " Clip-local frames are counted from the clip's own start. Values are integer tenths of a decibel in -600..=120; keyframes must be non-negative, strictly ordered, and inside the clip's project duration. Outgoing interpolation accepts hold, linear, ease_in, ease_out, ease_in_out or bezier with x1, y1, x2, y2 in 0..255. While an envelope exists it replaces set_clip_audio's gain_tenth_db, which becomes the parked value, so the two never multiply; the clip's fades and any transition audio ramp still compose on top. Title and freeze clips carry no audio and are rejected. Read the current envelope from get_timeline_state, which spells it envelope:[at:value:Interp,...] in the clip's audio= suffix.",
        ),
        "LinkClips" | "UnlinkClips" => {
            description.push_str(
                " Edit linked clips together in one plan unless making a deliberate split edit with roll_edit. Keep the links in either case.",
            );
            if variant == "LinkClips" {
                description.push_str(
                    " A video-track clip linked to an audio-track clip of the same asset becomes picture_only: the sound is heard once, from the audio track, and stays there after unlinking or deleting the audio clip.",
                );
            }
        }
        "PatchedThreePointEdit" => description.push_str(
            " With both routes the sound plays from the audio track. With no audio route the picture arrives without its sound.",
        ),
        "UpsertBin" | "RemoveBin" | "SetAssetBin" => description.push_str(
            " Bins are hierarchical project metadata. An asset can belong to at most one bin; removing a bin moves its assets back to the unfiled root and rejects bins that still have children.",
        ),
        "UpsertStringOut" | "RemoveStringOut" => description.push_str(
            " A string-out is an ordered set of labeled, exact source-frame selects and does not mutate the timeline.",
        ),
        "UpsertSyncGroup" | "RemoveSyncGroup" => description.push_str(
            " A sync group requires at least two distinct assets with named angles and exact frame offsets relative to group zero. This is reusable multicam foundation metadata.",
        ),
        "ThreePointEdit" => description.push_str(
            " Mark exactly three of source_in, source_out, timeline_in, and timeline_out; the fourth boundary is derived with exact frame-rate mapping. Insert opens time on the target and sync-locked tracks. Overwrite replaces only the selected target-track range.",
        ),
        "SlipClip" => description.push_str(
            " Check the proposed duration before committing, since source boundaries can round differently at mixed frame rates.",
        ),
        "RollEdit" => description.push_str(
            " The clips must touch. To roll a linked cut, add the same delta to the cut on each track in one plan.",
        ),
        "SlideClip" => description.push_str(
            " Both neighbors must touch the clip.",
        ),
        "ReplaceClip" => description.push_str(
            " The replacement source must map to the clip's exact current project duration. Timeline placement, clip id, effects, audio shaping, links, and transition metadata are preserved.",
        ),
        "FitToFill" => description.push_str(
            " Finds an exact integer speed from 10% through 1000% for the replacement source to occupy the clip's current timeline slot. It rejects unrepresentable fits instead of drifting a boundary.",
        ),
        "AddMarker" | "MoveMarker" | "RemoveMarker" | "SetMarkerParam" => description.push_str(
            " Markers are non-destructive editorial suggestions and are preferred when reviewing footage.",
        ),
        "SetClipAudio" => description.push_str(
            " gain_tenth_db is an integer number of tenths of a decibel in -600..=120. Fade values are non-negative project frames whose sum cannot exceed the clip duration. Fade-out anchors to the clip's project end. Gain and clip fades compose multiplicatively with transition audio ramps.",
        ),
        "UpsertAudioBus" | "RemoveAudioBus" => description.push_str(
            " Audio buses route each track to at most one bus and carry an ordered effect chain. Each bus also carries a post-effects fader, gain_tenth_db, in tenths of a decibel in -600..=120. Bus effects must use one of audio_gain, audio_eq, audio_compressor, audio_ducking, audio_limiter, audio_parametric_eq, audio_gate, or audio_true_peak_limiter. Prefer audio_parametric_eq (high-pass, low and high shelves, four peaking bands), audio_compressor (peak or RMS detection, soft knee, lookahead), audio_gate, and audio_true_peak_limiter, whose true_peak mode measures the inter-sample peak with a 4x oversampled detector. audio_eq and audio_limiter are legacy fixed-crossover and hard-clamp nodes kept for existing projects; do not add them to a new chain. Every node takes bypass, 0 or 1; bypass, detector and true_peak accept only hold keyframes. The nodes of one chain may declare at most 20 ms of lookahead_milliseconds in total, and that parameter cannot be keyframed at all. Every other numeric control supports the same fixed-point keyframe curves as clip effects, on project frames; frequency and Q interpolate linearly in their integer unit, not logarithmically. Ducking reads the listed sidechain tracks before bus processing. Unrouted tracks feed the master directly.",
        ),
        "SetAudioMaster" => description.push_str(
            " The master chain sits after the bus sum: master gain, then the effects in order, then the single hard clamp to -1.0..=1.0. gain_tenth_db is an integer number of tenths of a decibel in -600..=120. The same audio effect names, ranges, curves, keyframe rules and 20 ms lookahead budget apply as on a bus, except audio_ducking, which has no sidechain at master and is rejected. The operation replaces the whole master chain; sending a zero gain and an empty effect list removes it.",
        ),
        "SetPanLaw" => description.push_str(
            " The pan law decides how each track's pan_percent becomes per-channel gains. balance is the default and leaves centre an exact identity, so a centred document renders bit-identically. constant_power places centre at -3.01 dB on both channels and keeps L^2 + R^2 equal to 1 at every position; switching to it changes the output of every panned and centred track. A one-channel output device applies no pan under either law, and channels beyond the first two take the unpanned gain. The law is a document-level setting; there is no per-track override.",
        ),
        "SetEffectKeyframes" => description.push_str(
            " The curve uses clip-local integer frame offsets and fixed-point parameter values. Order keys strictly by frame and keep values within the parameter range. Clip effects may keep keys outside the clip. Copy the curve's motion field from get_clip_info to retain auto-fit, or omit it to detach. Outgoing interpolation accepts hold, linear, ease_in, ease_out, ease_in_out or bezier with x1, y1, x2, y2 in 0..255.",
        ),
        "SetTitleRevealCurve" => description.push_str(
            " Titles only. Key values count words shown from the first, 0..=256; a value past the last word shows the whole title. Frames are clip-local, strictly ordered, and may lie outside the clip. null clears the curve. plan_motion preset typewriter writes this for you.",
        ),
        "SetTitleAnimation" => description.push_str(&title_animation_documentation()),
        "ClearEffectKeyframes" => description.push_str(
            " Removes automation from one registered parameter and restores its static parameter value.",
        ),
        "AddFreezeFrame" => description.push_str(
            " Freeze clips hold one source frame from a real video-capable asset for a project-frame duration. They are video-track clips and remain silent.",
        ),
        "SetClipSpeed" => description.push_str(
            " speed_percent is an integer percentage in 10..=1000; 100 is real time. Speed scales the media clip's effective source rate, so 50 doubles its project duration and 200 halves it. The operation fails if the new duration would overlap a later clip - ripple-insert a gap first when slowing a clip down. Audio is muted at any speed other than 100. Titles, freeze frames, adjustments and solids have no speed.",
        ),
        // MO2 R8: the load-bearing rules first; the equations live in the
        // design, not in every request.
        "SetClipBlendMode" => description.push_str(
            " blend_mode (normal, multiply, screen, overlay, darken, lighten, add) combines the clip's visual layer with the composite of lower tracks in scene-linear working space; normal is the default. Audio-only clips ignore it.",
        ),
        "AddAdjustmentClip" => description.push_str(
            " An adjustment layer has no asset and no audio; its effects (the add_effect vocabulary) grade the composite of strictly lower tracks over a positive project-frame duration on a video track. chroma_key and the fade_from_black/fade_from_white transitions are refused on it.",
        ),
        "AddSolidClip" => description.push_str(
            " A solid is an opaque fill of display sRGB bytes with no asset and no audio over a positive project-frame duration on a video track; effects, transitions, blend and enable apply as on any clip.",
        ),
        "SetSolidColor" => description.push_str(" Only solid clips accept it."),
        "AddComposite" => description.push_str(
            " composite is an unused id, 1 or higher; get_timeline_state lists the ones in use. The shot takes this timeline's frame rate and size. Fill it with in_composite and show it with add_composite_clip, all in one plan if you like.",
        ),
        "RenameComposite" => description.push_str(" Names are shown to the person; give the shot one they would recognise."),
        "SetTemplateFields" => description.push_str(
            " fields is \"all\", the default, for every title, solid and shape, or {\"selected\":[{\"clip\":3,\"name\":\"Speaker\"}]} for a complete replacement list in form order. A shape's field is its fill color, or its outline color with outline true. A line has one field, its color, without outline. An empty list allows no changes. Clip ids are those get_composite_shot reports. Names are shown to the person and must differ. The layers themselves do not change and stay editable; plan_graphic_copy refuses the ones left out, and copies keep the list.",
        ),
        "RemoveComposite" => description.push_str(
            " Refused while any clip shows the shot, on the main timeline or in another shot; delete those clips first.",
        ),
        "AddCompositeClip" => description.push_str(
            " source is counted in the shot's own frames and may run past its contents, where nothing is shown. On a video track the clip shows the picture; on an audio track it plays the sound, so a shot with both needs a clip on each, joined with link_clips. The clip takes effects, transitions, speed, enable, blend and audio shaping like footage. To nest a shot in another, wrap this operation in in_composite. A shot cannot contain itself, and nesting stops at 8 deep.",
        ),
        "MakeComposite" => description.push_str(
            " composite is an unused id, 1 or higher. The clips must be on the timeline the operation is applied to; list a linked picture and sound together. They keep their ids, order, effects and timing relative to each other, and the picture and mix do not change. Inside the shot, frames count from its first clip.",
        ),
        "BreakComposite" => description.push_str(
            " List the shot's picture and sound clips together. The copies get new clip ids and the shot itself stays in the project. Refused, with the reason, when the clip has effects, fades, speed or other changes the copies could not reproduce.",
        ),
        "InComposite" => description.push_str(
            " operation is written exactly as it would be on its own, and is held to the same rules. Frames are the shot's own, and track and clip ids are those get_composite_shot reports. The change shows everywhere the shot is used. For several edits, prepare one plan with one in_composite per edit.",
        ),
        // MO5: what the shape is, then what else on the timeline changes.
        "SetClipTrackMatte" => description.push_str(
            " matte.track is another video track of the same timeline. At each frame the clip shows where that track's picture is opaque (channel alpha, the default) or bright (luma), or the opposite with invert. The track's own effects, transform, keys and mask count. Where the track is empty the clip is hidden, or whole when inverted. The track is not drawn on its own while a visible clip uses it; its sound still plays. A track cannot shape itself, directly or through other mattes, and cannot be removed while in use.",
        ),
        "SetProjectFormat" => description.push_str(
            " get_timeline_state shows the current size and fps. Send both, repeating the one that stays. Sides are even, from 16 to 8192. Composite shots that had the old size follow; others keep theirs, and so do shots seen only on model screens. Positions and scales stay the same share of the frame. Footage is stretched over a frame of another shape unless keep_shapes is true, which crops it. preview.size_change of the prepared plan lists the clips this stretches or crops, the layers that move, and what to check afterwards. The rate changes only while the project has no clips, markers, motion tracks or synced cameras. The person is asked before the format of a project with clips changes.",
        ),
        // MO4: what the numbers mean, then what else changes.
        "SetClipTimeRemap" => description.push_str(
            " plan_speed_ramp writes this for a slow-down around one moment. Each point's at is a frame of the clip, counted from its start, and its value is a place in the source in thousandths of a source frame. A steeper line plays faster, a flat one holds a frame and a falling one plays backwards. The clip lasts duration frames and must fit before the next clip. sampling blend mixes neighbouring frames of a recording. The sound is muted throughout. The curve replaces speed_percent; set_clip_speed takes it away again.",
        ),
        "TrimRemappedClip" => description.push_str(
            " start and end are frames counted from the clip's present start, so a negative start shows more before it. Every frame that stays shows the same picture. trim_clip is for clips without a speed curve.",
        ),
        "SetClipParent" => description.push_str(
            " parent is a clip on a video track of the same timeline. Only its transform is inherited, not its opacity, switch or transition, and it is read at the frame shown, also outside the parent's own range. keep_at is a timeline frame at which the clip stays where it is on screen; a fixed offset is stored and the clip's own values and keys stay as they are. With a null keep_at any offset is dropped, and the clip may jump. Send both fields every time. A clip cannot follow itself, directly or through others, and at most 16 parents follow one another. A clip that others follow cannot be deleted: first clear their parents. preview.out_of_step of a prepared plan names layers that it moves in time against a parent with keys. For a parent without a picture, use a solid clip with an opacity effect at 0.",
        ),
        "AddShapeClip" => {
            description.push_str(
                " duration is in project frames. shape is \"rectangle\", \"ellipse\", {\"line\":{\"start\":\"flat\",\"end\":\"arrow\"}} or {\"polygon\":{\"sides\":6}}. Line ends are flat, round or arrow; polygons have 3 to 12 sides. The look is the clip's one shape effect, which takes keys like any other and is added when effects leaves it out. Its parameters: ",
            );
            description.push_str(&shape_documentation());
            description.push_str(
                ". Lengths are shares of the frame's shorter side, 10000 for the whole side. Colors are display sRGB bytes. The corner radius rounds rectangles and polygons. An outline lies inside the edge. drawn_basis_points is how much of the outline is there, clockwise from the top or the top left. A line runs left to right for its width, with the outline's width as its thickness and the outline's color; it has no height or fill. Key drawn_basis_points from 0 to 10000 for a line that draws itself, with the arrow head at its tip. Place, turn and scale with a transform effect: an arrow from A to B is centred between them and turned with rotation_centidegrees. A shape works as a track matte. Effects, blend, transitions and enable apply as on any clip.",
            );
        }
        "SetShapeKind" => description.push_str(
            " Only shape clips accept it. shape is written as in add_shape_clip. Change size, corner radius, colors, outline and how much of it is drawn with set_effect_param or keys on the clip's shape effect, which cannot be removed or turned off.",
        ),
        "SetModelScreen" => description.push_str(
            " clip is a model clip. part is an exact key from get_model_parts, and shot is a composite shot. When its parts are not inspected, call import_model with model_asset first. The picture fills the surface and follows the model. It has no sound: place the shot on an audio track for that. It starts at the shot's first frame with the model clip, and the surface is black once the shot ends. A model clip has one screen, and null gives the surface its own material back. A shot cannot show itself, directly or through others.",
        ),
        "SetModelCamera" => description.push_str(
            " clip is a model clip. {\"file\":{\"key\":\"...\"}} takes an exact key from get_model_cameras and follows that camera's own animation. {\"matched\":{...}} is a still camera: lens_um is micrometres on a 24 mm high sensor, 10000 to 300000. Angles are thousandths of a degree: tilt -85000 to 85000, yaw -45000 to 45000, roll -180000 to 180000. center_x_ppm and center_y_ppm place the optical centre in millionths of the frame from top left, -8000000 to 9000000, with 500000 in the middle. plan_camera_match works it out from lines in the picture. Null returns to the fitted view. The model effect's position, scale, rotation and light still apply, but lens_mm does not, and a matched camera also replaces the floor's tilt. Screen, floor and model_shutter are kept.",
        ),
        _ => {}
    }
    let tool =
        Tool::new(name, Cow::Owned(description), Arc::new(input)).with_annotations(annotations);
    Ok(OperationToolDefinition {
        variant: variant.clone(),
        tool,
    })
}

/// What the names and ranges of a picture effect leave out.
fn picture_effect_note(name: &str) -> Option<&'static str> {
    match name {
        kinewright_core::GAUSSIAN_BLUR_EFFECT_NAME => Some(
            "lengths are basis points of picture height; edge_token 0 repeats the edge, 1 fades it out",
        ),
        kinewright_core::GLOW_EFFECT_NAME => Some("threshold is display brightness"),
        kinewright_core::DROP_SHADOW_EFFECT_NAME => {
            Some("angle is clockwise from up; falls from what crop, mask and matte leave")
        }
        kinewright_core::MODEL_FLOOR_EFFECT => Some(
            "only on model clips; a soft shadow on a floor under the model; height is from its lowest point in basis points of its radius; positive tilt raises the far side towards the camera",
        ),
        kinewright_core::MODEL_SHUTTER_EFFECT => Some(
            "only on model clips; motion blur of the model and its camera; 180 is a normal film shutter",
        ),
        _ => None,
    }
}

fn effect_documentation() -> String {
    let mut documentation = String::from("Supported effects: ");
    for (effect_index, effect) in EFFECT_DESCRIPTORS.iter().enumerate() {
        if effect_index != 0 {
            documentation.push_str("; ");
        }
        write!(documentation, "{}(", effect.name)
            .expect("writing effect documentation to a String cannot fail");
        if effect.name == kinewright_core::MODEL_EFFECT {
            documentation
                .push_str("only on model clips, see add_model_clip for controls and ranges");
        } else if effect.name == kinewright_core::PARTICLE_EFFECT {
            documentation
                .push_str("only on particle clips, see add_particle_clip for controls and ranges");
        } else if effect.name == COLOR_CURVES_EFFECT_NAME {
            documentation.push_str(&color_curves_pattern_documentation());
        } else if is_lut_color_node(effect.name) {
            documentation.push_str(&lut_node_pattern_documentation(effect.parameters));
        } else {
            let parametric_eq = effect.name == PARAMETRIC_EQ_EFFECT_NAME;
            for (parameter_index, parameter) in effect
                .parameters
                .iter()
                .filter(|parameter| {
                    let summarised = is_matte_parameter(parameter.name)
                        || is_mask_window_parameter(parameter)
                        || (parametric_eq && is_parametric_eq_band_parameter(parameter.name))
                        || is_noise_profile_parameter(parameter.name);
                    !summarised
                })
                .enumerate()
            {
                if parameter_index != 0 {
                    documentation.push_str(", ");
                }
                write!(
                    documentation,
                    "{}={}..={}, neutral {}",
                    parameter.name, parameter.min, parameter.max, parameter.neutral
                )
                .expect("writing effect documentation to a String cannot fail");
            }
        }
        // CC5 §2.2, normative: one shared legend per matte-capable kind.
        if is_matte_capable_color_node(effect.name) {
            documentation.push_str("; ");
            documentation.push_str(&matte_pattern_documentation());
        }
        if effect.name == "mask" {
            documentation.push_str(MASK_WINDOW_DOCUMENTATION);
        }
        if effect.name == "corner_pin" {
            documentation.push_str(
                ". Coordinates start at the top left. 200000 spans the layer width or height. Keep the four corners convex. The pin precedes the layer transform.",
            );
        }
        if effect.name == "chroma_key" {
            documentation.push_str(SCREEN_KEY_DOCUMENTATION);
        }
        if effect.name == PARAMETRIC_EQ_EFFECT_NAME {
            documentation.push_str("; ");
            documentation.push_str(&audio_parametric_eq_pattern_documentation(
                effect.parameters,
            ));
        }
        if effect.name == DENOISE_EFFECT_NAME {
            documentation.push_str("; ");
            documentation.push_str(&noise_profile_pattern_documentation(effect.parameters));
        }
        if let Some(note) = picture_effect_note(effect.name) {
            documentation.push_str("; ");
            documentation.push_str(note);
        }
        documentation.push(')');
        if kinewright_core::effect_compatibility_stage(effect.name).is_some() {
            documentation
                .push_str(" [legacy - outside CC1 managed conformance; prefer primary_correction]");
        }
    }
    documentation.push_str(
        ". cube_lut additionally requires parameters.path as a non-empty text path to a 3D .cube file; intensity_percent remains integer-automatable.",
    );
    documentation
}

// Both get_capability and Studio expose the field schema. Search only publishes
// the first sentence of the tool description.
fn control_ranges(effect: &str) -> String {
    kinewright_core::effect_descriptor(effect)
        .expect("the effect is registered")
        .parameters
        .iter()
        .map(|p| format!("{} {} to {}", p.name, p.min, p.max))
        .collect::<Vec<_>>()
        .join(", ")
}

fn model_documentation() -> String {
    let ranges = control_ranges(kinewright_core::MODEL_EFFECT);
    format!(
        "Use the id from import_model as model_asset. Omit effects for defaults or supply one enabled model effect. \
         Read its id with get_timeline_state. Use set_effect_param or set_effect_keyframes at clip-local frames. \
         Integer ranges are {ranges}. Position starts at top left, 10000 spans the width or height. \
         Scale 10000 is the initial fit. Lens uses millimetres. Rotation and light angles use tenths of a degree. \
         XYZ rotation is right-handed with the camera at +Z. Positive Z turns counterclockwise. \
         Light at zero faces the model, positive azimuth moves right, positive elevation moves up. \
         Light and surround at 10000 give full brightness. \
         For a floor shadow, add a model_floor effect. To show a shot on a surface, use set_model_screen. \
         For motion blur, add a model_shutter effect. For a camera from the file or matched to footage, use set_model_camera."
    )
}

fn particle_documentation() -> String {
    let ranges = control_ranges(kinewright_core::PARTICLE_EFFECT);
    format!(
        "Omit effects for preset defaults or supply one particles effect, e.g. [{{\"id\":1,\"name\":\"particles\",\"parameters\":{{\"amount\":500}}}}]. \
         The preset fills missing parameters. Sparks and embers start with Add blend. \
         Keep the particles effect enabled. Read its id with get_timeline_state. Edit with set_effect_param or set_effect_keyframes at clip-local frames. \
         Seed keys require \"interpolation\":\"hold\". All other controls support interpolation. \
         Integer ranges are {ranges}. Amount counts live particles. 10000 basis points is one full dimension. \
         x and y measure from the top left across frame width and height. Line width uses frame width (0 for a point). \
         Diameter (size), speed per second and downward gravity per second squared use the shorter side. \
         Direction runs clockwise from right. Spread is the full cone angle. Both use tenths of a degree. \
         RGB is sRGB. Shutter controls streaks (360 for a full frame)."
    )
}

/// The parameters of a shape's look, for the operation that adds one.
fn shape_documentation() -> String {
    let parameters = kinewright_core::effect_descriptor(kinewright_core::SHAPE_EFFECT)
        .map_or(&[][..], |effect| effect.parameters);
    (parameters.iter())
        .map(|parameter| {
            format!(
                "{} {} to {}, default {}",
                parameter.name, parameter.min, parameter.max, parameter.neutral
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

const MASK_WINDOW_DOCUMENTATION: &str = "; window_count=0..=4, neutral 0. 0 draws one shape. \
shape_token 1 rectangle, 2 ellipse, 3 closed cubic path. For a path, path_count=3..=12 (default 4). \
Each path{j}_x/y, path{j}_in_x/y and path{j}_out_x/y is a point or handle relative to the centre, \
j=0..path_count-1, -40000..=40000 with 10000 per half width or height. \
For one shape, mask_tx/ty use 1000000 units per picture width or height and mask_xx/xy/yx/yy/px/py use 62500 per unit. \
Each accepts -1000000..=1000000. The UV offset u from the centre maps to t+M u/(1+p.u). Defaults are xx=yy=62500 and all others 0. \
window_count 1 to 4 draws window{j}_* for j=0..=3 instead, with the suffixes, ranges and neutrals of matte_window{j}_*, \
joined by combine_token=0..=1, 0 union 1 intersection. They are refused while a mask has no windows, so set \
window_count first. invert turns the whole mask round. \
Only a clip's last enabled mask is drawn";

/// Which of a key's parameters belong to which way of keying.
const SCREEN_KEY_DOCUMENTATION: &str = "; key_* is an 8-bit BT.709 colour. method_token 0 keys by distance \
from it with threshold, softness and spill. 1 takes a lit green, blue or red screen out with the screen_* \
parameters and suits every new key: set key_* to the screen's own colour in the picture. removal is how much \
screen light a pixel may hold before it is gone, softness the width of the edge, spill how much screen light \
is taken off the subject, balance the tint left there. Neither set touches the other's";

fn is_mask_window_parameter(parameter: &EffectParameterDescriptor) -> bool {
    parameter.uniform == EffectUniform::MaskWindow
}

/// The canonical CC3 curves effect name, kept local so the compact-description
/// special case is greppable from the schema module.
const COLOR_CURVES_EFFECT_NAME: &str = "color_curves";

/// A compact description of the four CC4 LUT-node controls (CC4 §8, M36).
///
/// Every bound is read from the Core descriptor so the summary cannot drift;
/// only `lut_asset_id`'s `0..=9007199254740991` range is replaced, because
/// enumerating it teaches an agent nothing it can act on.
fn lut_node_pattern_documentation(parameters: &[EffectParameterDescriptor]) -> String {
    let mut documentation = String::new();
    for (index, parameter) in parameters
        .iter()
        .filter(|parameter| !is_matte_parameter(parameter.name))
        .enumerate()
    {
        if index != 0 {
            documentation.push_str(", ");
        }
        if parameter.name == LUT_ASSET_ID_PARAMETER {
            documentation.push_str(
                "lut_asset_id (project LUT asset id; see list_look_assets, neutral 0 = unbound)",
            );
            continue;
        }
        write!(
            documentation,
            "{}={}..={}, neutral {}",
            parameter.name, parameter.min, parameter.max, parameter.neutral
        )
        .expect("writing effect documentation to a String cannot fail");
        if parameter.name == LUT_INPUT_ENCODING_PARAMETER {
            documentation.push_str(" (0 display709, 1 linear, 2 grade709)");
        }
    }
    documentation
}

/// The 48 CC5 matte parameters in one compact legend (CC5 §2.2, M36).
///
/// **Normative:** this must never enumerate the 32 `matte_window{j}_*`
/// parameters. Four matte-capable descriptors × 48 entries is several
/// kilobytes on every `AddEffect`/`SetEffectParam` tool description — the same
/// M36 runtime-efficiency argument that gave `color_curves` its pattern form.
///
/// Every bound is read from the Core descriptors so the legend cannot drift
/// from the values Core actually validates.
fn matte_pattern_documentation() -> String {
    let control = |name: &str| {
        matte_parameters()
            .iter()
            .find(|parameter| parameter.name == name)
            .map_or_else(
                || "?".to_owned(),
                |parameter| format!("{}..={}", parameter.min, parameter.max),
            )
    };
    let window = |suffix: &str| {
        matte_window_parameters(0)
            .and_then(|table| {
                table
                    .iter()
                    .find(|parameter| parameter.name.ends_with(suffix))
                    .map(|parameter| format!("{}..={}", parameter.min, parameter.max))
            })
            .unwrap_or_else(|| "?".to_owned())
    };
    let last_window = MATTE_WINDOW_LIMIT.saturating_sub(1);
    format!(
        "matte_* CC5 secondary, {MATTE_PARAMETER_COUNT} parameters: \
matte_enabled/matte_qualifier_enabled/matte_invert/matte_combine_token/matte_domain_token={token}, neutral 0, combine 0 union 1 intersection, domain 1 SDR skin only; \
matte_window_count={count}, neutral 0; \
matte_mix_basis_points={mix}, neutral {MATTE_MIX_BASIS_POINTS_MAX}; \
matte_hue_center_centidegrees={hue_center}, neutral 0; \
matte_hue_width_centidegrees and matte_hue_softness_centidegrees={hue_width}, width neutral {MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES} disables the hue leg; \
matte_saturation_ and matte_luma_ each with low/high/softness_basis_points={band}, neutral 0/{MATTE_MIX_BASIS_POINTS_MAX}/0; \
matte_window{{j}}_* for j=0..={last_window}: shape_token={shape}, 1 rect 2 ellipse, neutral 1; \
center_x/center_y_basis_points={centre}, neutral 5000; \
half_width/half_height_basis_points={half}, neutral 2500; \
rotation_centidegrees={rotation}, neutral 0; \
feather_basis_points={feather}, neutral 0; \
invert={token}, neutral 0. \
Prefer plan_secondary_correction, which accepts windows[] and qualifier{{}} and expands them; \
see inspect_grade_matte for measured coverage",
        token = control("matte_enabled"),
        count = control("matte_window_count"),
        mix = control("matte_mix_basis_points"),
        hue_center = control("matte_hue_center_centidegrees"),
        hue_width = control("matte_hue_width_centidegrees"),
        band = control("matte_saturation_low_basis_points"),
        shape = window("_shape_token"),
        centre = window("_center_x_basis_points"),
        half = window("_half_width_basis_points"),
        rotation = window("_rotation_centidegrees"),
        feather = window("_feather_basis_points"),
    )
}

/// The canonical AU2 parametric EQ effect name, kept local so the compact
/// description special case is greppable from the schema module.
const PARAMETRIC_EQ_EFFECT_NAME: &str = "audio_parametric_eq";

/// Whether a parameter name is one of `audio_parametric_eq`'s twelve peaking
/// band rows.
///
/// Deliberately exact — `band` followed by a band index in 1..=4 and an
/// underscore. A loose `starts_with("band")` would silently swallow a future
/// `bandwidth_hertz` or `band_solo`: the row would be dropped from the
/// enumeration *and* fall outside the pattern sentence, leaving a settable
/// parameter undocumented. A row this predicate rejects is simply enumerated.
fn is_parametric_eq_band_parameter(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("band") else {
        return false;
    };
    let mut characters = rest.chars();
    matches!(characters.next(), Some('1'..='4')) && characters.next() == Some('_')
}

/// A compact pattern description of the twelve `audio_parametric_eq` peaking
/// band parameters (AU2 §4.1, M36).
///
/// Four identical bands enumerated into each of the five effect tools is one
/// generating pattern written twenty times: the same M36 runtime-efficiency
/// argument that gave `color_curves` its pattern form and the CC5 matte its
/// shared legend. Every bound and neutral below is read from the Core
/// descriptor, so the sentence cannot drift from what Core validates.
fn audio_parametric_eq_pattern_documentation(parameters: &[EffectParameterDescriptor]) -> String {
    let band = |suffix: &str| {
        parameters
            .iter()
            .find(|parameter| {
                is_parametric_eq_band_parameter(parameter.name) && parameter.name.ends_with(suffix)
            })
            .map_or_else(
                || "?".to_owned(),
                |parameter| format!("{}..={}", parameter.min, parameter.max),
            )
    };
    let centres = parameters
        .iter()
        .filter(|parameter| {
            is_parametric_eq_band_parameter(parameter.name) && parameter.name.ends_with("_hertz")
        })
        .map(|parameter| parameter.neutral.to_string())
        .collect::<Vec<_>>();
    let band_count = centres.len();
    let neutral = |suffix: &str| {
        parameters
            .iter()
            .find(|parameter| {
                is_parametric_eq_band_parameter(parameter.name) && parameter.name.ends_with(suffix)
            })
            .map_or_else(|| "?".to_owned(), |parameter| parameter.neutral.to_string())
    };
    format!(
        "band{{i}}_hertz/band{{i}}_gain_tenth_db/band{{i}}_q_hundredths for i=1..={band_count}, \
one peaking band each: hertz={hertz}, neutral {centres} by band; gain_tenth_db={gain}, \
neutral {gain_neutral}; q_hundredths={q} hundredths of Q, neutral {q_neutral}",
        hertz = band("_hertz"),
        centres = centres.join("/"),
        gain = band("_gain_tenth_db"),
        gain_neutral = neutral("_gain_tenth_db"),
        q = band("_q_hundredths"),
        q_neutral = neutral("_q_hundredths"),
    )
}

/// The canonical AU5 denoise effect name, kept local so the compact
/// description special case is greppable from the schema module.
const DENOISE_EFFECT_NAME: &str = "audio_denoise";

/// A compact pattern description of `audio_denoise`'s 31 learned noise-floor
/// bands (AU5 §4.2 rule 78, M36).
///
/// **Normative:** this must never enumerate the `profile_band{nn}_tenth_db`
/// rows. `effect_documentation()` is spliced into five generated tools'
/// descriptions, and AU5 §0 R82 measured the cost: an enumerated profile row
/// is **48 B**, the 31 of them with their separators are **1 550 B**, and this
/// sentence with its separator is **175 B** — so the hatch turns a 2 133 B
/// growth per spliced tool into 758 B, saving 6 875 B over the five, on a
/// table an agent cannot usefully read row by row anyway. It is the same M36
/// runtime-efficiency argument that gave `color_curves` its pattern form and
/// the CC5 matte its shared legend. Here it is mandatory rather than
/// economical: the rows are written all-or-none by a measurement, never one at
/// a time by an agent reading their bounds.
///
/// Every bound, neutral and the band count below is read from the Core
/// descriptor, so the sentence cannot drift from AU5 §2.1's table.
fn noise_profile_pattern_documentation(parameters: &[EffectParameterDescriptor]) -> String {
    let bands = parameters
        .iter()
        .filter(|parameter| is_noise_profile_parameter(parameter.name))
        .collect::<Vec<_>>();
    let count = bands.len();
    let bounds = bands.first().map_or_else(
        || "?".to_owned(),
        |parameter| {
            format!(
                "{}..={}, neutral {}",
                parameter.min, parameter.max, parameter.neutral
            )
        },
    );
    let first = bands.first().map_or("?", |parameter| parameter.name);
    let last = bands.last().map_or("?", |parameter| parameter.name);
    let index = |name: &str| {
        name.trim_start_matches("profile_band")
            .trim_end_matches("_tenth_db")
            .to_owned()
    };
    format!(
        "profile_band{{{first_index}..{last_index}}}_tenth_db={bounds}, \
one per ISO third-octave centre 20 Hz..20 kHz low to high; write all {count} or none; \
learn them with plan_dialogue_repair",
        first_index = index(first),
        last_index = index(last),
    )
}

/// A compact pattern description of the 133 `color_curves` parameters.
///
/// Deliberately never enumerates the generated names: see CC3 §2.4 and the
/// tool-schema-bloat risk in CC3 §13.
fn color_curves_pattern_documentation() -> String {
    let curves = ColorCurveChannel::ALL
        .map(ColorCurveChannel::name)
        .join("|");
    let last_index = COLOR_CURVE_MAX_POINTS.saturating_sub(1);
    format!(
        "{{curve}}_point_count={COLOR_CURVE_MIN_POINTS}..={COLOR_CURVE_MAX_POINTS}, neutral {COLOR_CURVE_MIN_POINTS} for curve in {curves}; \
{{curve}}_x{{j}}/{{curve}}_y{{j}} for j=0..={last_index} in {COLOR_CURVE_COORDINATE_MIN}..={COLOR_CURVE_COORDINATE_MAX} basis points of the grade709 range, \
neutral 0 at j=0 and {COLOR_CURVE_WHITE_BASIS_POINTS} otherwise; x must strictly increase over j<point_count and points at j>=point_count are ignored; \
bypass=0..=1, neutral 0. Prefer plan_color_curves, which accepts [[x, y], ...] lists and expands them"
    )
}

/// The rules of a text move and the ready-made ones, as Core has them.
fn title_animation_documentation() -> String {
    let mut out = String::from(
        " Titles only. Sets one of entrance, exit and letter_spacing; null removes it. A move plays the text one unit (letter, word or line) after another. An entrance starts with the clip and an exit ends with it, through trims and new words, and both play faster when they do not fit. offsets say where a unit comes from or goes to: x and y in hundredths of the font size, down is positive. An exit plays easing backwards. Limits:",
    );
    for (name, range) in TEXT_MOVE_LIMITS {
        let _ = write!(out, " {name}={}..={},", range.start(), range.end());
    }
    out.pop();
    out.push_str(
        ". Offsets left out are 100 for scale_percent and opacity_percent and 0 for the rest. Ready-made entrances at 30 fps, as unit, delay_hundredths, length_frames, offsets, easing (scale the two times for other rates; for an exit negate x, y and rotation):",
    );
    let fps = Rational::new(30, 1).unwrap_or_default();
    for preset in TextMovePreset::ALL {
        let ready = preset.entrance(fps);
        let json = |value: Result<String, _>| value.unwrap_or_default();
        let _ = write!(
            out,
            " {} {} {} {} {} {};",
            preset.name(),
            json(serde_json::to_string(&ready.unit)),
            ready.delay_hundredths,
            ready.length_frames,
            json(serde_json::to_string(&ready.offsets)),
            json(serde_json::to_string(&ready.easing)),
        );
    }
    out.pop();
    out.push('.');
    out
}

fn transition_documentation() -> String {
    let mut documentation = String::from("Supported transitions: ");
    for (index, transition) in TRANSITION_DESCRIPTORS.iter().enumerate() {
        if index != 0 {
            documentation.push_str("; ");
        }
        write!(
            documentation,
            "{}: {}",
            transition.name, transition.description
        )
        .expect("writing transition documentation to a String cannot fail");
    }
    documentation.push_str(
        ". Duration is a positive integer number of project frames no longer than the clip; one frame is fully visible. Every transition also ramps the clip's audio gain from silence to full across the same window.",
    );
    documentation
}

fn camel_to_snake(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 4);
    for (index, character) in value.chars().enumerate() {
        if character.is_uppercase() && index != 0 {
            output.push('_');
        }
        output.extend(character.to_lowercase());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{AssetId, ClipId, TimeCode, TrackId};

    #[test]
    fn the_text_move_tool_states_every_limit_and_default() {
        let tools = operation_tools().unwrap();
        let definition = tools
            .iter()
            .find(|definition| definition.tool.name == "set_title_animation")
            .unwrap();
        let description = definition.tool.description.as_deref().unwrap();
        for limit in [
            "delay_hundredths=0..=10000",
            "length_frames=1..=10000",
            "x_hundredths=-2000..=2000",
            "y_hundredths=-2000..=2000",
            "scale_percent=0..=1000",
            "rotation_centidegrees=-72000..=72000",
            "opacity_percent=0..=100",
            "spread_percent=-100..=400",
            "100 for scale_percent and opacity_percent",
        ] {
            assert!(description.contains(limit), "{limit}: {description}");
        }
    }

    #[test]
    fn operation_tools_keep_their_names_and_order() {
        let tools = operation_tools().unwrap();
        let names = tools
            .iter()
            .map(|definition| definition.tool.name.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "add_asset",
                "set_asset_color_description",
                "set_color_context",
                "upsert_bin",
                "remove_bin",
                "set_asset_bin",
                "upsert_string_out",
                "remove_string_out",
                "upsert_sync_group",
                "remove_sync_group",
                "upsert_audio_bus",
                "remove_audio_bus",
                "set_audio_master",
                "set_pan_law",
                "add_track",
                "remove_track",
                "set_track_sync_lock",
                "set_track_mix",
                "set_track_automation",
                "add_clip",
                "add_title",
                "split_clip",
                "trim_clip",
                "move_clip",
                "three_point_edit",
                "patched_three_point_edit",
                "slip_clip",
                "roll_edit",
                "slide_clip",
                "replace_clip",
                "fit_to_fill",
                "delete_clip",
                "ripple_delete_clip",
                "ripple_insert_gap",
                "link_clips",
                "unlink_clips",
                "add_marker",
                "remove_marker",
                "move_marker",
                "add_effect",
                "insert_effect",
                "remove_effect",
                "set_effect_param",
                "set_effect_keyframes",
                "clear_effect_keyframes",
                "upsert_effect_keyframe",
                "remove_effect_keyframe",
                "set_effect_enabled",
                "set_clip_enabled",
                "set_clip_enabled_curve",
                "copy_clip_attributes",
                "remove_lut_asset",
                "set_title_param",
                "set_title_reveal_curve",
                "set_title_animation",
                "set_clip_audio",
                // AU4 §4.3: declared immediately after `SetClipAudio`.
                "set_clip_gain_envelope",
                "add_transition",
                "remove_transition",
                "set_marker_param",
                "add_freeze_frame",
                "set_clip_speed",
                // MO2 R8, declared after `SetClipSpeed`.
                "set_clip_blend_mode",
                "add_adjustment_clip",
                "add_solid_clip",
                "set_solid_color",
                // MO3, composite shots.
                "add_composite",
                "rename_composite",
                "set_template_fields",
                "remove_composite",
                "add_composite_clip",
                "make_composite",
                "break_composite",
                "in_composite",
                // MO5, track mattes.
                "set_clip_track_matte",
                "set_project_format",
                // MO4, speed ramps.
                "set_clip_time_remap",
                "trim_remapped_clip",
                "set_clip_parent",
                // Shapes.
                "add_shape_clip",
                "set_shape_kind",
                "add_model_clip",
                "set_model_screen",
                "set_model_camera",
                "add_particle_clip",
            ]
        );
    }

    #[test]
    fn every_operation_variant_produces_a_valid_object_tool_schema() {
        for definition in operation_tools().unwrap() {
            assert!(
                definition.tool.input_schema.contains_key("type")
                    || definition.tool.input_schema.contains_key("$ref")
                    || definition.tool.input_schema.contains_key("allOf"),
                "{} must have an object-compatible JSON schema",
                definition.tool.name
            );
            serde_json::to_string(&definition.tool.input_schema).unwrap();
        }
    }

    /// The edit a shot holds is itself an operation, so the plain schema would
    /// refer back to a root that is not there once this tool stands alone.
    #[test]
    fn generated_schemas_stand_alone_and_composite_tools_stay_compact() {
        fn references<'a>(value: &'a serde_json::Value, found: &mut Vec<&'a str>) {
            match value {
                serde_json::Value::Object(fields) => {
                    found.extend(fields.get("$ref").and_then(serde_json::Value::as_str));
                    for value in fields.values() {
                        references(value, found);
                    }
                }
                serde_json::Value::Array(values) => {
                    for value in values {
                        references(value, found);
                    }
                }
                _ => {}
            }
        }
        let tools = operation_tools().unwrap();
        let task = crate::server::task_prepare_edit_plan_tool();
        let registry = crate::server::capability_registry_tools();
        let plans = registry
            .iter()
            .filter(|tool| matches!(tool.name.as_ref(), "apply_edit_plan" | "motion_track"));
        for tool in tools.iter().map(|d| &d.tool).chain([&task]).chain(plans) {
            let name = tool.name.as_ref();
            let schema = serde_json::to_value(&*tool.input_schema).unwrap();
            let mut found = Vec::new();
            references(&schema, &mut found);
            for reference in found {
                let pointer = reference.strip_prefix('#').unwrap();
                assert!(!pointer.is_empty(), "{name} refers to a missing root");
                assert!(schema.pointer(pointer).is_some(), "{name}: {reference}");
            }
            if name.contains("composite") {
                assert!(
                    schema.to_string().len() < 6 * 1024,
                    "{name} is {} B",
                    schema.to_string().len()
                );
            }
        }
        let tool = &tools
            .iter()
            .find(|definition| definition.tool.name == "in_composite")
            .unwrap()
            .tool;
        let schema = serde_json::to_value(&*tool.input_schema)
            .unwrap()
            .to_string();
        assert!(schema.contains("TrimClip") && schema.contains("AddCompositeClip"));
        assert!(schema.contains("AddParticleClip"));
        assert!(schema.contains("AddModelClip") && !schema.contains("AddModelAsset"));
        assert!(!schema.contains("\"SetBlenderScene\""));
        assert!(
            !schema.contains("\"InComposite\"") && !schema.contains("RelinkAsset"),
            "what the operation refuses is not offered"
        );
    }

    #[test]
    fn a_model_screen_says_what_it_takes_and_clears_only_with_null() {
        let tools = operation_tools().unwrap();
        let tool = |name: &str| {
            &tools
                .iter()
                .find(|definition| definition.tool.name == name)
                .unwrap()
                .tool
        };
        let screen = tool("set_model_screen");
        assert_eq!(
            screen.input_schema["allOf"][0]["required"],
            serde_json::json!(["clip", "screen"])
        );
        let said = screen.description.as_deref().unwrap();
        for words in [
            "showing a composite shot on a surface of a 3D model",
            "get_model_parts",
            "null",
            "no sound",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        let format = tool("set_project_format").description.as_deref().unwrap();
        assert!(format.contains("model screens"), "{format}");
        let effects = tool("add_effect").description.as_deref().unwrap();
        assert!(
            effects.contains("model_floor(height_basis_points=-30000..=30000, neutral 0")
                && effects.contains("only on model clips; a soft shadow"),
            "{effects}"
        );
    }

    #[test]
    fn a_model_camera_says_what_it_takes_and_clears_only_with_null() {
        let tools = operation_tools().unwrap();
        let tool = |name: &str| {
            &tools
                .iter()
                .find(|definition| definition.tool.name == name)
                .unwrap()
                .tool
        };
        let camera = tool("set_model_camera");
        assert_eq!(
            camera.input_schema["allOf"][0]["required"],
            serde_json::json!(["clip", "camera"])
        );
        let said = camera.description.as_deref().unwrap();
        for words in [
            "get_model_cameras",
            "plan_camera_match",
            "Null returns",
            "model_shutter are kept",
        ] {
            assert!(said.contains(words), "{words}: {said}");
        }
        // The ranges in the text are the ones Core accepts, to the unit.
        let middle = kinewright_core::MatchedCamera {
            lens_um: 36_000,
            tilt_mdeg: 0,
            yaw_mdeg: 0,
            roll_mdeg: 0,
            center_x_ppm: 500_000,
            center_y_ppm: 500_000,
        };
        assert!(middle.is_valid());
        for (name, low, high) in [
            ("lens_um", 10_000, 300_000),
            ("tilt_mdeg", -85_000, 85_000),
            ("yaw_mdeg", -45_000, 45_000),
            ("roll_mdeg", -180_000, 180_000),
            ("center_x_ppm", -8_000_000, 9_000_000),
            ("center_y_ppm", -8_000_000, 9_000_000),
        ] {
            assert!(said.contains(&format!("{low} to {high}")), "{name}: {said}");
            for (value, valid) in [
                (low - 1, false),
                (low, true),
                (high, true),
                (high + 1, false),
            ] {
                let mut camera = serde_json::json!(middle);
                camera[name] = value.into();
                let camera: kinewright_core::MatchedCamera =
                    serde_json::from_value(camera).unwrap();
                assert_eq!(camera.is_valid(), valid, "{name} {value}");
            }
        }
        let effects = tool("add_effect").description.as_deref().unwrap();
        assert!(
            effects.contains("model_shutter(shutter_degrees=0..=360, neutral 0"),
            "{effects}"
        );
        let decode = |value| crate::runtime::decode_plan_operation_value(value);
        assert!(decode(serde_json::json!({"op":"set_model_camera","clip":1})).is_err());
        let clear = serde_json::json!({"op":"set_model_camera","clip":1,"camera":null});
        assert!(matches!(
            decode(clear).unwrap(),
            Operation::SetModelCamera { camera: None, .. }
        ));
    }

    #[test]
    fn studio_offers_particles_directly_and_inside_shots() {
        let task = crate::server::task_prepare_edit_plan_tool();
        let edits = task.input_schema["properties"]["operations"]["items"]["oneOf"]
            .as_array()
            .unwrap();
        let edit = |op: &str| {
            edits
                .iter()
                .find(|item| item["properties"]["op"]["const"] == op)
                .unwrap()
        };
        let add = &edit("add_particle_clip")["properties"];
        assert!(
            add["effects"]["description"]
                .as_str()
                .unwrap()
                .contains("size_basis_points")
        );
        let inner = &edit("in_composite")["properties"]["operation"]["properties"]["op"]["enum"];
        assert!(
            inner
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "add_particle_clip")
        );
    }

    #[test]
    fn template_fields_are_required_and_never_reset_by_omission() {
        let tools = operation_tools().unwrap();
        let schema = &tools
            .iter()
            .find(|definition| definition.tool.name == "set_template_fields")
            .unwrap()
            .tool
            .input_schema;
        assert_eq!(
            schema["allOf"][0]["required"],
            serde_json::json!(["composite", "fields"])
        );
        let decode = |mut value: serde_json::Value| {
            value["op"] = "set_template_fields".into();
            crate::runtime::decode_plan_operation_value(value)
        };
        let all = decode(serde_json::json!({"composite": 1, "fields": "all"})).unwrap();
        assert!(matches!(
            all,
            Operation::SetTemplateFields {
                fields: kinewright_core::TemplateFields::All,
                ..
            }
        ));
        let named = serde_json::json!({
            "composite": 1, "fields": {"selected": [{"clip": 3, "name": "Speaker"}]}
        });
        let Operation::SetTemplateFields {
            fields: kinewright_core::TemplateFields::Selected(fields),
            ..
        } = decode(named).unwrap()
        else {
            panic!("expected named fields");
        };
        assert_eq!(
            (fields[0].clip, fields[0].name.as_str()),
            (ClipId(3), "Speaker")
        );
        for refused in [
            serde_json::json!({"composite": 1}),
            serde_json::json!({"composite": 1, "fields": null}),
        ] {
            assert!(decode(refused.clone()).is_err(), "{refused}");
        }
    }

    #[test]
    fn add_track_schema_exposes_optional_true_sync_lock_default() {
        let tools = operation_tools().unwrap();
        let add_track = tools
            .iter()
            .find(|definition| definition.tool.name == "add_track")
            .unwrap();
        assert!(
            add_track.tool.input_schema["$defs"]
                .get("SampleAudio")
                .is_none()
        );
        let track_schema = &add_track.tool.input_schema["$defs"]["Track"];
        assert_eq!(
            track_schema["properties"]["sync_lock"]["default"],
            serde_json::json!(true)
        );
        assert!(
            track_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|field| field != "sync_lock")
        );
    }

    #[test]
    fn asset_color_override_schema_is_typed_and_revision_gated() {
        let tools = operation_tools().unwrap();
        let override_tool = tools
            .iter()
            .find(|definition| definition.tool.name == "set_asset_color_description")
            .unwrap();
        let schema = &override_tool.tool.input_schema;

        assert_eq!(schema["required"], serde_json::json!(["expected_revision"]));
        assert_eq!(
            schema["allOf"][0]["properties"]["color_description"]["$ref"],
            "#/$defs/ColorDescription"
        );
        let description = &schema["$defs"]["ColorDescription"];
        for field in [
            "primaries",
            "transfer",
            "matrix",
            "range",
            "white_point",
            "bit_depth",
            "confidence_basis_points",
            "provenance",
        ] {
            assert!(
                description["properties"].get(field).is_some(),
                "color description schema omitted {field}"
            );
        }
        assert_eq!(
            description["properties"]["confidence_basis_points"]["maximum"],
            10_000
        );
        assert!(
            override_tool
                .tool
                .description
                .as_deref()
                .unwrap()
                .contains("user_override provenance")
        );
    }

    #[test]
    fn add_transition_schema_documents_every_registered_transition() {
        let tools = operation_tools().unwrap();
        let add_transition = tools
            .iter()
            .find(|definition| definition.tool.name == "add_transition")
            .unwrap();
        let description = add_transition.tool.description.as_deref().unwrap();
        for name in ["crossfade", "fade_from_black", "fade_from_white"] {
            assert!(
                description.contains(name),
                "add_transition description omitted {name}"
            );
        }
        assert!(description.contains("positive integer"));
        assert!(description.contains("audio gain"));
    }

    #[test]
    fn set_clip_audio_schema_documents_units_and_composition() {
        let tools = operation_tools().unwrap();
        let set_clip_audio = tools
            .iter()
            .find(|definition| definition.tool.name == "set_clip_audio")
            .unwrap();
        let description = set_clip_audio.tool.description.as_deref().unwrap();
        assert!(description.contains("tenths of a decibel"));
        assert!(description.contains("-600..=120"));
        assert!(description.contains("Fade-out anchors to the clip's project end"));
        assert!(description.contains("transition audio ramps"));
        let serialized = serde_json::to_value(&set_clip_audio.tool).unwrap();
        assert_eq!(
            serialized["annotations"]["idempotentHint"],
            serde_json::Value::Bool(true)
        );
    }

    /// AU1 §7 item 19: the generated `set_track_mix` tool documents both
    /// ranges and the pan law, and is annotated idempotent because the
    /// operation replaces all four values.
    ///
    /// AU2 §6.1/B14: the sentence no longer *asserts* a law. Under
    /// `PanLaw::ConstantPower` "0 is an exact identity" is false, so the
    /// description now points at the document-level `set_pan_law` and
    /// describes both laws; the negative assertion below pins that the old
    /// unconditional claim is gone.
    #[test]
    fn set_track_mix_schema_documents_ranges_and_the_balance_law() {
        let tools = operation_tools().unwrap();
        let set_track_mix = tools
            .iter()
            .find(|definition| definition.tool.name == "set_track_mix")
            .unwrap();
        let description = set_track_mix.tool.description.as_deref().unwrap();
        assert!(description.contains("-600..=120"));
        assert!(description.contains("-100..=100"));
        assert!(description.contains("-100 is hard left and 100 is hard right"));
        assert!(description.contains(
            "How a position becomes per-channel gains is a document-level setting, set_pan_law"
        ));
        assert!(description.contains("under the default balance law 0 is an exact identity"));
        assert!(description.contains("under constant_power 0 is -3.01 dB on both channels"));
        assert!(
            !description.contains("using a balance law"),
            "set_track_mix must not assert one law: {description}"
        );
        assert!(description.contains("any solo silences every non-solo track"));
        assert!(description.contains("sending neutral values removes the track's entry"));
        let serialized = serde_json::to_value(&set_track_mix.tool).unwrap();
        assert_eq!(
            serialized["annotations"]["idempotentHint"],
            serde_json::Value::Bool(true)
        );
        assert_eq!(
            serialized["annotations"]["destructiveHint"],
            serde_json::Value::Bool(false)
        );
    }

    /// AU4 §7 item A1, the agent half: both curve tools publish `curve` as
    /// **required** even though it is an `Option`, and `set_track_automation`
    /// publishes the closed parameter vocabulary as an inlined `enum` read
    /// from Core's own constant.
    ///
    /// The pair is load-bearing together with the core wire test: the schema
    /// says "you must send this field" and the deserializer enforces it, so an
    /// omitted `curve` is an error rather than a silent clear (AU4 §0 E1).
    ///
    /// Required is only half of it. `null` is the *only* clear, so the
    /// published field must keep its null branch; bare `#[schemars(required)]`
    /// strips it, which is what F1 caught, so the `anyOf` is asserted here.
    #[test]
    fn au4_curve_tools_publish_a_required_curve_and_the_closed_parameter_vocabulary() {
        let tools = operation_tools().unwrap();
        let variant_schema = |name: &str| {
            let definition = tools
                .iter()
                .find(|definition| definition.tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be generated"));
            serde_json::to_value(&*definition.tool.input_schema).unwrap()["allOf"][0].clone()
        };

        for name in ["set_clip_gain_envelope", "set_track_automation"] {
            let schema = variant_schema(name);
            let required = schema["required"]
                .as_array()
                .unwrap_or_else(|| panic!("{name} must publish a required list: {schema}"));
            assert!(
                required.iter().any(|entry| entry == "curve"),
                "{name} must publish curve as required: {schema}"
            );
            let curve = &schema["properties"]["curve"];
            assert!(
                curve["anyOf"]
                    .as_array()
                    .is_some_and(|branches| branches.iter().any(|branch| branch["type"] == "null")),
                "{name} must publish curve as nullable: `null` is the clear (AU4 §0 E1): {schema}"
            );
            assert!(
                curve["anyOf"].as_array().is_some_and(|branches| branches
                    .iter()
                    .any(|branch| branch["$ref"] == "#/$defs/AutomationCurve")),
                "{name} must publish curve's non-null branch as AutomationCurve: {schema}"
            );
            assert!(
                curve["description"]
                    .as_str()
                    .is_some_and(|description| description.contains("`null` clears it")),
                "{name} must carry the field doc comment that says null clears: {schema}"
            );
        }

        let track = variant_schema("set_track_automation");
        assert_eq!(
            track["properties"]["parameter"]["enum"],
            serde_json::json!(TRACK_AUTOMATION_PARAMETERS),
            "set_track_automation must inline Core's parameter vocabulary: {track}"
        );
        let required = track["required"].as_array().unwrap();
        for field in ["track", "parameter", "curve"] {
            assert!(
                required.iter().any(|entry| entry == field),
                "set_track_automation must publish {field} as required: {track}"
            );
        }
        let clip = variant_schema("set_clip_gain_envelope");
        let required = clip["required"].as_array().unwrap();
        for field in ["clip", "curve"] {
            assert!(
                required.iter().any(|entry| entry == field),
                "set_clip_gain_envelope must publish {field} as required: {clip}"
            );
        }
    }

    /// AU4 §4.3: the two new tools' prose carries what an agent must know
    /// before it writes a curve, and all three whole-curve-replace tools are
    /// annotated idempotent (rule 84 / F23).
    ///
    /// The essentials are pinned twice: once in the full description, and once
    /// in the summary `crate::runtime::capabilities` publishes, which is
    /// `first_sentence(description)` and all that `get_capability` and
    /// `search_capabilities` ever show. An edit that pushes the vocabulary,
    /// the clear, or the requiredness past the first full stop fails here.
    #[test]
    fn au4_curve_tool_descriptions_and_idempotent_annotations() {
        let tools = operation_tools().unwrap();
        let tool = |name: &str| {
            tools
                .iter()
                .find(|definition| definition.tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be generated"))
        };

        let track = tool("set_track_automation");
        let description = track.tool.description.as_deref().unwrap();
        for clause in [
            "parameter is exactly one of gain_tenth_db or pan_percent",
            "null is the only clear, and an omitted curve is an error, never a silent clear",
            "spelled exactly as the set_track_mix field the curve parks on",
            "-600..=120",
            "-100..=100",
            "inside the project duration",
            "set_track_mix keeps both curves",
            "gain_curve:[at:value:Interp,...]",
        ] {
            assert!(
                description.contains(clause),
                "missing {clause:?}: {description}"
            );
        }

        let clip = tool("set_clip_gain_envelope");
        let description = clip.tool.description.as_deref().unwrap();
        for clause in [
            "replaces this clip's whole gain envelope in clip-local frames",
            "null is the only clear, and an omitted curve is an error, never a silent clear",
            "Clip-local frames are counted from the clip's own start",
            "-600..=120",
            "replaces set_clip_audio's gain_tenth_db",
            "Title and freeze clips carry no audio and are rejected",
            "envelope:[at:value:Interp,...]",
        ] {
            assert!(
                description.contains(clause),
                "missing {clause:?}: {description}"
            );
        }

        let published = tools
            .iter()
            .map(|definition| definition.tool.clone())
            .collect::<Vec<_>>();
        let summary = |name: &str| {
            crate::runtime::capabilities(&published)
                .into_iter()
                .find(|capability| capability.name == name)
                .unwrap_or_else(|| panic!("{name} must be a capability"))
                .summary
        };
        let track_summary = summary("set_track_automation");
        for clause in [
            "parameter is exactly one of gain_tenth_db or pan_percent",
            "the required curve replaces the track's whole ride in project frames",
            "null is the only clear, and an omitted curve is an error, never a silent clear",
        ] {
            assert!(
                track_summary.contains(clause),
                "missing {clause:?} from the published summary: {track_summary}"
            );
        }
        let clip_summary = summary("set_clip_gain_envelope");
        for clause in [
            "the required curve replaces this clip's whole gain envelope in clip-local frames",
            "null is the only clear, and an omitted curve is an error, never a silent clear",
        ] {
            assert!(
                clip_summary.contains(clause),
                "missing {clause:?} from the published summary: {clip_summary}"
            );
        }

        for name in [
            "set_clip_gain_envelope",
            "set_track_automation",
            "set_effect_keyframes",
        ] {
            let serialized = serde_json::to_value(&tool(name).tool).unwrap();
            assert_eq!(
                serialized["annotations"]["idempotentHint"],
                serde_json::Value::Bool(true),
                "{name} replaces one owner's whole curve and must be idempotent"
            );
            assert_eq!(
                serialized["annotations"]["destructiveHint"],
                serde_json::Value::Bool(false),
                "{name} is undoable and not destructive"
            );
        }
    }

    #[test]
    fn operation_exhaustiveness_guard_requires_new_variants_to_be_acknowledged() {
        assert_eq!(
            operation_tool_name(&Operation::SetAssetColorDescription {
                asset: AssetId(1),
                color_description: kinewright_core::ColorDescription::default(),
            }),
            "set_asset_color_description"
        );
        assert_eq!(
            operation_tool_name(&Operation::SetTrackSyncLock {
                track: TrackId(1),
                locked: false,
            }),
            "set_track_sync_lock"
        );
        assert_eq!(
            operation_tool_name(&Operation::SetTrackMix {
                track: TrackId(1),
                gain_tenth_db: -60,
                pan_percent: 25,
                mute: false,
                solo: true,
            }),
            "set_track_mix"
        );
        // AU2 §6.4: the two Part B variants.
        assert_eq!(
            operation_tool_name(&Operation::SetAudioMaster {
                master: kinewright_core::AudioMaster {
                    gain_tenth_db: -30,
                    effects: Vec::new(),
                    gain_curve: None,
                },
            }),
            "set_audio_master"
        );
        assert_eq!(
            operation_tool_name(&Operation::SetPanLaw {
                law: kinewright_core::PanLaw::ConstantPower,
            }),
            "set_pan_law"
        );
        assert_eq!(
            operation_tool_name(&Operation::RippleInsertGap {
                track: TrackId(1),
                at: TimeCode(30),
                duration: TimeCode(15),
            }),
            "ripple_insert_gap"
        );
        let _ = (AssetId(1), ClipId(4));
    }

    #[test]
    fn relink_is_explicitly_omitted_from_generated_mutators() {
        let tools = operation_tools().unwrap();
        assert!(
            tools
                .iter()
                .all(|definition| definition.tool.name != "relink_asset")
        );
        assert!(INSPECTOR_TOOL_NAMES.contains(&"relink_media"));
        assert_eq!(
            operation_tool_name(&Operation::RelinkAsset {
                asset: AssetId(1),
                candidate: kinewright_core::RelinkCandidate {
                    path: std::path::PathBuf::from("replacement.mp4"),
                    fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                    kind: kinewright_core::MediaKind::Video,
                    fps: kinewright_core::Rational::new(30, 1).unwrap(),
                    duration: TimeCode(30),
                    resolution: Some((320, 180)),
                },
                allow_unverified_source: true,
            }),
            "relink_asset"
        );
    }

    #[test]
    fn destructive_annotations_cover_ripple_delete_but_not_markers() {
        let tools = operation_tools().unwrap();
        for (name, destructive) in [
            ("ripple_delete_clip", true),
            ("remove_composite", true),
            ("in_composite", true),
            ("make_composite", false),
            ("set_track_sync_lock", false),
            ("set_track_mix", false),
            ("add_marker", false),
            ("move_marker", false),
            ("remove_marker", false),
            ("add_title", false),
            ("set_title_param", false),
            ("add_freeze_frame", false),
            ("set_clip_speed", false),
        ] {
            let tool = tools
                .iter()
                .find(|definition| definition.tool.name == name)
                .unwrap();
            let serialized = serde_json::to_value(&tool.tool).unwrap();
            assert_eq!(
                serialized["annotations"]["destructiveHint"],
                serde_json::Value::Bool(destructive),
                "wrong destructive annotation for {name}"
            );
        }
    }

    #[test]
    fn effect_documentation_includes_all_crop_parameters() {
        let documentation = effect_documentation()
            .strip_prefix("Supported effects: ")
            .expect("documentation must keep its stable prefix")
            .to_owned();
        assert!(documentation.contains(
            "crop(left_percent=0..=45, neutral 0, right_percent=0..=45, neutral 0, top_percent=0..=45, neutral 0, bottom_percent=0..=45, neutral 0)"
        ));
    }

    /// CC3 §2.4 and §13: `color_curves` owns 133 generated parameters. The
    /// tool description must summarise the three patterns instead of listing
    /// them, or every AddEffect/SetEffectParam listing grows by several
    /// kilobytes and violates M36's runtime-efficiency posture.
    #[test]
    fn color_curves_documentation_is_a_compact_pattern_not_133_entries() {
        let documentation = effect_documentation();
        let entry = |name: &str| {
            let start = documentation
                .find(&format!("{name}("))
                .unwrap_or_else(|| panic!("{name} must be documented"));
            let close = start
                + documentation[start..]
                    .find(')')
                    .expect("every entry closes its parameter list")
                + 1;
            documentation[start..close].to_owned()
        };

        let descriptor = EFFECT_DESCRIPTORS
            .iter()
            .find(|effect| effect.name == "color_curves")
            .expect("Core must register color_curves");
        assert_eq!(
            descriptor.parameters.len(),
            kinewright_core::COLOR_CURVES_DESCRIPTOR_PARAMETER_COUNT
        );
        assert_eq!(
            kinewright_core::COLOR_CURVES_DESCRIPTOR_PARAMETER_COUNT,
            133 + MATTE_PARAMETER_COUNT
        );
        let enumerated = descriptor
            .parameters
            .iter()
            .map(|parameter| {
                format!(
                    "{}={}..={}, neutral {}, ",
                    parameter.name, parameter.min, parameter.max, parameter.neutral
                )
                .len()
            })
            .sum::<usize>();
        assert!(
            enumerated > 7_168,
            "enumerating the descriptor would cost {enumerated} bytes"
        );

        let curves = entry("color_curves");
        let curve_pattern = color_curves_pattern_documentation();
        let matte_legend = matte_pattern_documentation();
        for (family, summary) in [("curves", &curve_pattern), ("matte", &matte_legend)] {
            assert!(
                summary.len() < 1_024,
                "the {family} summary must stay under 1 KB, was {} bytes: {summary}",
                summary.len()
            );
        }
        assert!(
            curves.len() < curve_pattern.len() + matte_legend.len() + 128,
            "the color_curves entry is its two pattern summaries and nothing else, was {} bytes: {curves}",
            curves.len()
        );
        assert!(curves.contains("{curve}_point_count=2..=16"));
        assert!(curves.contains("master|red|green|blue"));
        assert!(curves.contains("{curve}_x{j}/{curve}_y{j}"));
        assert!(curves.contains("j=0..=15"));
        assert!(curves.contains("-2000..=12000"));
        assert!(curves.contains("bypass=0..=1"));
        assert!(curves.contains("plan_color_curves"));
        assert!(
            !curves.contains("master_x0"),
            "the generated parameter names must not be enumerated"
        );

        // Thirteen controls is cheap, so color_wheels stays enumerated.
        let wheels = entry("color_wheels");
        assert!(wheels.contains("lift_master_basis_points=-2000..=2000, neutral 0"));
        assert!(wheels.contains("gain_blue_thousandths=0..=4000, neutral 1000"));
        assert!(wheels.contains("bypass=0..=1, neutral 0"));
    }

    /// The description of one generated operation tool, by tool name.
    fn generated_tool_description(tools: &[OperationToolDefinition], name: &str) -> String {
        tools
            .iter()
            .find(|definition| definition.tool.name == name)
            .unwrap_or_else(|| panic!("{name} must be a generated tool"))
            .tool
            .description
            .as_deref()
            .unwrap_or_else(|| panic!("{name} must carry a description"))
            .to_owned()
    }

    /// AU2 §7 item A18: the `upsert_audio_bus` prose names the four preferred
    /// AU2 nodes, tells the agent not to add the two legacy nodes to a new
    /// chain, states the 20 ms per-chain lookahead budget and the hold-only
    /// rule, and never claims the ITU detector (AU2 OPEN-4).
    #[test]
    fn au2_audio_bus_prose_names_the_new_nodes_and_the_chain_budget() {
        let tools = operation_tools().unwrap();
        let description_of = |name: &str| generated_tool_description(&tools, name);

        for tool in ["upsert_audio_bus", "remove_audio_bus"] {
            let description = description_of(tool);
            for phrase in [
                "Bus effects must use one of audio_gain, audio_eq, audio_compressor, \
audio_ducking, audio_limiter, audio_parametric_eq, audio_gate, or \
audio_true_peak_limiter.",
                "audio_parametric_eq",
                "audio_compressor",
                "audio_gate",
                "audio_true_peak_limiter",
                "4x oversampled detector",
                "do not add them to a new chain",
                "bypass, detector and true_peak accept only hold keyframes",
                "at most 20 ms of lookahead_milliseconds",
                "cannot be keyframed at all",
                "Unrouted tracks feed the master directly",
            ] {
                assert!(
                    description.contains(phrase),
                    "{tool} description omitted {phrase}: {description}"
                );
            }
            for name in [
                "audio_gain",
                "audio_eq",
                "audio_compressor",
                "audio_ducking",
                "audio_limiter",
                "audio_parametric_eq",
                "audio_gate",
                "audio_true_peak_limiter",
            ] {
                assert!(
                    kinewright_core::is_audio_effect(name),
                    "{name} must be a Core audio effect"
                );
                assert!(
                    description.contains(name),
                    "{tool} description omitted the legal bus effect {name}: {description}"
                );
            }
            assert!(
                !description.contains("ITU"),
                "{tool} description must not claim the ITU detector: {description}"
            );
        }
    }

    /// AU2 §7 item A18: the twelve `audio_parametric_eq` band rows are one
    /// generating pattern, not twelve entries repeated into each of the five
    /// effect tools; every other new AU2 audio row is enumerated normally.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au2_parametric_eq_band_rows_are_one_pattern_not_twelve_entries() {
        let tools = operation_tools().unwrap();
        let description_of = |name: &str| generated_tool_description(&tools, name);
        let add_effect = description_of("add_effect");
        let entry = |name: &str| {
            let start = add_effect
                .find(&format!("{name}("))
                .unwrap_or_else(|| panic!("{name} must be documented"));
            let close = start
                + add_effect[start..]
                    .find(')')
                    .expect("every entry closes its parameter list")
                + 1;
            add_effect[start..close].to_owned()
        };

        for tool in [
            "add_effect",
            "insert_effect",
            "set_effect_param",
            "set_effect_keyframes",
            "clear_effect_keyframes",
        ] {
            let description = description_of(tool);
            for band in 1..=4 {
                for suffix in ["hertz", "gain_tenth_db", "q_hundredths"] {
                    let name = format!("band{band}_{suffix}");
                    assert!(
                        !description.contains(&name),
                        "{tool} must summarise {name} rather than enumerate it"
                    );
                }
            }
        }

        let parametric_eq = entry("audio_parametric_eq");
        let pattern = audio_parametric_eq_pattern_documentation(
            EFFECT_DESCRIPTORS
                .iter()
                .find(|effect| effect.name == "audio_parametric_eq")
                .expect("Core must register audio_parametric_eq")
                .parameters,
        );
        assert!(
            parametric_eq.contains(&pattern),
            "the audio_parametric_eq entry must carry the band pattern: {parametric_eq}"
        );
        assert!(
            parametric_eq
                .contains("band{i}_hertz/band{i}_gain_tenth_db/band{i}_q_hundredths for i=1..=4")
        );
        // Every bound and neutral is read from the Core descriptor.
        assert!(parametric_eq.contains("hertz=20..=20000, neutral 120/500/2000/8000 by band"));
        assert!(parametric_eq.contains("gain_tenth_db=-240..=240, neutral 0"));
        assert!(parametric_eq.contains("q_hundredths=10..=1800 hundredths of Q, neutral 71"));

        let band_parameters = EFFECT_DESCRIPTORS
            .iter()
            .find(|effect| effect.name == "audio_parametric_eq")
            .expect("Core must register audio_parametric_eq")
            .parameters;
        let band_row = |index: u32, suffix: &str| {
            let name = format!("band{index}_{suffix}");
            *band_parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap_or_else(|| panic!("Core must register {name}"))
        };
        for suffix in ["hertz", "gain_tenth_db", "q_hundredths"] {
            let first = band_row(1, suffix);
            assert!(
                is_parametric_eq_band_parameter(first.name),
                "band1_{suffix} must be summarised by the pattern"
            );
            for index in 2..=4 {
                let other = band_row(index, suffix);
                assert!(
                    is_parametric_eq_band_parameter(other.name),
                    "band{index}_{suffix} must be summarised by the pattern"
                );
                assert_eq!(
                    (other.min, other.max),
                    (first.min, first.max),
                    "band{index}_{suffix} must share band1_{suffix}'s bounds or the one-sentence summary is wrong"
                );
                if suffix != "hertz" {
                    assert_eq!(
                        other.neutral, first.neutral,
                        "band{index}_{suffix} must share band1_{suffix}'s neutral or the one-sentence summary is wrong"
                    );
                }
            }
        }
        // The four centre neutrals are the four bands' own, in band order.
        let centres = (1..=4)
            .map(|index| band_row(index, "hertz").neutral.to_string())
            .collect::<Vec<_>>()
            .join("/");
        assert!(
            parametric_eq.contains(&format!("neutral {centres} by band")),
            "the centre list must be bands 1..=4 in order: {parametric_eq}"
        );
        let enumerated = EFFECT_DESCRIPTORS
            .iter()
            .find(|effect| effect.name == "audio_parametric_eq")
            .expect("Core must register audio_parametric_eq")
            .parameters
            .iter()
            .filter(|parameter| is_parametric_eq_band_parameter(parameter.name))
            .map(|parameter| {
                format!(
                    "{}={}..={}, neutral {}, ",
                    parameter.name, parameter.min, parameter.max, parameter.neutral
                )
                .len()
            })
            .sum::<usize>();
        assert!(
            enumerated > pattern.len(),
            "enumerating the bands would cost {enumerated} bytes against the {} byte pattern",
            pattern.len()
        );

        // The other seven EQ rows, and every other AU2 row, are enumerated.
        for row in [
            "bypass=0..=1, neutral 0",
            "high_pass_hertz=0..=1000, neutral 0",
            "low_shelf_hertz=20..=1000, neutral 100",
            "low_shelf_gain_tenth_db=-240..=240, neutral 0",
            "high_shelf_hertz=1000..=20000, neutral 8000",
            "high_shelf_gain_tenth_db=-240..=240, neutral 0",
            "output_gain_tenth_db=-240..=240, neutral 0",
        ] {
            assert!(
                parametric_eq.contains(row),
                "the audio_parametric_eq entry omitted {row}: {parametric_eq}"
            );
        }
        let compressor = entry("audio_compressor");
        for row in [
            "knee_tenth_db=0..=240, neutral 0",
            "detector=0..=1, neutral 0",
            "rms_window_milliseconds=1..=100, neutral 10",
            "lookahead_milliseconds=0..=10, neutral 0",
        ] {
            assert!(
                compressor.contains(row),
                "the audio_compressor entry omitted {row}: {compressor}"
            );
        }
        let gate = entry("audio_gate");
        for row in [
            "threshold_tenth_db=-600..=0, neutral -600",
            "ratio_hundredths=100..=2000, neutral 100",
            "range_tenth_db=0..=800, neutral 0",
            "attack_milliseconds=1..=1000, neutral 1",
            "hold_milliseconds=0..=1000, neutral 10",
            "release_milliseconds=10..=5000, neutral 100",
        ] {
            assert!(
                gate.contains(row),
                "the audio_gate entry omitted {row}: {gate}"
            );
        }
        let limiter = entry("audio_true_peak_limiter");
        for row in [
            "ceiling_tenth_db=-120..=0, neutral 0",
            "lookahead_milliseconds=1..=10, neutral 5",
            "release_milliseconds=1..=1000, neutral 50",
            "true_peak=0..=1, neutral 1",
        ] {
            assert!(
                limiter.contains(row),
                "the audio_true_peak_limiter entry omitted {row}: {limiter}"
            );
        }
        // The shared bypass row reaches all eight audio kinds.
        for kind in [
            "audio_gain",
            "audio_eq",
            "audio_compressor",
            "audio_ducking",
            "audio_limiter",
            "audio_parametric_eq",
            "audio_gate",
            "audio_true_peak_limiter",
        ] {
            let documented = entry(kind);
            assert!(
                documented.contains("bypass=0..=1, neutral 0"),
                "the {kind} entry omitted the shared bypass row: {documented}"
            );
        }
    }

    /// AU2 §7 item B14: the two Part B mutators carry the §6.1 prose and the
    /// three full-set operations are annotated idempotent. AU6 §13 closes the
    /// `remove_audio_bus` annotation: it is destructive, matching
    /// `plan_preview`.
    ///
    /// `set_audio_master` and `set_pan_law` replace the whole master chain and
    /// the whole document law respectively, so re-sending one is a no-op; the
    /// `upsert_audio_bus` annotation was simply missing before AU2 even though
    /// it has always been a full upsert.
    #[test]
    fn au2_master_and_pan_law_tools_are_documented_and_idempotent() {
        let tools = operation_tools().unwrap();
        let description_of = |name: &str| generated_tool_description(&tools, name);

        let master = description_of("set_audio_master");
        for sentence in [
            "The master chain sits after the bus sum",
            "then the single hard clamp to -1.0..=1.0",
            "gain_tenth_db is an integer number of tenths of a decibel in -600..=120",
            "20 ms lookahead budget",
            "except audio_ducking, which has no sidechain at master and is rejected",
            "sending a zero gain and an empty effect list removes it",
        ] {
            assert!(
                master.contains(sentence),
                "set_audio_master omitted {sentence}: {master}"
            );
        }

        let law = description_of("set_pan_law");
        for sentence in [
            "balance is the default and leaves centre an exact identity",
            "constant_power",
            "-3.01 dB on both channels",
            "L^2 + R^2 equal to 1 at every position",
            "A one-channel output device applies no pan under either law, and channels beyond the first two take the unpanned gain.",
            "there is no per-track override",
        ] {
            assert!(
                law.contains(sentence),
                "set_pan_law omitted {sentence}: {law}"
            );
        }

        for name in ["upsert_audio_bus", "remove_audio_bus"] {
            let description = description_of(name);
            assert!(
                description.contains(
                    "Each bus also carries a post-effects fader, gain_tenth_db, in tenths of a decibel in -600..=120."
                ),
                "{name} omitted the bus fader sentence: {description}"
            );
        }

        for name in ["upsert_audio_bus", "set_audio_master", "set_pan_law"] {
            let tool = tools
                .iter()
                .find(|definition| definition.tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be a generated tool"));
            let serialized = serde_json::to_value(&tool.tool).unwrap();
            assert_eq!(
                serialized["annotations"]["idempotentHint"],
                serde_json::Value::Bool(true),
                "{name} must be annotated idempotent"
            );
            assert_eq!(
                serialized["annotations"]["destructiveHint"],
                serde_json::Value::Bool(false),
                "{name} must not be annotated destructive"
            );
        }
        let remove = tools
            .iter()
            .find(|definition| definition.tool.name == "remove_audio_bus")
            .unwrap();
        let serialized = serde_json::to_value(&remove.tool).unwrap();
        assert_eq!(
            serialized["annotations"]["idempotentHint"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(
            serialized["annotations"]["destructiveHint"],
            serde_json::Value::Bool(true),
            "remove_audio_bus must match plan_preview's destructive list"
        );
    }

    /// CC5 §2.2, normative: `schema.rs` must not enumerate the 32
    /// `matte_window{j}_*` parameters per kind. It emits one shared legend,
    /// the same special case `color_curves` already receives.
    #[test]
    fn matte_documentation_is_one_compact_legend_per_kind() {
        let legend = matte_pattern_documentation();
        // The per-kind cost of the legend, which four descriptors each pay.
        assert!(
            legend.len() < 1_024,
            "the matte legend must stay under 1 KB per kind, was {} bytes: {legend}",
            legend.len()
        );
        let enumerated = matte_parameters()
            .iter()
            .map(|parameter| {
                format!(
                    "{}={}..={}, neutral {}, ",
                    parameter.name, parameter.min, parameter.max, parameter.neutral
                )
                .len()
            })
            .sum::<usize>();
        assert!(
            enumerated > legend.len(),
            "enumerating the matte would cost {enumerated} bytes against the {} byte legend",
            legend.len()
        );

        assert!(legend.contains("matte_domain_token"));
        assert!(!effect_documentation().contains("matte_window0_shape_token"));
        assert!(legend.contains("matte_window{j}_*"));
        assert!(legend.contains("j=0..=3"));
        assert!(legend.contains("shape_token=1..=2"));
        assert!(legend.contains("center_x/center_y_basis_points=-10000..=20000"));
        assert!(legend.contains("half_width/half_height_basis_points=1..=10000"));
        assert!(legend.contains("rotation_centidegrees=-18000..=18000"));
        assert!(legend.contains("feather_basis_points=0..=10000"));
        assert!(legend.contains("plan_secondary_correction"));
        assert!(legend.contains("inspect_grade_matte"));
        // The 32 generated window names are never spelled out.
        for name in matte_parameters().iter().map(|parameter| parameter.name) {
            if name.starts_with("matte_window0")
                || name.starts_with("matte_window1")
                || name.starts_with("matte_window2")
                || name.starts_with("matte_window3")
            {
                assert!(
                    !legend.contains(name),
                    "the generated window parameter {name} must not be enumerated"
                );
            }
        }

        let documentation = effect_documentation();
        let carriers = EFFECT_DESCRIPTORS
            .iter()
            .filter(|effect| is_matte_capable_color_node(effect.name))
            .map(|effect| effect.name)
            .collect::<Vec<_>>();
        assert_eq!(
            carriers,
            vec![
                "primary_correction",
                "color_wheels",
                "color_curves",
                "creative_look"
            ]
        );
        assert_eq!(
            documentation.matches(legend.as_str()).count(),
            carriers.len()
        );
        let technical = documentation
            .find("technical_lut(")
            .expect("technical_lut must be documented");
        let close = technical
            + documentation[technical..]
                .find(')')
                .expect("every entry closes its parameter list");
        assert!(!documentation[technical..close].contains("matte_"));
    }

    #[test]
    fn mutator_arguments_round_trip_through_the_generated_variant_tag() {
        let arguments = serde_json::from_value(serde_json::json!({
            "expected_revision": 7,
            "clip": 9,
            "at": 30
        }))
        .unwrap();
        assert_eq!(
            decode_operation("split_clip", arguments).unwrap(),
            RevisionedOperation {
                expected_revision: TimelineRevision(7),
                operation: Operation::SplitClip {
                    clip: ClipId(9),
                    at: TimeCode(30),
                },
            }
        );
    }

    #[test]
    fn every_mutator_requires_a_revision_precondition() {
        for definition in operation_tools().unwrap() {
            assert_eq!(
                definition.tool.input_schema["required"],
                serde_json::json!(["expected_revision"]),
                "{} omitted its revision contract",
                definition.tool.name
            );
        }
    }
    /// Whoever adds a shape reads every parameter of its look, once.
    #[test]
    fn adding_a_shape_names_the_parameters_of_its_look() {
        let tools = operation_tools().unwrap();
        let description = |name: &str| {
            let found = tools.iter().find(|definition| definition.tool.name == name);
            found.unwrap().tool.description.clone().unwrap()
        };
        let add = description("add_shape_clip");
        let look = kinewright_core::effect_descriptor(kinewright_core::SHAPE_EFFECT).unwrap();
        for parameter in look.parameters {
            let line = format!(
                "{} {} to {}, default {}",
                parameter.name, parameter.min, parameter.max, parameter.neutral
            );
            assert_eq!(add.matches(&line).count(), 1, "{line}: {add}");
        }
        let short = add.replace("outline_width_basis_points", "");
        assert!(!short.contains("outline_width"), "{add}");
        let fields = description("set_template_fields");
        assert!(
            fields.contains("A line has one field, its color, without outline."),
            "{fields}"
        );
    }

    #[test]
    fn legacy_colour_effects_are_labelled_in_the_effect_documentation() {
        const LEGACY_LABEL: &str =
            " [legacy - outside CC1 managed conformance; prefer primary_correction]";
        let documentation = effect_documentation();
        let suffix_after = |name: &str| {
            let start = documentation
                .find(&format!("{name}("))
                .unwrap_or_else(|| panic!("{name} must be documented"));
            let close = start
                + documentation[start..]
                    .find(')')
                    .expect("every entry closes its parameter list")
                + 1;
            documentation[close..].to_owned()
        };
        for name in [
            "brightness",
            "contrast",
            "saturation",
            "look_lut",
            "cube_lut",
        ] {
            assert!(
                suffix_after(name).starts_with(LEGACY_LABEL),
                "{name} must be labelled as a compatibility stage"
            );
        }
        assert!(!documentation.contains("color_grade"));
        let primary = suffix_after("primary_correction");
        assert!(!primary.starts_with(LEGACY_LABEL), "{primary}");
    }

    /// Follow a local `$ref` into the tool's own `$defs`.
    fn resolve<'a>(schema: &'a Value, node: &'a Value) -> &'a Value {
        match node.get("$ref").and_then(Value::as_str) {
            Some(reference) => {
                let name = reference
                    .strip_prefix("#/$defs/")
                    .unwrap_or_else(|| panic!("a local $ref, got {reference}"));
                &schema["$defs"][name]
            }
            None => node,
        }
    }

    fn sorted_strings(value: &Value) -> Vec<String> {
        let mut strings: Vec<String> = value
            .as_array()
            .unwrap_or_else(|| panic!("an array, got {value}"))
            .iter()
            .map(|entry| entry.as_str().expect("a string").to_owned())
            .collect();
        strings.sort();
        strings
    }

    /// The published wire names of a string enum, whichever shape schemars
    /// chose (`enum`, or `oneOf` of `const`/`enum` branches).
    fn enum_values(node: &Value) -> Vec<String> {
        if let Some(values) = node.get("enum").and_then(Value::as_array) {
            return values
                .iter()
                .map(|value| value.as_str().expect("a string").to_owned())
                .collect();
        }
        node["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("an enum or oneOf, got {node}"))
            .iter()
            .flat_map(|branch| match branch.get("const") {
                Some(value) => vec![value.as_str().expect("a string").to_owned()],
                None => enum_values(branch),
            })
            .collect()
    }

    /// MO2 R25 (review 2 S4): the byte-size pins cannot see a field's domain,
    /// so the solid and blend tools' semantics are pinned structurally —
    /// every RGB channel's full `0..=255` bound and its required flag, every
    /// blend wire name in declaration order with `normal` the clip default.
    #[test]
    fn mo2_solid_and_blend_schemas_pin_the_full_domains() {
        use kinewright_core::BlendMode;
        let tools = operation_tools().unwrap();
        let schema = |name: &str| {
            serde_json::to_value(
                &*tools
                    .iter()
                    .find(|definition| definition.tool.name == name)
                    .unwrap_or_else(|| panic!("{name} must be generated"))
                    .tool
                    .input_schema,
            )
            .unwrap()
        };

        for (name, fields) in [
            (
                "add_solid_clip",
                &["color", "duration", "timeline_start", "track"][..],
            ),
            ("set_solid_color", &["clip", "color"][..]),
        ] {
            let schema = schema(name);
            let variant = &schema["allOf"][0];
            assert_eq!(sorted_strings(&variant["required"]), fields, "{name}");
            let color = resolve(&schema, &variant["properties"]["color"]);
            assert_eq!(
                sorted_strings(&color["required"]),
                ["b", "g", "r"],
                "{name}: every channel is required"
            );
            for channel in ["r", "g", "b"] {
                let bound = &color["properties"][channel];
                assert_eq!(bound["type"], "integer", "{name}.{channel}: {bound}");
                assert_eq!(bound["minimum"], 0, "{name}.{channel}: {bound}");
                assert_eq!(bound["maximum"], 255, "{name}.{channel}: {bound}");
            }
        }

        let wire = blend_wire_names();
        let blend_tool = schema("set_clip_blend_mode");
        let variant = &blend_tool["allOf"][0];
        assert_eq!(
            sorted_strings(&variant["required"]),
            ["blend_mode", "clip"],
            "the setter has no default: blend_mode is required"
        );
        assert_eq!(
            enum_values(resolve(&blend_tool, &variant["properties"]["blend_mode"])),
            wire
        );
        let with_clip = tools
            .iter()
            .map(|definition| serde_json::to_value(&*definition.tool.input_schema).unwrap())
            .find(|schema| schema["$defs"].get("Clip").is_some())
            .expect("a tool embeds Clip");
        let clip_blend = &with_clip["$defs"]["Clip"]["properties"]["blend_mode"];
        // The default is serde's (`#[serde(default)]`, omitted when normal),
        // published as an optional property whose description names it.
        assert!(
            clip_blend["description"]
                .as_str()
                .is_some_and(|text| text.contains("default `normal`")),
            "{clip_blend}"
        );
        assert_eq!(BlendMode::default(), BlendMode::Normal);
        assert_eq!(enum_values(resolve(&with_clip, clip_blend)), wire);
        assert!(
            !sorted_strings(&with_clip["$defs"]["Clip"]["required"])
                .contains(&"blend_mode".to_owned()),
            "a pre-MO2 clip omits blend_mode"
        );
    }

    /// Every blend mode's wire name, in declaration order.
    fn blend_wire_names() -> Vec<String> {
        let wire: Vec<String> = kinewright_core::BlendMode::ALL
            .iter()
            .map(|mode| {
                serde_json::to_value(mode)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            wire,
            [
                "normal", "multiply", "screen", "overlay", "darken", "lighten", "add"
            ]
        );
        wire
    }

    /// MO2 R25 (review 2 S4): the boundary requests of the solid and blend
    /// tools round-trip through the real decoder, and every value outside
    /// the published domain is refused.
    #[test]
    fn mo2_solid_and_blend_boundary_requests_round_trip() {
        use kinewright_core::{BlendMode, SolidColor};
        let wire = blend_wire_names();
        let decode = |name: &str, arguments: Value| {
            decode_operation(name, arguments.as_object().unwrap().clone())
        };
        for (r, g, b) in [(0, 0, 0), (255, 255, 255), (0, 255, 128)] {
            let color = SolidColor { r, g, b };
            let decoded = decode(
                "set_solid_color",
                serde_json::json!({"expected_revision": 3, "clip": 9,
                                   "color": {"r": r, "g": g, "b": b}}),
            )
            .unwrap();
            assert_eq!(
                decoded.operation,
                Operation::SetSolidColor {
                    clip: ClipId(9),
                    color
                }
            );
            let decoded = decode(
                "add_solid_clip",
                serde_json::json!({"expected_revision": 3, "track": 1, "timeline_start": 0,
                                   "duration": 30, "color": {"r": r, "g": g, "b": b}}),
            )
            .unwrap();
            assert_eq!(
                decoded.operation,
                Operation::AddSolidClip {
                    track: TrackId(1),
                    timeline_start: TimeCode(0),
                    duration: TimeCode(30),
                    color
                }
            );
        }
        for channel in ["r", "g", "b"] {
            for bad in [
                serde_json::json!(256),
                serde_json::json!(-1),
                serde_json::json!(1.5),
                Value::Null,
            ] {
                let mut color = serde_json::json!({"r": 0, "g": 0, "b": 0});
                color[channel] = bad.clone();
                assert!(
                    matches!(
                        decode(
                            "set_solid_color",
                            serde_json::json!({"expected_revision": 3, "clip": 9, "color": color}),
                        ),
                        Err(SchemaError::InvalidArguments { .. })
                    ),
                    "{channel}={bad} is outside the byte domain"
                );
            }
            let mut color = serde_json::json!({"r": 0, "g": 0, "b": 0});
            color.as_object_mut().unwrap().remove(channel);
            assert!(
                decode(
                    "set_solid_color",
                    serde_json::json!({"expected_revision": 3, "clip": 9, "color": color}),
                )
                .is_err(),
                "a missing {channel} is refused"
            );
        }
        for (mode, name) in BlendMode::ALL.into_iter().zip(&wire) {
            let decoded = decode(
                "set_clip_blend_mode",
                serde_json::json!({"expected_revision": 3, "clip": 9, "blend_mode": name}),
            )
            .unwrap();
            assert_eq!(
                decoded.operation,
                Operation::SetClipBlendMode {
                    clip: ClipId(9),
                    blend_mode: mode
                }
            );
        }
        for arguments in [
            serde_json::json!({"expected_revision": 3, "clip": 9, "blend_mode": "hue"}),
            serde_json::json!({"expected_revision": 3, "clip": 9, "blend_mode": "Screen"}),
            serde_json::json!({"expected_revision": 3, "clip": 9}),
        ] {
            assert!(
                decode("set_clip_blend_mode", arguments.clone()).is_err(),
                "{arguments}"
            );
        }
    }

    /// MO5: a matte has to be said, and null is the only way to clear one.
    #[test]
    fn mo5_a_track_matte_decodes_and_only_null_clears_it() {
        use kinewright_core::MatteChannel::{Alpha, Luma};

        let matte = |matte: serde_json::Value| serde_json::json!({"expected_revision": 3, "clip": 9, "matte": matte});
        let object = |value: serde_json::Value| value.as_object().unwrap().clone();
        let set = |track, channel, invert| {
            Some(kinewright_core::TrackMatte {
                track: kinewright_core::TrackId(track),
                channel,
                invert,
            })
        };
        for (arguments, expected) in [
            (matte(serde_json::json!({"track": 2})), set(2, Alpha, false)),
            (
                matte(serde_json::json!({"track": 4, "channel": "luma", "invert": true})),
                set(4, Luma, true),
            ),
            (matte(serde_json::Value::Null), None),
        ] {
            assert_eq!(
                decode_operation("set_clip_track_matte", object(arguments))
                    .unwrap()
                    .operation,
                Operation::SetClipTrackMatte {
                    clip: ClipId(9),
                    matte: expected
                }
            );
        }
        for arguments in [
            serde_json::json!({"expected_revision": 3, "clip": 9}),
            matte(serde_json::json!({"channel": "luma"})),
            matte(serde_json::json!({"track": 2, "clip": 5})),
        ] {
            assert!(decode_operation("set_clip_track_matte", object(arguments)).is_err());
        }
    }

    /// Layer parenting: both fields have to be said, and null is the only way
    /// to clear either.
    #[test]
    fn a_parent_decodes_and_only_null_clears_it() {
        let object = |value: serde_json::Value| value.as_object().unwrap().clone();
        for (parent, keep_at) in [(Some(4), Some(30)), (Some(4), None), (None, Some(-2))] {
            let arguments = serde_json::json!({
                "expected_revision": 3, "clip": 9, "parent": parent, "keep_at": keep_at
            });
            assert_eq!(
                decode_operation("set_clip_parent", object(arguments))
                    .unwrap()
                    .operation,
                Operation::SetClipParent {
                    clip: ClipId(9),
                    parent: parent.map(ClipId),
                    keep_at: keep_at.map(kinewright_core::TimeCode),
                    offset: None,
                }
            );
        }
        for arguments in [
            serde_json::json!({"expected_revision": 3, "clip": 9, "parent": 4}),
            serde_json::json!({"expected_revision": 3, "clip": 9, "keep_at": 4}),
            serde_json::json!({"expected_revision": 3, "parent": 9, "keep_at": 4}),
            serde_json::json!({"expected_revision": 3, "clip": 9, "parent": 4, "keep_at": 1, "x": 1}),
        ] {
            assert!(decode_operation("set_clip_parent", object(arguments)).is_err());
        }
    }
}
