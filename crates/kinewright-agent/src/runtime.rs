//! Harness-neutral agent runtime contracts.
//!
//! The MCP server exposes this compact contract. The complete editor capability
//! registry remains internal for on-demand discovery and dispatch.

use std::collections::{BTreeSet, HashMap, VecDeque};

use kinewright_core::{
    AssetId, BatchError, Document, IncidentSubject, MAIN_TIMELINE, Operation, TimelineRevision,
    apply_batch,
};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::schema::{INSPECTOR_TOOL_NAMES, operation_tools};

pub const COMPACT_TOOL_NAMES: [&str; 7] = [
    "get_timeline_state",
    "search_capabilities",
    "get_capability",
    "invoke_capability",
    "prepare_edit_plan",
    "commit_edit_plan",
    "discard_edit_plan",
];

/// The six served tools an investigator session is given, a strict subset of
/// [`COMPACT_TOOL_NAMES`] (IN2 §3.3 rule 19, §6 rule 1).
///
/// `discard_edit_plan` is dropped because nothing in a session's path needs it
/// and a smaller surface is a smaller surface. The two `destructiveHint`
/// **carriers** stay — `invoke_capability`, because `get_incidents` and
/// `propose_fix` are reachable only through it, and `commit_edit_plan`,
/// because the branch **is** the proposal and this is how a session writes one.
/// Every non-carrier `destructiveHint` tool is unreachable by construction:
/// none of them is served at all.
pub const INVESTIGATOR_TOOL_NAMES: [&str; 6] = [
    "get_timeline_state",
    "search_capabilities",
    "get_capability",
    "invoke_capability",
    "prepare_edit_plan",
    "commit_edit_plan",
];

const META_CAPABILITY_NAMES: [&str; 7] = [
    "apply_edit_plan",
    "search_capabilities",
    "get_capability",
    "invoke_capability",
    "prepare_edit_plan",
    "commit_edit_plan",
    "discard_edit_plan",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Inspector,
    Planner,
    Action,
    EditOperation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapabilityDescriptor {
    pub name: String,
    pub kind: CapabilityKind,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ToolSurfaceMetrics {
    pub manifest_sha256: [u8; 32],
    pub tool_count: usize,
    pub serialized_bytes: u64,
    pub input_schema_bytes: u64,
    pub description_bytes: u64,
}

impl ToolSurfaceMetrics {
    #[must_use]
    pub fn measure(tools: &[Tool]) -> Self {
        Self {
            manifest_sha256: {
                let hash =
                    kinewright_media::sha256_bytes(&serde_json::to_vec(tools).unwrap_or_default());
                std::array::from_fn(|i| {
                    u8::from_str_radix(&hash[2 * i..2 * i + 2], 16).unwrap_or_default()
                })
            },
            tool_count: tools.len(),
            serialized_bytes: tools
                .iter()
                .map(serialized_len)
                .fold(0, u64::saturating_add),
            input_schema_bytes: tools
                .iter()
                .map(|tool| serialized_len(tool.input_schema.as_ref()))
                .fold(0, u64::saturating_add),
            description_bytes: tools
                .iter()
                .filter_map(|tool| tool.description.as_deref())
                .map(|description| u64::try_from(description.len()).unwrap_or(u64::MAX))
                .fold(0, u64::saturating_add),
        }
    }
}

fn serialized_len<T: Serialize>(value: &T) -> u64 {
    serde_json::to_vec(value).map_or(0, |bytes| u64::try_from(bytes.len()).unwrap_or(u64::MAX))
}

#[must_use]
pub fn compact_tool_names() -> Vec<String> {
    COMPACT_TOOL_NAMES.into_iter().map(str::to_owned).collect()
}

#[must_use]
pub fn capabilities(tools: &[Tool]) -> Vec<CapabilityDescriptor> {
    let operation_names = operation_tools()
        .map(|definitions| {
            definitions
                .into_iter()
                .map(|definition| definition.tool.name.into_owned())
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    tools
        .iter()
        .filter(|tool| !META_CAPABILITY_NAMES.contains(&tool.name.as_ref()))
        .map(|tool| CapabilityDescriptor {
            name: tool.name.to_string(),
            kind: capability_kind(tool.name.as_ref(), &operation_names),
            summary: tool
                .description
                .as_deref()
                .map(first_sentence)
                .unwrap_or_default(),
        })
        .collect()
}

#[must_use]
pub fn search_capabilities(
    tools: &[Tool],
    query: Option<&str>,
    kinds: &[CapabilityKind],
    limit: usize,
) -> Vec<CapabilityDescriptor> {
    let query = query.map(str::trim).filter(|query| !query.is_empty());
    capabilities(tools)
        .into_iter()
        .filter(|capability| kinds.is_empty() || kinds.contains(&capability.kind))
        .filter(|capability| {
            query.is_none_or(|query| {
                let query = query.to_ascii_lowercase();
                let haystack = format!(
                    "{} {}",
                    capability
                        .name
                        .to_ascii_lowercase()
                        .replace(['_', '-'], " "),
                    capability.summary.to_ascii_lowercase()
                );
                haystack.contains(&query)
                    || query.split_whitespace().all(|term| haystack.contains(term))
            })
        })
        .take(limit.clamp(1, 100))
        .collect()
}

/// Capabilities whose kind cannot be inferred from their name prefix.
///
/// Name prefixes are a convenience, not a contract: `analyze_color_shot` and
/// `render_color_proof` are read-only evidence tools that would otherwise be
/// advertised as `Action` and be filtered out of an inspection-only search.
/// Every entry here must agree with the tool's own `read_only()` annotation.
const CAPABILITY_KIND_OVERRIDES: &[(&str, CapabilityKind)] = &[
    ("check_dialogue_cut", CapabilityKind::Inspector),
    ("analyze_color_shot", CapabilityKind::Inspector),
    ("render_color_proof", CapabilityKind::Inspector),
    // CC4 §8: `list_look_assets` is read-only LUT-asset evidence.
    ("list_look_assets", CapabilityKind::Inspector),
    ("list_graphics", CapabilityKind::Inspector),
    ("inspect_grade_matte", CapabilityKind::Inspector),
    ("motion_track", CapabilityKind::Inspector),
    ("inspect_interchange", CapabilityKind::Inspector),
    ("preview_solo", CapabilityKind::Inspector),
];

fn capability_kind(name: &str, operation_names: &BTreeSet<String>) -> CapabilityKind {
    if operation_names.contains(name) {
        return CapabilityKind::EditOperation;
    }
    if let Some((_, kind)) = CAPABILITY_KIND_OVERRIDES
        .iter()
        .find(|(override_name, _)| *override_name == name)
    {
        return *kind;
    }
    if name.starts_with("plan_") {
        return CapabilityKind::Planner;
    }
    if name.starts_with("get_") || name == "search_media" || name.starts_with("track_") {
        return CapabilityKind::Inspector;
    }
    CapabilityKind::Action
}

/// The first sentence of a description, up to and including its first `.`.
///
/// `pub(crate)` because it is what `get_capability` and `search_capabilities`
/// publish, so a tool asserting "my load-bearing clause is in the first
/// sentence" has to ask this function rather than re-spell its rule
/// (AU5 §4.1 rule 76).
pub(crate) fn first_sentence(description: &str) -> String {
    let end = description
        .find('.')
        .map_or(description.len(), |index| index + 1);
    description[..end].to_owned()
}

/// The destructive `Operation` variants, in one place.
///
/// Three readers, one list (IN2 §6 rule 3): [`EditPlanPreview`]'s reporting
/// filter, `propose_fix`'s check (ii) over a branch's applied operations, and
/// the confirmation broker's gate in both description functions. Before IN2
/// the broker matched three of the seven inline and `EditPlanPreview` matched
/// all seven separately, so `RemoveBin`, `RemoveStringOut`, `RemoveSyncGroup`
/// and `RemoveAudioBus` destroyed a bin, a string-out, a sync group or a bus
/// with no confirmation at all. A named predicate is what stops the two lists
/// drifting apart again. `RemoveComposite` is the eighth, and an edit inside a
/// composite shot is as destructive as the same edit outside one. A paste is
/// destructive when it also removes clips. A new project format is too: it
/// removes nothing, but it rewrites clips across the whole project.
#[must_use]
pub fn is_destructive_operation(operation: &Operation) -> bool {
    matches!(
        operation.edit(),
        Operation::PasteClips { remove, .. } if !remove.is_empty()
    ) || matches!(
        operation.edit(),
        Operation::DeleteClip { .. }
            | Operation::RippleDeleteClip { .. }
            | Operation::RemoveTrack { .. }
            | Operation::RemoveBin { .. }
            | Operation::RemoveStringOut { .. }
            | Operation::RemoveSyncGroup { .. }
            | Operation::RemoveAudioBus { .. }
            | Operation::RemoveComposite { .. }
            | Operation::SetMotionTrack { track: None, .. }
            | Operation::SetProjectFormat { .. }
    )
}

#[must_use]
pub fn is_invocable_capability(name: &str) -> bool {
    (crate::dialogue_tools::SERVE_DIALOGUE_TOOLS
        && crate::dialogue_tools::TOOL_NAMES.contains(&name))
        || crate::writer_host::task_mcp::is_capability(name)
        || (INSPECTOR_TOOL_NAMES.contains(&name)
            && !matches!(
                name,
                "apply_edit_plan"
                    | "search_capabilities"
                    | "get_capability"
                    | "invoke_capability"
                    | "prepare_edit_plan"
                    | "commit_edit_plan"
                    | "discard_edit_plan"
            ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct PreparedPlanId(pub u64);

impl std::fmt::Display for PreparedPlanId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EditPlanPreview {
    pub expected_revision: TimelineRevision,
    pub operation_count: usize,
    /// Tracks and clips are counted across the main timeline and every
    /// composite shot, so an edit inside a shot shows here too. The duration is
    /// the main timeline's.
    pub before_tracks: usize,
    pub after_tracks: usize,
    pub before_clips: usize,
    pub after_clips: usize,
    pub before_duration_frames: i64,
    pub after_duration_frames: i64,
    pub destructive_operations: Vec<String>,
    /// What new picture sizes do, for a plan that has any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_change: Option<Value>,
    /// Layers that the plan moves in time against a parent with keys, so that
    /// they are carried elsewhere: how many, and the first of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_of_step: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct PreparedEditPlan {
    pub id: PreparedPlanId,
    pub expected_revision: TimelineRevision,
    pub operations: Vec<Operation>,
    pub preview: EditPlanPreview,
    /// Source assets referenced by operations whose correctness depends on a
    /// live verified media observation. This is runtime-only plan metadata;
    /// source availability must never be persisted in the project document.
    pub(crate) referenced_source_assets: BTreeSet<AssetId>,
}

#[derive(Debug)]
pub(crate) struct PreparedPlanStore {
    capacity: usize,
    next_id: u64,
    order: VecDeque<PreparedPlanId>,
    plans: HashMap<PreparedPlanId, PreparedEditPlan>,
}

impl Default for PreparedPlanStore {
    fn default() -> Self {
        Self::with_capacity(64)
    }
}

impl PreparedPlanStore {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_id: 1,
            order: VecDeque::new(),
            plans: HashMap::new(),
        }
    }

    pub(crate) fn prepare_operations(
        &mut self,
        expected_revision: TimelineRevision,
        actual_revision: TimelineRevision,
        document: &Document,
        operations: Vec<Operation>,
    ) -> Result<PreparedEditPlan, PreparePlanError> {
        if expected_revision != actual_revision {
            return Err(PreparePlanError::RevisionConflict {
                expected: expected_revision,
                actual: actual_revision,
            });
        }
        if let Some(reason) = operations.iter().find_map(editor_only_refusal) {
            return Err(PreparePlanError::UnsupportedOperation(reason.into()));
        }
        if operations
            .iter()
            .any(|operation| matches!(operation.edit(), Operation::RelinkAsset { .. }))
        {
            return Err(PreparePlanError::UnsupportedOperation(
                "RelinkAsset is only available through relink_media, which probes and hashes the replacement path before applying it".to_owned(),
            ));
        }
        if operations
            .iter()
            .any(|operation| matches!(operation.edit(), Operation::AddLutAsset { .. }))
        {
            return Err(PreparePlanError::UnsupportedOperation(
                "AddLutAsset is only available through import_lut_asset, which parses, hashes, and stores the .cube bytes before registering the record".to_owned(),
            ));
        }
        if let Some(refusal) = operations.iter().find_map(catalog_refusal) {
            return Err(PreparePlanError::UnsupportedOperation(refusal.to_owned()));
        }
        let mut candidate = document.clone();
        apply_batch(&mut candidate, &operations).map_err(|error| {
            match misplaced_edit_hint(document, &operations, &error) {
                Some(hint) => PreparePlanError::MisplacedEdit { error, hint },
                None => PreparePlanError::InvalidPlan(error),
            }
        })?;
        let id = PreparedPlanId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let plan = PreparedEditPlan {
            id,
            expected_revision,
            preview: plan_preview(expected_revision, document, &candidate, &operations),
            referenced_source_assets: referenced_source_assets(&operations),
            operations,
        };
        self.plans.insert(id, plan.clone());
        self.order.push_back(id);
        while self.plans.len() > self.capacity {
            if let Some(expired) = self.order.pop_front() {
                self.plans.remove(&expired);
            }
        }
        Ok(plan)
    }

    pub(crate) fn get(&self, id: PreparedPlanId) -> Option<PreparedEditPlan> {
        self.plans.get(&id).cloned()
    }

    pub(crate) fn take(&mut self, id: PreparedPlanId) -> Option<PreparedEditPlan> {
        let plan = self.plans.remove(&id);
        if plan.is_some() {
            self.order.retain(|candidate| *candidate != id);
        }
        plan
    }

    pub(crate) fn discard(&mut self, id: PreparedPlanId) -> bool {
        self.take(id).is_some()
    }
}

fn plan_preview(
    expected_revision: TimelineRevision,
    before: &Document,
    after: &Document,
    operations: &[Operation],
) -> EditPlanPreview {
    EditPlanPreview {
        expected_revision,
        operation_count: operations.len(),
        before_tracks: before.every_track().count(),
        after_tracks: after.every_track().count(),
        before_clips: before.every_clip().count(),
        after_clips: after.every_clip().count(),
        before_duration_frames: before.duration.0,
        after_duration_frames: after.duration.0,
        destructive_operations: operations
            .iter()
            .filter(|operation| is_destructive_operation(operation))
            .map(|operation| crate::schema::operation_tool_name(operation.edit()).to_owned())
            .collect(),
        size_change: crate::project_format::preview(before, operations),
        out_of_step: out_of_step(before, after),
    }
}

fn out_of_step(before: &Document, after: &Document) -> Option<Value> {
    const SHOWN: usize = 32;
    let layers = kinewright_core::slipped_layers(before, after);
    (!layers.is_empty()).then(|| {
        let clips = &layers[..layers.len().min(SHOWN)];
        serde_json::json!({"count": layers.len(), "clips": clips})
    })
}

pub(crate) fn decode_edit(value: Value) -> serde_json::Result<Operation> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    enum ColorEdit {
        SetColorContext {
            #[serde(deserialize_with = "kinewright_core::ColorContext::deserialize_for_edit")]
            color_context: kinewright_core::ColorContext,
        },
    }
    if value.get("SetColorContext").is_none() {
        return serde_json::from_value(value);
    }
    let ColorEdit::SetColorContext { color_context } = serde_json::from_value(value)?;
    Ok(Operation::SetColorContext { color_context })
}

pub(crate) fn decode_plan_operation_value(value: Value) -> Result<Operation, String> {
    if let Value::String(serialized) = &value {
        let parsed = serde_json::from_str::<Value>(serialized)
            .map_err(|error| format!("stringified operation is not valid JSON: {error}"))?;
        return decode_plan_operation_value(parsed);
    }
    decode_plan_operation_object(value)
}

pub(crate) fn decode_plan_operation_object(value: Value) -> Result<Operation, String> {
    let value = normalize_shot_edit(value)?;
    if let Ok(operation) = decode_edit(value.clone()) {
        return Ok(operation);
    }
    let Value::Object(mut object) = value else {
        return Err("operation must be an object".to_owned());
    };
    if let Some(op) = object.remove("op") {
        let op = op
            .as_str()
            .ok_or_else(|| "operation op must be a snake_case string".to_owned())?;
        let variant = snake_to_pascal(op);
        let tagged = Value::Object(serde_json::Map::from_iter([(
            variant,
            Value::Object(object),
        )]));
        return decode_edit(tagged).map_err(|error| error.to_string());
    }
    if object.len() == 1 {
        let (name, payload) = object.into_iter().next().expect("length checked");
        let variant = snake_to_pascal(&name);
        let tagged = Value::Object(serde_json::Map::from_iter([(variant, payload)]));
        return decode_edit(tagged).map_err(|error| error.to_string());
    }
    Err("operation must use the generated enum envelope or include an op field".to_owned())
}

/// Read the operation held by an `InComposite` with the same forgiving forms as
/// one standing alone.
pub(crate) fn normalize_shot_edit(mut value: Value) -> Result<Value, String> {
    let Value::Object(object) = &mut value else {
        return Ok(value);
    };
    let is_shot_edit = |name: &str| snake_to_pascal(name) == "InComposite";
    let payload = if object
        .get("op")
        .and_then(Value::as_str)
        .is_some_and(is_shot_edit)
    {
        Some(object)
    } else if object.len() == 1 {
        object
            .iter_mut()
            .next()
            .filter(|(name, _)| is_shot_edit(name))
            .and_then(|(_, payload)| payload.as_object_mut())
    } else {
        None
    };
    if let Some(inner) = payload.and_then(|payload| payload.get_mut("operation")) {
        *inner = shot_edit_operation(inner.take())?;
    }
    Ok(value)
}

/// One operation to apply inside a composite shot, in its canonical form.
///
/// Another `InComposite` is refused here rather than read, so a deeply wrapped
/// argument costs nothing. Core refuses it as well.
pub(crate) fn shot_edit_operation(value: Value) -> Result<Value, String> {
    let nested = |name: &str| snake_to_pascal(name) == "InComposite";
    let value = match value {
        Value::String(text) => serde_json::from_str::<Value>(&text)
            .map_err(|error| format!("the operation inside in_composite is not JSON: {error}"))?,
        value => value,
    };
    if let Value::Object(object) = &value
        && (object.get("op").and_then(Value::as_str).is_some_and(nested)
            || object.keys().any(|name| nested(name)))
    {
        return Err(
            "in_composite cannot hold another in_composite; name the inner shot directly"
                .to_owned(),
        );
    }
    let operation = decode_plan_operation_value(value)
        .map_err(|error| format!("the operation inside in_composite: {error}"))?;
    serde_json::to_value(operation).map_err(|error| error.to_string())
}

pub(crate) const MODEL_CATALOG_REFUSAL: &str =
    "Model catalog edits are unavailable. Use import_model to register a verified GLB.";

pub(crate) const BLENDER_SCENE_REFUSAL: &str =
    "Blender scene edits are unavailable. Use inspect_blender_scene to register a checked scene.";

pub(crate) fn editor_only_refusal(operation: &Operation) -> Option<&'static str> {
    match operation.edit() {
        Operation::OverwriteMove { .. } => Some("OverwriteMove requires a timeline drop"),
        Operation::SwapTracks { .. } => Some("Change track order in the editor"),
        _ => None,
    }
}

/// Models and Blender scenes name stored files, so only the tool that checked
/// and copied a file may record it.
pub(crate) fn catalog_refusal(operation: &Operation) -> Option<&'static str> {
    match operation.edit() {
        Operation::AddModelAsset { .. }
        | Operation::UpdateModelAsset { .. }
        | Operation::RemoveModelAsset { .. } => Some(MODEL_CATALOG_REFUSAL),
        Operation::SetBlenderScene { .. } => Some(BLENDER_SCENE_REFUSAL),
        _ => None,
    }
}

/// The capability that writes `operation`, when a hand-written one is refused.
/// Planners hand their operations straight to `prepare_operations`, which does
/// not ask.
pub(crate) fn written_by_a_planner(operation: &Operation) -> Option<&'static str> {
    match operation.edit() {
        Operation::SetMotionTrack { .. } => Some("Manage saved tracks through motion_track."),
        Operation::AddSampleAudio { .. } | Operation::EditSampleAudio { .. } => {
            Some("Sample edits require a measured recording.")
        }
        Operation::PasteClips { .. } => Some("Paste clips through plan_paste_clips."),
        _ => catalog_refusal(operation),
    }
}

pub(crate) fn decode_plan_operations(
    values: Vec<Value>,
) -> Result<Vec<Operation>, PreparePlanError> {
    values
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            decode_plan_operation_value(value)
                .and_then(|operation| match written_by_a_planner(&operation) {
                    Some(refusal) => Err(refusal.to_owned()),
                    None => Ok(operation),
                })
                .map_err(|error| PreparePlanError::InvalidOperation {
                    op_number: index + 1,
                    error,
                })
        })
        .collect()
}

/// Why a refused plan could not find its clip or track, when the reason is that
/// it lives on another timeline of the project.
pub(crate) fn misplaced_edit_hint(
    document: &Document,
    operations: &[Operation],
    error: &BatchError,
) -> Option<String> {
    let BatchError::OperationFailed { op_number, .. } = error else {
        return None;
    };
    let index = op_number.checked_sub(1)?;
    let mut candidate = document.clone();
    if index > 0 {
        apply_batch(&mut candidate, operations.get(..index)?).ok()?;
    }
    misplaced_operation_hint(&candidate, operations.get(index)?)
}

/// [`misplaced_edit_hint`] for one operation against `document` as it stands.
pub(crate) fn misplaced_operation_hint(
    document: &Document,
    operation: &Operation,
) -> Option<String> {
    let (subject, found) = match operation.incident_subject() {
        IncidentSubject::Clip(id) => (format!("Clip {id}"), document.timeline_of_clip(id)?),
        IncidentSubject::Track(id) => (
            format!("Track {id}"),
            document
                .timelines()
                .find(|timeline| timeline.tracks.iter().any(|track| track.id == id))?
                .id,
        ),
        _ => return None,
    };
    if found == operation.timeline(document.timeline_id()) {
        return None;
    }
    Some(if found == MAIN_TIMELINE {
        format!("{subject} is on the main timeline, so send this operation without in_composite.")
    } else {
        format!(
            "{subject} is inside composite shot {found}, so wrap this operation in in_composite with composite {found}."
        )
    })
}

/// How an operation is named in a report: an edit inside a shot says which edit
/// and which shot.
pub(crate) fn operation_label(operation: &Operation) -> std::borrow::Cow<'static, str> {
    let name = crate::schema::operation_tool_name(operation.edit());
    match operation {
        Operation::InComposite { composite, .. } => {
            format!("{name} in composite {composite}").into()
        }
        _ => name.into(),
    }
}

fn referenced_source_assets(operations: &[Operation]) -> BTreeSet<AssetId> {
    operations
        .iter()
        .filter_map(|operation| match operation.edit() {
            Operation::PatchedThreePointEdit { asset, .. }
            | Operation::AddSampleAudio { asset, .. } => Some(*asset),
            _ => None,
        })
        .collect()
}

fn snake_to_pascal(value: &str) -> String {
    value
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut characters = part.chars();
            characters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(characters).collect()
            })
        })
        .collect()
}

#[derive(Debug, Error)]
pub(crate) enum PreparePlanError {
    #[error("{0}")]
    Refused(String),
    #[error("timeline revision conflict: expected {expected}, actual {actual}")]
    RevisionConflict {
        expected: TimelineRevision,
        actual: TimelineRevision,
    },
    #[error("operation {op_number} could not be decoded: {error}")]
    InvalidOperation { op_number: usize, error: String },
    #[error("edit plan contains an unsupported operation: {0}")]
    UnsupportedOperation(String),
    #[error("edit plan is invalid: {0}")]
    InvalidPlan(BatchError),
    #[error("edit plan is invalid: {error}. {hint}")]
    MisplacedEdit { error: BatchError, hint: String },
}

impl From<String> for PreparePlanError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

/// Full serialized tool-result sizes. Provider request identities remain unobserved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ResultSizeMetrics {
    pub requests: u64,
    pub count: u64,
    pub bytes: u64,
    pub results: Vec<ResultSize>,
    pub incomplete: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResultSize {
    pub host_call: u64,
    pub tool: &'static str,
    pub bytes: u64,
}
impl ResultSizeMetrics {
    pub(crate) fn begin(&mut self) {
        self.requests = self.requests.saturating_add(1);
    }
    pub(crate) fn record(&mut self, tool: &'static str, bytes: Option<u64>) {
        self.count = self.count.saturating_add(1);
        if let Some(bytes) = bytes {
            self.bytes = self.bytes.saturating_add(bytes);
            if self.results.len() < kinewright_project::usage_measurement::DETAILS {
                self.results.push(ResultSize {
                    host_call: self.count,
                    tool,
                    bytes,
                });
            } else {
                self.incomplete = true;
            }
        } else {
            self.incomplete = true;
        }
    }
}

pub(crate) fn serialized_size(value: &impl Serialize) -> Option<u64> {
    struct Counter(u64);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| std::io::Error::other("size overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).ok()?;
    Some(counter.0)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kinewright_core::{ClipId, Marker, MarkerId, TimeCode};
    use rmcp::model::JsonObject;
    use serde_json::json;

    use super::*;

    #[test]
    fn compact_operation_decoding_is_runtime_owned() {
        assert_eq!(
            decode_plan_operation_value(json!({
                "op": "split_clip",
                "clip": 7,
                "at": 30
            }))
            .unwrap(),
            Operation::SplitClip {
                clip: ClipId(7),
                at: TimeCode(30),
            }
        );
    }

    #[test]
    fn stringified_operation_objects_are_tolerated_at_the_agent_boundary() {
        assert_eq!(
            decode_plan_operation_value(Value::String(
                r#"{"op":"split_clip","clip":7,"at":30}"#.to_owned(),
            ))
            .unwrap(),
            Operation::SplitClip {
                clip: ClipId(7),
                at: TimeCode(30),
            }
        );
        assert!(
            decode_plan_operation_value(Value::String("not json".to_owned()))
                .unwrap_err()
                .starts_with("stringified operation is not valid JSON")
        );
    }

    #[test]
    fn capability_search_is_bounded_and_kind_filtered() {
        let tools = vec![
            Tool::new(
                "get_frame_at",
                "Render one frame.",
                Arc::new(JsonObject::new()),
            ),
            Tool::new(
                "queue_export",
                "Queue a delivery export.",
                Arc::new(JsonObject::new()),
            ),
        ];
        let result = search_capabilities(&tools, Some("frame"), &[CapabilityKind::Inspector], 10);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "get_frame_at");
    }

    #[test]
    fn prepared_plan_store_rejects_stale_and_invalid_plans() {
        let document = Document::default();
        let mut store = PreparedPlanStore::default();
        assert!(matches!(
            store.prepare_operations(
                TimelineRevision(1),
                TimelineRevision(2),
                &document,
                vec![Operation::DeleteClip { clip: ClipId(1) }],
            ),
            Err(PreparePlanError::RevisionConflict { .. })
        ));
        assert!(matches!(
            store.prepare_operations(
                TimelineRevision(2),
                TimelineRevision(2),
                &document,
                vec![Operation::DeleteClip { clip: ClipId(1) }],
            ),
            Err(PreparePlanError::InvalidPlan(_))
        ));
    }

    #[test]
    fn prepared_plan_store_rejects_relink_without_media_preflight() {
        let document = Document::default();
        let operation = Operation::RelinkAsset {
            asset: kinewright_core::AssetId(1),
            candidate: kinewright_core::RelinkCandidate {
                path: std::path::PathBuf::from("replacement.mp4"),
                fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                kind: kinewright_core::MediaKind::Video,
                fps: kinewright_core::Rational::new(30, 1).unwrap(),
                duration: kinewright_core::TimeCode(30),
                resolution: Some((320, 180)),
            },
            allow_unverified_source: true,
        };
        let mut store = PreparedPlanStore::default();
        assert!(matches!(
            store.prepare_operations(
                TimelineRevision::default(),
                TimelineRevision::default(),
                &document,
                vec![operation],
            ),
            Err(PreparePlanError::UnsupportedOperation(_))
        ));
    }

    #[test]
    fn a_plan_cannot_register_a_blender_scene() {
        let register = Operation::SetBlenderScene {
            scene: kinewright_core::BlenderScene {
                id: kinewright_core::BlenderSceneId(1),
                sha256: "e".repeat(64),
                byte_len: 9,
                title: "phone".into(),
                source_path: "phone.blend".into(),
            },
            previous_sha256: None,
        };
        for operation in [
            register.clone(),
            register.inside(kinewright_core::CompositeId(1)),
        ] {
            let written = serde_json::to_value(&operation).unwrap();
            let error = decode_plan_operations(vec![written]).unwrap_err();
            assert!(
                error.to_string().contains("inspect_blender_scene"),
                "{error}"
            );
            assert!(matches!(
                PreparedPlanStore::default().prepare_operations(
                    TimelineRevision::default(),
                    TimelineRevision::default(),
                    &Document::default(),
                    vec![operation],
                ),
                Err(PreparePlanError::UnsupportedOperation(_))
            ));
        }
    }

    #[test]
    fn prepared_plan_store_consumes_a_plan_once() {
        let mut document = Document::default();
        document.tracks.push(kinewright_core::Track {
            id: kinewright_core::TrackId(1),
            kind: kinewright_core::TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        let mut store = PreparedPlanStore::default();
        let plan = store
            .prepare_operations(
                TimelineRevision(0),
                TimelineRevision(0),
                &document,
                vec![Operation::AddMarker {
                    marker: Marker {
                        id: MarkerId(1),
                        position: TimeCode::ZERO,
                        label: "Review".to_owned(),
                        color_token: 0,
                    },
                }],
            )
            .unwrap();
        assert_eq!(store.take(plan.id).unwrap().id, plan.id);
        assert!(store.take(plan.id).is_none());
    }

    #[test]
    fn prepared_plan_store_accepts_server_built_operations_without_json_round_trip() {
        let document = Document::default();
        let operation = Operation::AddMarker {
            marker: Marker {
                id: MarkerId(1),
                position: TimeCode::ZERO,
                label: "Review".to_owned(),
                color_token: 0,
            },
        };
        let mut store = PreparedPlanStore::default();

        let plan = store
            .prepare_operations(
                TimelineRevision::default(),
                TimelineRevision::default(),
                &document,
                vec![operation.clone()],
            )
            .unwrap();

        assert_eq!(plan.operations, vec![operation]);
        assert_eq!(plan.preview.operation_count, 1);
        assert_eq!(store.get(plan.id).unwrap().id, plan.id);
    }
    #[test]
    fn read_only_capabilities_are_never_advertised_as_actions() {
        let tools = crate::server::capability_registry_tools();
        let capabilities = capabilities(&tools);
        assert!(!capabilities.is_empty());
        for tool in &tools {
            let read_only = tool
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint)
                == Some(true);
            if !read_only {
                continue;
            }
            let Some(capability) = capabilities
                .iter()
                .find(|capability| capability.name == tool.name.as_ref())
            else {
                continue;
            };
            assert!(
                matches!(
                    capability.kind,
                    CapabilityKind::Inspector | CapabilityKind::Planner
                ),
                "{} is annotated read_only but is advertised as {:?}",
                capability.name,
                capability.kind
            );
        }
        let kind_of = |name: &str| {
            capabilities
                .iter()
                .find(|capability| capability.name == name)
                .map(|capability| capability.kind)
        };
        assert_eq!(
            kind_of("analyze_color_shot"),
            Some(CapabilityKind::Inspector)
        );
        assert_eq!(
            kind_of("render_color_proof"),
            Some(CapabilityKind::Inspector)
        );
    }
}
