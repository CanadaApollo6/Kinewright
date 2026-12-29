use std::{collections::BTreeMap, sync::Arc};

use eframe::egui;
use kinewright_core::{
    AutomationCurve, BlendMode, COLOR_CURVE_COORDINATE_MAX, COLOR_CURVE_COORDINATE_MIN,
    COLOR_CURVE_MAX_POINTS, COLOR_CURVE_MIN_POINTS, COLOR_CURVE_WHITE_BASIS_POINTS,
    COLOR_NODE_BYPASS_PARAMETER, Clip, ClipContent, ClipId, ColorCurveChannel, ColorNodeKind,
    ColorStage, ColorWheelChannel, ColorWheelControl, ColorWheelControlSet, ColorWheelsParams,
    Document, EFFECT_DESCRIPTORS, Effect, EffectId, IncidentCode, IncidentSubject, Keyframe,
    KeyframeInterpolation, LUT_ASSET_ID_PARAMETER, LUT_INPUT_ENCODING_PARAMETER,
    LUT_MIX_BASIS_POINTS_MAX, LUT_MIX_PARAMETER, LabelIncident, LutAsset, LutAssetId,
    LutAssetSource, LutAvailabilityKind, LutAvailabilityStatus, LutNodeParams,
    MARKER_COLOR_TOKEN_COUNT, MATTE_MIX_BASIS_POINTS_MAX, MATTE_WINDOW_LIMIT, MAX_KEY_FRAME_OFFSET,
    Marker, MarkerId, MatteParams, MatteQualifierParams, MatteWindowParams, MediaKind, Operation,
    ParamValue, ResolvedCurves, TITLE_COLORS, TITLE_FONT_SIZES, TITLE_MAX_WORDS,
    TRANSITION_DESCRIPTORS, TimeCode, Title, TitleAlignment, TitlePosition, TrackKind, Transition,
    WorkingReference, WorkingSpace, color_node_inactive_reason, effect_compatibility_stage,
    envelope_coalesce_key, is_audio_effect, is_hold_only_parameter, is_legacy_display_effect,
    is_lut_color_node, is_matte_capable_color_node, is_matte_parameter,
};
use kinewright_media::BuiltinLook;

use crate::{
    app::KinewrightApp,
    color_wheel_widget::{self, ColorWheelState, color_wheel},
    curve_editor_widget::{self, curve_editor},
    display_text::{DETAIL_CHARS, ROW_CHARS, copyable_label, display_text},
    matte_overlay_ui::{MatteHit, MatteTarget},
    media_workflow::{LutReplacement, paint_source_status, source_display_state},
    theme::{self, color, size, space, type_size},
    timeline_ui::{is_internal_marker, linked_members, linked_transition_operations},
    viewer_tool::{ToolChoice, ViewerTool},
};

mod color_keys;
mod generated_section;
use generated_section::{model_section, particle_section, shape_section};
mod hdr;
pub(crate) use hdr::HdrLut;
pub(crate) mod key_card;
pub(crate) mod mask_card;
#[cfg(test)]
pub(crate) mod model_tests;
mod motion_graph;
mod sample_editor;
#[cfg(test)]
mod sample_editor_tests;
pub(crate) use motion_graph::graph_has_focus;
pub(crate) use sample_editor::SampleEditor;

const INSPECTOR_MAX_HEIGHT: f32 = 360.0;

/// The incident code a refused inspector action carries.
///
/// The default, and the only code before AU5: every caller of
/// [`InspectorEdits::push_error`] was a look card. `IN1b` §5.4 rule 27 types
/// this at the producer rather than at the sink, which is what turns *n*
/// refusals under one category into *n* observations the incident key can
/// collapse.
pub(crate) const LOOK_INCIDENT_CODE: IncidentCode = IncidentCode::Label(LabelIncident::Look);

/// Edits gathered from one inspector frame.
///
/// A dragged slider emits one operation per frame so the preview stays live.
/// `coalesce_key` marks those frames so the whole drag lands in a single undo
/// entry; a frame that also carries a discrete edit (a button, a typed value)
/// drops the key and becomes an ordinary batch.
#[derive(Debug, Default)]
pub(crate) struct InspectorEdits {
    operations: Vec<Operation>,
    coalesce_key: Option<String>,
    /// All controls owned by this complete requested batch equal the accepted document.
    matches_document: bool,
    /// Set on the frame a drag begins so the app opens a fresh gesture
    /// identity. Without it a second drag over the same control would merge
    /// into the previous drag's undo entry.
    gesture_started: bool,
    /// Look actions the card cannot express as operations because they need a
    /// file dialog, a worker thread, or a window (CC4 §7). Collected here so
    /// every card stays a pure function of the document and is testable
    /// without an egui context.
    look_requests: Vec<LookRequest>,
    /// The A/B hold that is live at the end of this frame, if any.
    ///
    /// The app mirrors it so a card that stops rendering mid-hold — the panel
    /// collapsed, the tab switched, the clip deselected — cannot leave
    /// `bypass = 1` written in the document with nothing left to release it
    /// (CC4 §7).
    ab_hold: Option<AbHoldRecord>,
    /// The card that released an A/B hold itself this frame, which retires the
    /// app's mirror without a second restore.
    ab_released: Option<(ClipId, EffectId)>,
    /// The matte sections expanded this frame (CC5 §6).
    ///
    /// The viewer renders before the inspector, so it reads the previous
    /// frame's report: a card that stops rendering therefore stops the overlay
    /// on the next frame rather than leaving the viewer eating pointer input.
    matte_expanded: Vec<MatteTarget>,
    matte_choice: Option<MatteTarget>,
    track_window: Option<(MatteTarget, usize)>,
    /// The window a card asked the overlay to select, with the window count
    /// the card could see, so the overlay can clamp the request (CC5 §6).
    matte_selected_window: Option<(usize, usize)>,
    /// Which incident code this frame's refusals carry.
    ///
    /// `None` is the inspector's own `look_unclassified`, which every CC4–CC6
    /// caller wants. AU5 §6.4 rule 129 gave `push_error` its first caller
    /// outside the look cards, and a room-tone refusal filed under "Look" is a
    /// message landing under a lie.
    incident_code: Option<IncidentCode>,
    /// The playhead frame a MOTION nav button requested this frame (MO1 R22).
    playhead_request: Option<TimeCode>,
    /// The clip a MOTION "Plan move…" button targeted this frame (MO1 R25).
    motion_plan_request: Option<ClipId>,
    graph_edit: Option<ClipId>,
    /// The clip (and full-res flag) a header "Solo" button targeted (MO2 R26).
    solo_request: Option<(ClipId, bool)>,
    /// Refusals a card produced while building a batch, for the app's error
    /// log.
    ///
    /// Drawing them inline inside the click branch showed them for exactly one
    /// frame — the frame the pointer was released — so a failed action looked
    /// like a control that simply did nothing. They travel out with the rest
    /// of the frame's edits instead, and land where every other failure does.
    errors: Vec<String>,
    /// The viewer tool a card opened, or closed, this frame.
    viewer_tool_choice: Option<ToolChoice>,
    /// The open viewer tool whose card was drawn this frame.
    viewer_tool_report: Option<ViewerTool>,
}

/// One live A/B hold, as the card reports it (CC4 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AbHoldRecord {
    pub(crate) clip: ClipId,
    pub(crate) effect: EffectId,
    /// The `bypass` value captured on the press, which the release restores.
    pub(crate) restore: i64,
}

/// One live A/B hold as the app mirrors it, bound to the project it belongs to.
///
/// The session id is not decoration: a hold survives a project switch, and
/// restoring it into whatever project happens to be focused would write a
/// bypass into a document that never had one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MirroredAbHold {
    pub(crate) session: u64,
    pub(crate) record: AbHoldRecord,
}

/// One look action the inspector asks the app to perform after the frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LookRequest {
    /// Import a `.cube` and bind a new node of this stage to it.
    Import {
        clip: ClipId,
        stage: ColorStage,
        authored_space: WorkingSpace,
    },
    /// `Locate file…`: hash-checked restore of an asset's store bytes.
    Locate { lut_asset: LutAssetId },
    /// `Replace…`: import a different LUT and retarget this node.
    Replace(LutReplacement),
    /// Open the look browser for one clip, optionally targeting a node.
    Browse {
        clip: ClipId,
        effect: Option<EffectId>,
    },
    /// Convert one legacy `cube_lut` whose external path must be imported
    /// into the store before the batch can be built (CC4 §9).
    ConvertLegacyCube {
        clip: ClipId,
        effect: EffectId,
        path: std::path::PathBuf,
    },
}

impl InspectorEdits {
    /// Record a discrete edit. Discrete edits are never coalesced.
    pub(crate) fn push(&mut self, operation: Operation) {
        self.push_value(operation, false);
    }

    pub(crate) fn push_value(&mut self, operation: Operation, unchanged: bool) {
        self.coalesce_key = None;
        self.matches_document = if self.operations.is_empty() {
            unchanged
        } else {
            self.matches_document && unchanged
        };
        self.operations.push(operation);
    }

    pub(crate) fn extend(&mut self, operations: impl IntoIterator<Item = Operation>) {
        let before = self.operations.len();
        self.operations.extend(operations);
        if self.operations.len() != before {
            self.coalesce_key = None;
            self.matches_document = false;
        }
    }

    /// Record one frame of a live control gesture.
    #[cfg(test)]
    pub(crate) fn push_live(&mut self, operation: Operation, coalesce_key: String) {
        self.push_live_value(operation, coalesce_key, false);
    }

    pub(crate) fn push_live_value(
        &mut self,
        operation: Operation,
        coalesce_key: String,
        unchanged: bool,
    ) {
        if self.operations.is_empty() {
            self.coalesce_key = Some(coalesce_key);
            self.matches_document = unchanged;
        } else {
            self.matches_document &= unchanged;
        }
        self.operations.push(operation);
    }

    /// Record one frame of a live control gesture that needs several
    /// operations to express a single value, such as a speed change that also
    /// retimes the linked audio.
    #[cfg(test)]
    pub(crate) fn extend_live(
        &mut self,
        operations: impl IntoIterator<Item = Operation>,
        coalesce_key: String,
    ) {
        self.extend_live_value(operations, coalesce_key, false);
    }

    pub(crate) fn extend_live_value(
        &mut self,
        operations: impl IntoIterator<Item = Operation>,
        coalesce_key: String,
        unchanged: bool,
    ) {
        let before = self.operations.len();
        self.operations.extend(operations);
        if before == 0 && self.operations.len() != before {
            self.coalesce_key = Some(coalesce_key);
            self.matches_document = unchanged;
        } else if self.operations.len() != before {
            self.matches_document &= unchanged;
        }
    }

    pub(crate) fn begin_gesture(&mut self) {
        self.gesture_started = true;
    }

    /// Record a look action that needs the app: a dialog, a worker, a window.
    fn push_look(&mut self, request: LookRequest) {
        self.look_requests.push(request);
    }

    /// Ask the app to move the playhead (MO1 R22 prev/next-key navigation).
    /// The last request in the frame wins; cards never touch app state.
    pub(crate) fn request_playhead(&mut self, at: TimeCode) {
        self.playhead_request = Some(at);
    }

    pub(crate) fn request_motion_plan(&mut self, clip: ClipId) {
        self.motion_plan_request = Some(clip);
    }

    /// Mirror the A/B hold this frame's card reported.
    fn record_ab_hold(&mut self, record: AbHoldRecord) {
        self.ab_hold = Some(record);
    }

    /// Report that a card released its own hold, so the app's mirror retires.
    fn record_ab_release(&mut self, clip: ClipId, effect: EffectId) {
        self.ab_released = Some((clip, effect));
    }

    /// Report that this frame drew an expanded matte section (CC5 §6).
    fn record_matte_expanded(&mut self, target: MatteTarget) {
        self.matte_expanded.push(target);
    }

    /// Ask the overlay to draw handles on one window (CC5 §6).
    ///
    /// `window_count` travels with the index: the overlay stores a bare `usize`
    /// and has no document of its own, so the clamp has to come from the card
    /// that read the count.
    fn record_matte_window_selection(&mut self, window: usize, window_count: usize) {
        self.matte_selected_window = Some((window, window_count));
    }

    pub(crate) const fn choose_viewer_tool(&mut self, choice: ToolChoice) {
        self.viewer_tool_choice = Some(choice);
    }

    pub(crate) const fn report_viewer_tool(&mut self, tool: ViewerTool) {
        self.viewer_tool_report = Some(tool);
    }

    pub(crate) const fn viewer_tool_choice(&self) -> Option<ToolChoice> {
        self.viewer_tool_choice
    }

    pub(crate) const fn viewer_tool_report(&self) -> Option<ViewerTool> {
        self.viewer_tool_report
    }

    // Several cards can stay open. Keep the chosen node when a later
    // card in the stack also reports its open section.
    fn active_matte(&self, current: Option<MatteTarget>) -> Option<MatteTarget> {
        self.matte_choice
            .or_else(|| current.filter(|node| self.matte_expanded.contains(node)))
            .or_else(|| self.matte_expanded.last().copied())
    }

    #[cfg(test)]
    const fn matte_selected_window(&self) -> Option<(usize, usize)> {
        self.matte_selected_window
    }

    #[cfg(test)]
    const fn playhead_request(&self) -> Option<TimeCode> {
        self.playhead_request
    }

    /// Record a refusal the app should surface through the error log.
    /// AU5 §6.4 rule 129 gave this its first caller outside the inspector:
    /// the timeline's `Room tone` button reports a refused fill exactly where
    /// a refused look action already reports.
    pub(crate) fn push_error(&mut self, message: impl Into<String>) {
        self.errors.push(message.into());
    }

    /// File this frame's refusals under a category other than "Look".
    ///
    /// One category per frame, because `submit_inspector_edits` drains the
    /// errors once: a surface that produces refusals of two kinds in one frame
    /// does not exist, and inventing a per-message category for one that might
    /// would be state nothing reads.
    pub(crate) const fn set_incident_code(&mut self, code: IncidentCode) {
        self.incident_code = Some(code);
    }

    /// The code this frame's refusals carry (`IN1b` §5.4 rule 27).
    #[must_use]
    pub(crate) const fn incident_code(&self) -> IncidentCode {
        match self.incident_code {
            Some(code) => code,
            None => LOOK_INCIDENT_CODE,
        }
    }

    /// Record one batch that is a single action rather than a live gesture.
    pub(crate) fn extend_operations(&mut self, operations: impl IntoIterator<Item = Operation>) {
        self.extend(operations);
    }

    #[cfg(test)]
    fn errors(&self) -> &[String] {
        &self.errors
    }

    #[cfg(test)]
    const fn ab_hold(&self) -> Option<AbHoldRecord> {
        self.ab_hold
    }

    #[cfg(test)]
    pub(crate) fn operations(&self) -> &[Operation] {
        &self.operations
    }

    /// `pub(crate)` so the mixer's input-driven tests can assert that a drag
    /// carries the track's key and a discrete edit carries none (AU1 §7).
    #[cfg(test)]
    pub(crate) fn coalesce_key(&self) -> Option<&str> {
        self.coalesce_key.as_deref()
    }

    /// `pub(crate)` for the same reason as [`Self::coalesce_key`].
    #[cfg(test)]
    pub(crate) const fn gesture_started(&self) -> bool {
        self.gesture_started
    }

    #[cfg(test)]
    fn look_requests(&self) -> &[LookRequest] {
        &self.look_requests
    }
}

/// Stable coalesce key for one live look mix drag (CC4 §7).
fn look_mix_coalesce_key(clip: ClipId, effect: EffectId) -> String {
    format!("look:{}:{}:mix", clip.0, effect.0)
}

/// Stable coalesce key for one press-and-hold A/B comparison (CC4 §7).
///
/// The hold runs through the same coalesced gesture path as a slider drag, so
/// the whole comparison — the bypass on press and the restore on release — is
/// one undo entry and is the real, provably lossless bypass rather than a
/// preview shortcut.
fn look_ab_coalesce_key(clip: ClipId, effect: EffectId) -> String {
    format!("look:{}:{}:ab", clip.0, effect.0)
}

/// Stable per-parameter coalesce key for one live primary-correction drag.
fn primary_coalesce_key(clip: ClipId, effect: EffectId, parameter: &str) -> String {
    format!("primary:{}:{}:{parameter}", clip.0, effect.0)
}

fn speed_muted_label(ui: &mut egui::Ui, document: &Document, clip: &Clip) {
    if crate::timeline_ui::speed_ramps::is_muted_by_speed(document, clip) {
        ui.colored_label(color::TEXT_MUTED, "Muted");
    }
}

/// Stable coalesce key for one live clip-speed drag.
fn speed_coalesce_key(clip: ClipId) -> String {
    format!("speed:{}", clip.0)
}

/// Stable coalesce key for one live audio-gain drag.
fn audio_gain_coalesce_key(clip: ClipId) -> String {
    format!("audio_gain:{}", clip.0)
}

/// The first index in `effects` at which a node of `stage` satisfies the CC4
/// §3.2 stage-ordering rule.
///
/// The managed-node subsequence must have non-decreasing stage rank, so the
/// legal window for a new node opens just after the last managed node of an
/// equal-or-lower rank and closes at the first managed node of a higher rank.
/// This returns the start of that window, which is the same index the CC4 §8
/// planners emit, so an insert from a stage heading can never be rejected for
/// ordering. Non-colour effects are unconstrained and are stepped over without
/// moving the index.
#[must_use]
pub(crate) fn color_stage_insert_index(effects: &[Effect], stage: ColorStage) -> usize {
    let mut index = 0;
    for (position, effect) in effects.iter().enumerate() {
        let Some(kind) = ColorNodeKind::from_effect_name(&effect.name) else {
            continue;
        };
        if kind.stage().rank() <= stage.rank() {
            index = position + 1;
        }
    }
    index
}

/// The effect id a new node on this clip takes: one past the highest in use.
fn next_effect_id(clip: &Clip) -> EffectId {
    EffectId(
        clip.effects
            .iter()
            .map(|effect| effect.id.0)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
    )
}

/// The `technical_lut` / `creative_look` node kind that occupies one stage.
const fn lut_kind_for_stage(stage: ColorStage) -> ColorNodeKind {
    match stage {
        ColorStage::Input => ColorNodeKind::TechnicalLut,
        ColorStage::Correction | ColorStage::Look => ColorNodeKind::CreativeLook,
    }
}

/// One `InsertEffect` that binds a new LUT node of `stage` to `asset` at the
/// first legal index (CC4 §2.7, §7).
///
/// Only the values the operator touched are written: `lut_asset_id` and, for a
/// creative look, nothing else, because CC4 §5 makes `mix_basis_points` neutral
/// at full strength so a look created with only a binding shows the look.
#[must_use]
pub(crate) fn insert_lut_node_operation(
    clip: &Clip,
    stage: ColorStage,
    asset: LutAssetId,
) -> Operation {
    Operation::InsertEffect {
        clip: clip.id,
        index: color_stage_insert_index(&clip.effects, stage),
        effect: Effect {
            enabled: true,
            enabled_curve: None,
            id: next_effect_id(clip),
            name: lut_kind_for_stage(stage).effect_name().to_owned(),
            parameters: BTreeMap::from([(
                LUT_ASSET_ID_PARAMETER.to_owned(),
                ParamValue::Integer(lut_asset_parameter_value(asset)),
            )]),
            keyframes: BTreeMap::new(),
        },
    }
}

/// One `SetEffectParam` that retargets an existing LUT node onto `asset`.
#[must_use]
pub(crate) fn lut_asset_param_operation(
    clip: ClipId,
    effect: EffectId,
    asset: LutAssetId,
) -> Operation {
    effect_param_operation(
        clip,
        effect,
        LUT_ASSET_ID_PARAMETER,
        lut_asset_parameter_value(asset),
    )
}

/// `LutAssetId` as the integer a `ParamValue::Integer` carries.
///
/// Ids are bounded by `2^53 - 1`, so the saturation is unreachable; it exists
/// so a hand-built id can never wrap into a different asset.
pub(crate) fn lut_asset_parameter_value(asset: LutAssetId) -> i64 {
    i64::try_from(asset.0).unwrap_or(i64::MAX)
}

/// One `ConvertLegacyLook` for a legacy node already bound to `asset`.
///
/// `intensity_percent` maps to `mix_basis_points = percent * 100` (CC4 §9).
#[must_use]
pub(crate) fn convert_legacy_look_operation(
    clip: ClipId,
    legacy: &Effect,
    asset: LutAssetId,
) -> Operation {
    Operation::ConvertLegacyLook {
        clip,
        effect: legacy.id,
        lut_asset: asset,
        mix_basis_points: legacy_mix_basis_points(legacy),
    }
}

/// Whether converting the legacy node `legacy` into a managed creative look
/// *in place* keeps the CC4 §3.2 stage order.
///
/// `ConvertLegacyLook` rewrites the node where it stands, and a creative look
/// carries the highest stage rank, so the conversion is legal exactly when no
/// managed node of a lower rank — every correction, and the technical input
/// transform — sits after it. A legacy `look_lut` authored before a
/// `primary_correction` is the case this catches (CC4 §9).
#[must_use]
pub(crate) fn legacy_conversion_keeps_stage_order(effects: &[Effect], legacy: EffectId) -> bool {
    let Some(position) = effects.iter().position(|effect| effect.id == legacy) else {
        return false;
    };
    let converted = ColorStage::Look.rank();
    effects
        .iter()
        .enumerate()
        .skip(position + 1)
        .filter_map(|(_, effect)| ColorNodeKind::from_effect_name(&effect.name))
        .all(|kind| kind.stage().rank() >= converted)
}

/// The managed creative look one legacy node converts into, with the effect
/// id preserved so the conversion stays the *same* node to undo (CC4 §9).
///
/// Mirrors what `ConvertLegacyLook` writes in Core: the binding, the converted
/// mix, and nothing else.
fn converted_look_effect(legacy: &Effect, asset: LutAssetId) -> Effect {
    Effect {
        enabled: legacy.enabled,
        enabled_curve: legacy.enabled_curve.clone(),
        id: legacy.id,
        name: ColorNodeKind::CreativeLook.effect_name().to_owned(),
        parameters: BTreeMap::from([
            (
                LUT_ASSET_ID_PARAMETER.to_owned(),
                ParamValue::Integer(lut_asset_parameter_value(asset)),
            ),
            (
                LUT_MIX_PARAMETER.to_owned(),
                ParamValue::Integer(legacy_mix_basis_points(legacy)),
            ),
        ]),
        keyframes: BTreeMap::new(),
    }
}

/// The operations that turn one legacy look node into a managed creative look
/// (CC4 §9).
///
/// One `ConvertLegacyLook` when the node already stands somewhere a creative
/// look may stand. When it does not — a `look_lut` authored before a
/// `primary_correction` — the same conversion is expressed as
/// `[RemoveEffect, InsertEffect]` at the first legal Look index, which is the
/// only way to convert it at all: `ConvertLegacyLook` cannot move a node, and
/// converting in place would be rejected with `ColorStageOrderViolation`.
/// The effect id is preserved either way, so the operator's node keeps its
/// identity and the batch is one undo entry.
#[must_use]
pub(crate) fn legacy_conversion_operations(
    clip: &Clip,
    legacy: &Effect,
    asset: LutAssetId,
) -> Vec<Operation> {
    if legacy_conversion_keeps_stage_order(&clip.effects, legacy.id) {
        return vec![convert_legacy_look_operation(clip.id, legacy, asset)];
    }
    let remaining: Vec<Effect> = clip
        .effects
        .iter()
        .filter(|effect| effect.id != legacy.id)
        .cloned()
        .collect();
    vec![
        Operation::RemoveEffect {
            clip: clip.id,
            effect: legacy.id,
        },
        Operation::InsertEffect {
            clip: clip.id,
            index: color_stage_insert_index(&remaining, ColorStage::Look),
            effect: converted_look_effect(legacy, asset),
        },
    ]
}

/// The legacy `intensity_percent` as CC4 basis points, clamped to the managed
/// node's bounds so a hand-edited project cannot produce a rejected batch.
fn legacy_mix_basis_points(legacy: &Effect) -> i64 {
    stored_integer(legacy, "intensity_percent", 100)
        .saturating_mul(100)
        .clamp(0, LUT_MIX_BASIS_POINTS_MAX)
}

/// One effect parameter's stored integer, or `neutral` when it is absent or
/// is not an integer.
fn stored_integer(effect: &Effect, name: &str, neutral: i64) -> i64 {
    effect
        .parameters
        .get(name)
        .and_then(|value| match value {
            ParamValue::Integer(value) => Some(*value),
            ParamValue::Boolean(_) | ParamValue::Text(_) => None,
        })
        .unwrap_or(neutral)
}

/// One effect parameter's stored text, when it carries one.
fn stored_text<'a>(effect: &'a Effect, name: &str) -> Option<&'a str> {
    match effect.parameters.get(name) {
        Some(ParamValue::Text(value)) => Some(value.as_str()),
        _ => None,
    }
}

/// The `[AddLutAsset, ConvertLegacyLook]` batch that turns one legacy
/// `look_lut` into a managed creative look (CC4 §9).
///
/// The preset token resolves to the built-in generated asset of CC4 §2.6, and
/// the batch registers it only when the project does not already carry it —
/// the store is content-addressed, so importing the same look twice is one
/// record. `AddLutAsset` is always visible in the batch when it is needed,
/// because `ConvertLegacyLook` rejects an unregistered asset by design.
///
/// # Errors
///
/// Returns the human reason when the effect is not a `look_lut`, when its
/// `preset_token` names no built-in, or when the id space is exhausted.
pub(crate) fn convert_builtin_look_operations(
    document: &Document,
    clip: ClipId,
    legacy: &Effect,
) -> Result<Vec<Operation>, String> {
    if legacy.name != "look_lut" {
        return Err(format!(
            "{} is not a built-in legacy look; only look_lut converts from a preset token",
            legacy.name
        ));
    }
    let target = document
        .clip(clip)
        .ok_or_else(|| format!("clip {clip} no longer exists"))?;
    let token = stored_integer(legacy, "preset_token", 0);
    let builtin = BuiltinLook::from_preset_token(token)
        .ok_or_else(|| format!("preset_token {token} names no built-in look (allowed 0..=4)"))?;
    let mut operations = Vec::with_capacity(3);
    let asset = ensure_builtin_registered(document, builtin, &mut operations)?;
    operations.extend(legacy_conversion_operations(target, legacy, asset));
    Ok(operations)
}

/// Resolve one built-in to a registered asset id, emitting the `AddLutAsset`
/// that registers it when the project does not carry it yet (CC4 §2.6).
///
/// `AddLutAsset` is always visible in the batch when it is needed, because
/// `ConvertLegacyLook` and `validate_document` both reject an unregistered
/// asset by design.
fn ensure_builtin_registered(
    document: &Document,
    builtin: BuiltinLook,
    operations: &mut Vec<Operation>,
) -> Result<LutAssetId, String> {
    if let Some(existing) = registered_builtin(document, builtin) {
        return Ok(existing);
    }
    let id = document
        .next_lut_asset_id()
        .map_err(|error| error.to_string())?;
    operations.push(Operation::AddLutAsset {
        asset: builtin.to_lut_asset(id),
    });
    Ok(id)
}

/// The project's existing record for one built-in, matched on the pinned hash
/// as well as the name so a changed bake registers as a distinct asset rather
/// than silently re-rendering an older project (CC4 §2.3).
pub(crate) fn registered_builtin(document: &Document, builtin: BuiltinLook) -> Option<LutAssetId> {
    document
        .lut_assets
        .iter()
        .find(|asset| {
            matches!(&asset.source, LutAssetSource::Builtin { name } if name == builtin.name())
                && asset.sha256 == builtin.sha256()
        })
        .map(|asset| asset.id)
}

/// The `[AddLutAsset?, InsertEffect]` batch that stacks one more creative look
/// bound to `builtin` on a clip (CC4 §7 look browser).
///
/// # Errors
///
/// Returns the human reason when the LUT asset id space is exhausted.
pub(crate) fn builtin_look_operations(
    document: &Document,
    clip: &Clip,
    builtin: BuiltinLook,
    stage: ColorStage,
) -> Result<Vec<Operation>, String> {
    let mut operations = Vec::with_capacity(2);
    let asset = ensure_builtin_registered(document, builtin, &mut operations)?;
    operations.push(insert_lut_node_operation(clip, stage, asset));
    Ok(operations)
}

/// Retarget one existing LUT node onto a built-in, registering the asset first
/// when the project does not carry it (CC4 §7 look browser).
///
/// # Errors
///
/// Returns the human reason when the LUT asset id space is exhausted.
pub(crate) fn builtin_retarget_operations(
    document: &Document,
    target: LutReplacement,
    builtin: BuiltinLook,
) -> Result<Vec<Operation>, String> {
    let mut operations = Vec::with_capacity(2);
    let asset = ensure_builtin_registered(document, builtin, &mut operations)?;
    operations.push(target.operation(asset));
    Ok(operations)
}

/// One press-and-hold A/B step, as a pure transition (CC4 §7).
///
/// The stored value to restore is captured on the press, not read back on the
/// release: the hold writes `bypass = 1` through the coalesced path, so by the
/// time the pointer comes up the live document already says `1` and reading it
/// then would make the comparison sticky.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AbHoldState {
    pub(crate) held: bool,
    pub(crate) restore: i64,
}

/// What one frame of the A/B control produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AbHoldStep {
    pub(crate) state: AbHoldState,
    pub(crate) operation: Option<Operation>,
    pub(crate) gesture_started: bool,
}

/// The context-wide id one look card's A/B hold state lives under.
///
/// Derived from the clip and effect rather than from the parent `Ui`, so the
/// frame loop can retire a stranded hold's state without the card that wrote
/// it ever rendering again (CC4 §7).
#[must_use]
pub(crate) fn ab_hold_id(clip: ClipId, effect: EffectId) -> egui::Id {
    egui::Id::new(("look-ab-hold", clip.0, effect.0))
}

/// Whether the press-and-hold A/B comparison is offered on one node (CC4 §7).
///
/// A keyframed `bypass` is evaluated per frame from its curve, so a hold would
/// write a static value the curve immediately overrides: the comparison would
/// change nothing visible while still filing an undo entry. The control is
/// disabled and badged instead, with "clear the keyframes first" as the
/// recovery.
#[must_use]
pub(crate) fn ab_hold_is_available(effect: &Effect) -> bool {
    !parameter_is_keyframed(effect, COLOR_NODE_BYPASS_PARAMETER)
}

/// Whether a mirrored A/B hold has to be restored by the frame loop rather
/// than by its card (CC4 §7).
///
/// Either the card did not render — the panel was collapsed, the material tab
/// switched, the clip deselected — so no release transition can ever be
/// observed, or the pointer is already up and the card missed the release.
/// Both leave `bypass = 1` in the document, which is a silent grade change.
#[must_use]
pub(crate) const fn ab_hold_needs_recovery(rendered_last_frame: bool, pointer_down: bool) -> bool {
    !rendered_last_frame || !pointer_down
}

/// The operation that returns one stranded A/B hold's node to its captured
/// value.
#[must_use]
pub(crate) fn ab_hold_restore_operation(record: AbHoldRecord) -> Operation {
    effect_param_operation(
        record.clip,
        record.effect,
        COLOR_NODE_BYPASS_PARAMETER,
        record.restore,
    )
}

/// Advance the A/B hold by one frame.
#[must_use]
pub(crate) fn ab_hold_step(
    clip: ClipId,
    effect: EffectId,
    previous: AbHoldState,
    pressed: bool,
    stored_bypass: i64,
) -> AbHoldStep {
    match (previous.held, pressed) {
        (false, true) => AbHoldStep {
            state: AbHoldState {
                held: true,
                restore: stored_bypass,
            },
            operation: Some(effect_param_operation(
                clip,
                effect,
                COLOR_NODE_BYPASS_PARAMETER,
                1,
            )),
            gesture_started: true,
        },
        (true, false) => AbHoldStep {
            state: AbHoldState::default(),
            operation: Some(effect_param_operation(
                clip,
                effect,
                COLOR_NODE_BYPASS_PARAMETER,
                previous.restore,
            )),
            gesture_started: false,
        },
        _ => AbHoldStep {
            state: previous,
            operation: None,
            gesture_started: false,
        },
    }
}

/// Whether a control change belongs to a drag gesture that is still one undo
/// entry.
///
/// Shared with the CC3 trackball and curve widgets so the rule has exactly one
/// definition.
///
/// egui reports the frame the pointer is released as `changed() == true` with
/// `dragged() == false`, so testing `dragged()` alone drops the final value out
/// of the gesture and files it as a second undo entry. `drag_stopped()` marks
/// exactly that release frame, and it carries the same coalesce key so the
/// whole drag — release included — stays one entry.
pub(crate) fn is_live_drag(slider: &egui::Response) -> bool {
    slider.dragged() || slider.drag_stopped()
}

/// Egui compares with the accepted value. A drag can return to it while an older
/// requested value is still queued, so movement and release also carry intent.
pub(crate) fn gesture_value_changed(response: &egui::Response) -> bool {
    response.changed()
        || (response.enabled()
            && is_live_drag(response)
            && (response.drag_stopped() || response.drag_delta() != egui::Vec2::ZERO))
}

/// Relative `DragValue` calls its setter on movement, not on an unchanged release.
/// Its release-frame input is document readback, not a new requested value.
pub(crate) fn relative_value_changed(response: &egui::Response) -> bool {
    response.changed()
        || (response.enabled() && response.dragged() && response.drag_delta() != egui::Vec2::ZERO)
}

/// Only an already identical key is redundant; matching its interpolated
/// value must not discard the creation of an automation point.
pub(crate) fn effect_value_matches(effect: &Effect, operation: &Operation, at: TimeCode) -> bool {
    match operation {
        Operation::SetEffectParam {
            name,
            value: kinewright_core::ParamValue::Integer(value),
            ..
        } => {
            effect.integer_parameter_at(name, at).or_else(|| {
                kinewright_core::effect_descriptor(&effect.name)
                    .and_then(|descriptor| descriptor.parameter(name))
                    .map(|parameter| parameter.neutral)
            }) == Some(*value)
        }
        Operation::UpsertEffectKeyframe { name, key, .. } => effect
            .keyframes
            .get(name)
            .is_some_and(|curve| curve.keyframes.iter().any(|stored| stored == key)),
        _ => false,
    }
}

#[derive(Clone, Copy, Default)]
struct NumericIntent {
    text_edited: bool,
    dragged: bool,
    last_value: Option<f64>,
}

/// A parsed setter call is necessary: `TextEdit` also reports invalid partial text
/// as changed. A deferred readout commits on focus loss only if its text changed.
#[allow(
    clippy::float_cmp,
    reason = "Widget intent compares exact requested values; an epsilon could discard a real change"
)]
fn numeric_intent(
    ui: &egui::Ui,
    response: &mut egui::Response,
    wrote: bool,
    before: f64,
    value: f64,
) {
    let id = response.id.with("numeric-intent");
    let mut intent = ui.data(|data| data.get_temp::<NumericIntent>(id).unwrap_or_default());
    if response.gained_focus() || intent.last_value.is_none() {
        intent.last_value = Some(before);
    }
    if response.drag_started() {
        intent.dragged = false;
    }
    let moved = response.dragged() && response.drag_delta() != egui::Vec2::ZERO;
    intent.dragged |= moved;
    if response.has_focus() && response.changed() {
        intent.text_edited = true;
    }
    let changed = wrote
        && ((response.changed() && !response.lost_focus())
            || (response.lost_focus()
                && (intent.text_edited
                    || (response.changed()
                        && (value == before || intent.last_value != Some(value)))))
            || moved
            || (response.drag_stopped() && intent.dragged));
    if changed {
        intent.last_value = Some(value);
    }
    if changed || response.lost_focus() {
        intent.text_edited = false;
    }
    response.flags.set(egui::response::Flags::CHANGED, changed);
    ui.data_mut(|data| data.insert_temp(id, intent));
}

pub(crate) fn intent_drag_value<'value, N: egui::emath::Numeric + 'value>(
    value: &'value mut N,
    configure: impl for<'field> FnOnce(egui::DragValue<'field>) -> egui::DragValue<'field> + 'value,
) -> impl egui::Widget + 'value {
    move |ui: &mut egui::Ui| {
        let wrote = std::cell::Cell::new(false);
        let before = value.to_f64();
        let field = egui::DragValue::from_get_set(|next| {
            if let Some(next) = next {
                wrote.set(true);
                *value = N::from_f64(next);
            }
            value.to_f64()
        });
        let field = if N::INTEGRAL {
            field.max_decimals(0)
        } else {
            field
        };
        let mut response = ui.add(configure(field));
        numeric_intent(ui, &mut response, wrote.get(), before, value.to_f64());
        response
    }
}

/// Preserve the rail's complete return, but do not turn an unchanged click into
/// an edit. Its relative readout does not write on release.
pub(crate) fn intent_slider<'value, N: egui::emath::Numeric + 'value>(
    value: &'value mut N,
    range: std::ops::RangeInclusive<N>,
    configure: impl for<'slider> FnOnce(egui::Slider<'slider>) -> egui::Slider<'slider> + 'value,
) -> impl egui::Widget + 'value {
    move |ui: &mut egui::Ui| {
        let writes = std::cell::Cell::new(0usize);
        let before = value.to_f64();
        let range = range.start().to_f64()..=range.end().to_f64();
        let slider = egui::Slider::from_get_set(range, |next| {
            if let Some(next) = next {
                writes.set(writes.get() + 1);
                *value = N::from_f64(next);
            }
            value.to_f64()
        });
        let slider = if N::INTEGRAL {
            slider.integer()
        } else {
            slider
        };
        let mut response = ui.add(configure(slider));
        // Always clamping writes once before processing user input.
        numeric_intent(ui, &mut response, writes.get() > 1, before, value.to_f64());
        response
    }
}

impl KinewrightApp {
    /// Route one inspector frame's edits to the core actor.
    pub(crate) fn submit_inspector_edits(&mut self, edits: InspectorEdits) {
        if let Some(record) = edits.ab_hold {
            self.look_ab_hold = Some(MirroredAbHold {
                session: self.focused().id,
                record,
            });
            self.look_ab_hold_seen = true;
        } else if let Some((clip, effect)) = edits.ab_released
            && self
                .look_ab_hold
                .is_some_and(|held| held.record.clip == clip && held.record.effect == effect)
        {
            self.look_ab_hold = None;
        }
        if let Some(target) = edits.active_matte(self.matte_overlay.colour_target()) {
            self.matte_overlay.report_expanded(target);
        }
        self.follow_viewer_tool(&edits);
        if let Some((window, window_count)) = edits.matte_selected_window {
            self.matte_overlay.select_window(window, window_count);
        }
        if let Some((node, window)) = edits.track_window {
            self.open_window_tracking(node, window);
        }
        // Appendix B row 62, the second dynamic site. Typing it at the
        // producer is what fixes the live bug the sink could not see: the loop
        // used to write *n* unrelated log lines for *n* messages under one
        // category, and the incident key `(code, subject, observed)` now
        // collapses the repeats (`IN1b` §5.4 rule 27). The subject is the
        // inspector's own selected clip, which is what the frame is about.
        let code = edits.incident_code();
        let subject = self
            .focused()
            .selected_clip
            .map_or(IncidentSubject::Project, IncidentSubject::Clip);
        for message in edits.errors {
            self.note_plain(code, subject, message);
        }
        if edits.gesture_started {
            self.begin_edit_gesture();
        }
        // MO1 R22: a MOTION nav button moves the playhead without touching
        // the document, so it bypasses the operation path entirely.
        if let Some(at) = edits.playhead_request {
            self.focused_mut().position = at;
        }
        // MO1 R25: "Plan move…" opens the Apply-confirmation dialog, bound
        // to this session (N5 K3).
        if let Some(clip) = edits.motion_plan_request {
            let session = self.focused().id;
            let timeline = self.focused().open_timeline();
            self.motion_plan_dialog =
                Some(crate::app::MotionPlanDialog::open(clip, session, timeline));
        }
        if let Some((clip, full_res)) = edits.solo_request {
            self.open_solo_dialog(clip, full_res);
        }
        if !edits.operations.is_empty() {
            match (edits.coalesce_key, edits.graph_edit) {
                (Some(key), _) => {
                    let gesture = self.edit_gesture();
                    self.send_coalesced_value(
                        edits.operations,
                        format!("{key}#{gesture}"),
                        edits.matches_document,
                    );
                }
                (None, Some(clip)) => {
                    if !self.refuse_ja1_manual_edit() {
                        self.submit_motion(
                            self.focused_project,
                            clip,
                            self.focused().revision,
                            edits.operations,
                        );
                    }
                }
                (None, None) => {
                    self.send_operation_values(edits.operations, edits.matches_document);
                }
            }
        }
        for request in edits.look_requests {
            self.handle_look_request(request);
        }
    }

    /// Restore a stranded A/B hold (CC4 §7).
    ///
    /// The hold writes a real `bypass = 1`, so a card that stops rendering
    /// while the pointer is down — a collapsed panel, a switched material tab,
    /// a deselected clip — would otherwise leave the look silently bypassed
    /// with no control left to release it. The restore goes out under the same
    /// coalesce key and the same gesture identity as the press, so the whole
    /// comparison is still exactly one undo entry.
    pub(crate) fn recover_stranded_ab_hold(&mut self, ctx: &egui::Context) {
        let Some(held) = self.look_ab_hold else {
            return;
        };
        let pointer_down = ctx.input(|input| input.pointer.primary_down());
        if !ab_hold_needs_recovery(self.look_ab_hold_seen, pointer_down) {
            // Consumed: the card has to report the hold again this frame.
            self.look_ab_hold_seen = false;
            return;
        }
        let record = held.record;
        self.look_ab_hold = None;
        self.look_ab_hold_seen = false;
        ctx.data_mut(|data| {
            data.insert_temp(
                ab_hold_id(record.clip, record.effect),
                AbHoldState::default(),
            );
        });
        let Some(index) = crate::project::session_index_by_id(held.session, &self.projects) else {
            return;
        };
        // The clip's own timeline: the person may have stepped out of it.
        let project = &self.projects[index];
        let Some(timeline) = project.timeline_with_clip(record.clip) else {
            return;
        };
        if !project
            .document
            .every_clip()
            .find(|clip| clip.id == record.clip)
            .is_some_and(|clip| clip.effects.iter().any(|node| node.id == record.effect))
        {
            return;
        }
        let gesture = self.edit_gesture();
        let coalesce_key = format!(
            "{}#{gesture}",
            look_ab_coalesce_key(record.clip, record.effect)
        );
        if let Err(error) = self.projects[index].send_manual_to(
            timeline,
            kinewright_core::Command::DoBatchCoalesced {
                operations: vec![ab_hold_restore_operation(record)],
                coalesce_key,
            },
            None,
        ) {
            // Appendix B row 63.
            self.note_manual_send_error(
                error,
                IncidentSubject::Clip(record.clip),
                "Core actor stopped while releasing the A/B hold",
            );
        }
    }

    /// Perform one look action the inspector or the browser asked for.
    fn handle_look_request(&mut self, request: LookRequest) {
        match request {
            LookRequest::Import {
                clip,
                stage,
                authored_space,
            } => {
                let Some(path) = crate::media_workflow::choose_lut_file() else {
                    return;
                };
                self.start_lut_import_as(
                    path,
                    authored_space,
                    crate::media_workflow::LutImportIntent::Apply {
                        clip: Some(clip),
                        stage,
                    },
                );
            }
            LookRequest::Locate { lut_asset } => self.choose_lut_restore(lut_asset),
            LookRequest::Replace(target) => self.choose_lut_replacement(target),
            LookRequest::Browse { clip, effect } => self.open_look_browser(clip, effect),
            LookRequest::ConvertLegacyCube { clip, effect, path } => {
                self.start_legacy_cube_conversion(clip, effect, path);
            }
        }
    }

    pub(crate) fn inspector_dock(&mut self, ui: &mut egui::Ui) {
        let id = ui.make_persistent_id("inspector-panel");
        let mut state =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
        if self.focused().title_text_focus.is_some() || self.naming_in_inspector() {
            state.set_open(true);
        }
        state
            .show_header(ui, |ui| {
                ui.label(egui::RichText::new("Inspector").font(theme::semibold(type_size::BODY)))
            })
            .body(|ui| {
                egui::ScrollArea::vertical()
                    .id_salt("inspector-scroll")
                    .max_height(INSPECTOR_MAX_HEIGHT)
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.inspector(ui));
            });
    }

    pub(crate) fn inspector(&mut self, ui: &mut egui::Ui) {
        if let Some(clip) = self
            .focused()
            .selected_clip
            .and_then(|id| self.focused().view().clip(id))
            .cloned()
        {
            self.publish_viewer_tool(ui.ctx(), &clip);
            match &clip.content {
                ClipContent::Media | ClipContent::SampleAudio(_) => {
                    self.media_clip_inspector(ui, &clip);
                }
                ClipContent::Title(title) => self.title_inspector(ui, &clip, title),
                ClipContent::Freeze(freeze) => self.freeze_clip_inspector(ui, &clip, freeze),
                ClipContent::Adjustment
                | ClipContent::Solid(_)
                | ClipContent::Shape(_)
                | ClipContent::Particles(_)
                | ClipContent::Model(_) => {
                    self.generated_clip_inspector(ui, &clip);
                }
                ClipContent::Composite(shot) => self.shot_clip_inspector(ui, &clip, *shot),
            }
        } else if let Some(marker) = self
            .focused()
            .selected_marker
            .and_then(|id| self.focused().view().marker(id))
            .filter(|marker| !is_internal_marker(marker))
            .cloned()
        {
            self.marker_inspector(ui, &marker);
        } else {
            ui.add_space(space::THREE);
            ui.colored_label(color::TEXT_MUTED, "Select a clip, title, or marker.");
            ui.add_space(space::THREE);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn media_clip_inspector(&mut self, ui: &mut egui::Ui, clip: &Clip) {
        let audio = audio_target_clip(self.focused().view(), clip.id);
        if let Some(recording) = &audio {
            self.sample_controls(ui, clip.id, recording);
        }
        let Some(asset) = self.focused().view().asset(clip.asset).cloned() else {
            ui.colored_label(color::STATUS_DANGER, "Media asset is missing");
            return;
        };
        ui.label(egui::RichText::new(&asset.name).font(theme::semibold(type_size::BODY)));
        ui.colored_label(color::TEXT_MUTED, format!("{:?}", asset.kind));
        ui.add_space(space::ONE);
        let location = asset.display_location();
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(color::TEXT_MUTED, "Path");
            copyable_label(
                ui,
                egui::RichText::new(display_text(&[&location], ROW_CHARS)).monospace(),
                &location,
            )
            .on_hover_ui(|ui| {
                ui.monospace(display_text(&[&location], DETAIL_CHARS));
            });
        });
        let status = self.media_status_for_asset(&asset);
        let source_state = source_display_state(status.as_ref());
        ui.horizontal(|ui| {
            paint_source_status(ui, source_state);
            if ui
                .button("Relink…")
                .on_hover_text("Choose a replacement and verify its source fingerprint")
                .clicked()
            {
                self.choose_relink_for_asset(asset.id);
            }
        });
        ui.colored_label(
            if source_state.blocks_preview() {
                color::STATUS_DANGER
            } else {
                color::TEXT_MUTED
            },
            source_state.description(),
        );
        data_row(ui, "Source", &range_readout(&clip.source_range, asset.fps));
        let timeline_end = self
            .focused()
            .view()
            .clip_duration(clip)
            .map_or(clip.timeline_start, |duration| {
                TimeCode(clip.timeline_start.0.saturating_add(duration.0))
            });
        data_row(
            ui,
            "Timeline",
            &range_readout(
                &(clip.timeline_start..timeline_end),
                self.focused().view().fps,
            ),
        );
        if let Some((width, height)) = asset.resolution {
            data_row(ui, "Raster", &format!("{width} × {height}"));
        }

        let mut pending = InspectorEdits::default();
        let header_document = Arc::clone(self.focused().view());
        let playhead_local = clip_playhead_local(clip, self.focused().position);
        clip_enable_header(ui, &header_document, clip, playhead_local, &mut pending);
        if clip.sample_audio().is_none() {
            self.speed_section(ui, clip, &mut pending);
        }
        if let Some(audio_clip) = audio.filter(|recording| recording.sample_audio().is_none()) {
            clip_audio_controls(
                ui,
                self.focused().view(),
                &audio_clip,
                clip_playhead_local(&audio_clip, self.focused().position),
                &mut pending,
            );
        }

        let document = Arc::clone(self.focused().view());
        let availability = &self.focused().lut_availability;
        let qc_clipping = self.color_qc.node_clipping();
        let looks = LookInspectorContext {
            at: TimeCode(playhead_local),
            document: &document,
            availability,
            qc_clipping: &qc_clipping,
            store_unavailable: self.focused().lut_store_unavailable_reason(),
        };
        let clip_duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        // N5 K5: audio-only clips show no MOTION section at all.
        if clip_shows_motion(&document, clip) {
            motion_section(
                ui,
                clip,
                playhead_local,
                document.duration,
                clip_duration,
                clip_keeps_still_fit(&document, clip),
                &mut pending,
            );
        }
        effects_section(ui, clip, &looks, &mut pending);
        if clip.sample_audio().is_none() {
            transition_section(ui, &document, clip, &mut pending);
        }
        self.submit_inspector_edits(pending);
    }

    /// MO4: one click each for a freeze, a reverse and the way back.
    fn speed_buttons(&mut self, ui: &mut egui::Ui, clip: &Clip, pending: &mut InspectorEdits) {
        use crate::timeline_ui::speed_ramps::{self, SpeedEdit};
        let document = Arc::clone(self.focused().view());
        let at = TimeCode(self.program_position().0 - clip.timeline_start.0);
        let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        let here = (TimeCode::ZERO..duration).contains(&at);
        let mut edits = None;
        ui.horizontal(|ui| {
            let freeze = ui.add_enabled(here, egui::Button::new("Freeze"));
            crate::mixer_ui::record_strip_rect("speed_freeze", freeze.rect);
            if freeze.clicked() {
                edits = Some(speed_ramps::speed_edit(
                    &document,
                    clip.id,
                    SpeedEdit::Freeze(at),
                ));
            }
            let reverse = ui.button("Reverse");
            crate::mixer_ui::record_strip_rect("speed_reverse", reverse.rect);
            if reverse.clicked() {
                edits = Some(speed_ramps::speed_edit(
                    &document,
                    clip.id,
                    SpeedEdit::Reverse,
                ));
            }
            let reset = ui.add_enabled(!clip.plays_in_real_time(), egui::Button::new("Reset"));
            crate::mixer_ui::record_strip_rect("speed_reset", reset.rect);
            if reset.clicked() {
                edits = Some(crate::timeline_ui::clip_speed_operations(
                    &document, clip.id, 100,
                ));
            }
        });
        if let Some(remap) = &clip.time_remap
            && speed_ramps::can_blend(&document, clip)
        {
            let mut blend = remap.sampling == kinewright_core::FrameSampling::Blend;
            if ui.checkbox(&mut blend, "Blend frames").changed() {
                edits = Some(speed_ramps::speed_edit(
                    &document,
                    clip.id,
                    SpeedEdit::Blend(blend),
                ));
            }
        }
        match edits {
            Some(Ok(operations)) => pending.extend(operations),
            Some(Err(error)) => self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip.id),
                error,
            ),
            None => {}
        }
    }

    fn speed_section(&mut self, ui: &mut egui::Ui, clip: &Clip, pending: &mut InspectorEdits) {
        ui.add_space(space::TWO);
        ui.strong("Speed");
        self.speed_buttons(ui, clip, pending);
        let document = Arc::clone(self.focused().view());
        if let Some(span) = crate::timeline_ui::speed_ramps::speed_span(&document, clip) {
            ui.label(span);
            speed_muted_label(ui, &document, clip);
            return;
        }
        let mut speed_percent = clip.speed_percent;
        let speed = ui.add(crate::inspector_ui::intent_slider(
            &mut speed_percent,
            10..=1000,
            |slider| {
                slider
                    .integer()
                    .custom_formatter(|value, _| format!("{:.2}x", value / 100.0))
                    .custom_parser(|text| {
                        text.trim()
                            .trim_end_matches(['x', 'X'])
                            .parse::<f64>()
                            .ok()
                            .map(|value| value * 100.0)
                    })
            },
        ));
        if speed.drag_started() {
            pending.begin_gesture();
        }
        speed_muted_label(ui, &document, clip);
        if speed.changed() {
            match crate::timeline_ui::clip_speed_operations(
                self.focused().view(),
                clip.id,
                speed_percent,
            ) {
                Ok(operations) if is_live_drag(&speed) => {
                    let unchanged = operations.iter().all(|operation| matches!(operation, Operation::SetClipSpeed { clip, speed_percent } if self.focused().view().clip(*clip).is_some_and(|c| c.speed_percent == *speed_percent)));
                    pending.extend_live_value(operations, speed_coalesce_key(clip.id), unchanged);
                }
                Ok(operations) => pending.extend(operations),
                // Appendix B row 64.
                Err(error) => {
                    self.note_label(
                        LabelIncident::Operations,
                        IncidentSubject::Clip(clip.id),
                        error,
                    );
                }
            }
        }
    }

    /// A composite shot on the timeline: the shot's name, then what this one
    /// clip does with it.
    fn shot_clip_inspector(
        &mut self,
        ui: &mut egui::Ui,
        clip: &Clip,
        shot: kinewright_core::CompositeId,
    ) {
        let document = Arc::clone(self.focused().view());
        let audio = audio_target_clip(&document, clip.id);
        if let Some(recording) = &audio {
            self.sample_controls(ui, clip.id, recording);
        }
        ui.colored_label(color::TEXT_MUTED, "Composite shot");
        let width = ui.available_width();
        self.shot_name_field(ui, crate::shots::NameField::Inspector, shot, width);
        ui.horizontal(|ui| {
            if ui
                .button("Open shot")
                .on_hover_text("Edit what is inside (double-click the clip)")
                .clicked()
            {
                self.open_shot_in_clip(clip.id);
            }
            if ui
                .button("Break apart")
                .on_hover_text("Put the shot's own clips here in its place")
                .clicked()
            {
                self.break_shot_apart(clip.id);
            }
        });
        let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        let end = TimeCode(clip.timeline_start.0.saturating_add(duration.0));
        let rate = document.composite_fps(shot).unwrap_or(document.fps);
        data_row(ui, "Shows", &range_readout(&clip.source_range, rate));
        data_row(
            ui,
            "Timeline",
            &range_readout(&(clip.timeline_start..end), document.fps),
        );
        let mut pending = InspectorEdits::default();
        let playhead_local = clip_playhead_local(clip, self.focused().position);
        clip_enable_header(ui, &document, clip, playhead_local, &mut pending);
        self.speed_section(ui, clip, &mut pending);
        if let Some(audio_clip) = audio.filter(|recording| recording.sample_audio().is_none()) {
            clip_audio_controls(
                ui,
                &document,
                &audio_clip,
                clip_playhead_local(&audio_clip, self.focused().position),
                &mut pending,
            );
        }
        // A shot's sound on an audio track has no picture to work on.
        if clip_shows_motion(&document, clip) {
            motion_section(
                ui,
                clip,
                playhead_local,
                document.duration,
                duration,
                false,
                &mut pending,
            );
            let availability = &self.focused().lut_availability;
            let qc_clipping = self.color_qc.node_clipping();
            let looks = LookInspectorContext {
                at: TimeCode(playhead_local),
                document: &document,
                availability,
                qc_clipping: &qc_clipping,
                store_unavailable: self.focused().lut_store_unavailable_reason(),
            };
            effects_section(ui, clip, &looks, &mut pending);
        }
        transition_section(ui, &document, clip, &mut pending);
        self.submit_inspector_edits(pending);
    }

    fn freeze_clip_inspector(
        &mut self,
        ui: &mut egui::Ui,
        clip: &Clip,
        freeze: &kinewright_core::FreezeFrame,
    ) {
        let Some(asset) = self.focused().view().asset(clip.asset).cloned() else {
            ui.colored_label(color::STATUS_DANGER, "Freeze source asset is missing");
            return;
        };
        ui.label(egui::RichText::new(&asset.name).font(theme::semibold(type_size::BODY)));
        ui.colored_label(color::TEXT_MUTED, "Freeze frame");
        ui.add_space(space::ONE);
        data_row(
            ui,
            "Frozen source",
            &frame_readout(freeze.source_frame, asset.fps),
        );
        let duration = self
            .focused()
            .view()
            .clip_duration(clip)
            .unwrap_or(TimeCode::ZERO);
        data_row(
            ui,
            "Duration",
            &frame_readout(duration, self.focused().view().fps),
        );
        let mut pending = InspectorEdits::default();
        let document = Arc::clone(self.focused().view());
        let playhead_local = clip_playhead_local(clip, self.focused().position);
        clip_enable_header(ui, &document, clip, playhead_local, &mut pending);
        let availability = &self.focused().lut_availability;
        let qc_clipping = self.color_qc.node_clipping();
        let looks = LookInspectorContext {
            at: TimeCode(playhead_local),
            document: &document,
            availability,
            qc_clipping: &qc_clipping,
            store_unavailable: self.focused().lut_store_unavailable_reason(),
        };
        let clip_duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        // N5 K5: audio-only clips show no MOTION section at all.
        if clip_shows_motion(&document, clip) {
            motion_section(
                ui,
                clip,
                playhead_local,
                document.duration,
                clip_duration,
                clip_keeps_still_fit(&document, clip),
                &mut pending,
            );
        }
        effects_section(ui, clip, &looks, &mut pending);
        transition_section(ui, &document, clip, &mut pending);
        self.submit_inspector_edits(pending);
    }

    /// MO2 R26: the adjustment / solid inspector — the freeze card's shape
    /// plus the solid colour editor.
    fn generated_clip_inspector(&mut self, ui: &mut egui::Ui, clip: &Clip) {
        let document = Arc::clone(self.focused().view());
        let solid = match clip.content {
            ClipContent::Solid(color) => Some(color),
            _ => None,
        };
        let kind = match &clip.content {
            ClipContent::Solid(_) if crate::parent_ui::is_controller(clip) => "Controller",
            ClipContent::Solid(_) => "Solid",
            ClipContent::Shape(shape) => shape.label(),
            ClipContent::Particles(preset) => preset.label(),
            ClipContent::Model(model) => document
                .model_asset(model.asset())
                .map_or("Model", |asset| asset.title.as_str()),
            _ => "Adjustment",
        };
        ui.label(egui::RichText::new(kind).font(theme::semibold(type_size::BODY)));
        if clip.content.model_asset().is_some() && self.camera_match_controls(ui, clip) {
            return;
        }
        let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        data_row(ui, "Duration", &frame_readout(duration, document.fps));
        let mut pending = InspectorEdits::default();
        let playhead_local = clip_playhead_local(clip, self.focused().position);
        clip_enable_header(ui, &document, clip, playhead_local, &mut pending);
        if let Some(color) = solid {
            let desired = self
                .focused()
                .ja1
                .as_ref()
                .and_then(|attachment| attachment.desired_solid_color(clip.id));
            solid_color_row(ui, clip.id, color, desired, &mut pending);
        }
        match clip.content {
            ClipContent::Shape(shape) => {
                shape_section(ui, clip, shape, playhead_local, duration, &mut pending);
            }
            ClipContent::Particles(_) => {
                particle_section(ui, clip, playhead_local, duration, &mut pending);
            }
            ClipContent::Model(_) => {
                self.model_camera_controls(ui, clip);
                self.model_screen_controls(ui, clip);
                model_section(ui, clip, playhead_local, duration, &mut pending);
            }
            _ => {}
        }
        let availability = &self.focused().lut_availability;
        let qc_clipping = self.color_qc.node_clipping();
        let looks = LookInspectorContext {
            at: TimeCode(playhead_local),
            document: &document,
            availability,
            qc_clipping: &qc_clipping,
            store_unavailable: self.focused().lut_store_unavailable_reason(),
        };
        if clip_shows_motion(&document, clip) {
            let keep_fit = clip_keeps_still_fit(&document, clip);
            let span = document.duration;
            motion_section(
                ui,
                clip,
                playhead_local,
                span,
                duration,
                keep_fit,
                &mut pending,
            );
        }
        effects_section(ui, clip, &looks, &mut pending);
        transition_section(ui, &document, clip, &mut pending);
        self.submit_inspector_edits(pending);
    }

    #[allow(clippy::too_many_lines)]
    fn title_inspector(&mut self, ui: &mut egui::Ui, clip: &Clip, title: &Title) {
        ui.strong("Title");
        let timeline_end = self
            .focused()
            .view()
            .clip_duration(clip)
            .map_or(clip.timeline_start, |duration| {
                TimeCode(clip.timeline_start.0.saturating_add(duration.0))
            });
        data_row(
            ui,
            "Timeline",
            &range_readout(
                &(clip.timeline_start..timeline_end),
                self.focused().view().fps,
            ),
        );
        let focus_title = self.focused().title_text_focus == Some(clip.id);
        if focus_title {
            self.focused_mut().title_text_focus = None;
        }
        let draft = self
            .focused_mut()
            .title_text_draft
            .get_or_insert_with(|| (clip.id, title.text.to_string()));
        if draft.0 != clip.id {
            *draft = (clip.id, title.text.to_string());
        }
        let response = ui
            .scope(|ui| {
                theme::apply_input_visuals(ui);
                ui.add(
                    egui::TextEdit::multiline(&mut draft.1)
                        .desired_rows(2)
                        .hint_text("Title text"),
                )
            })
            .inner;
        if focus_title {
            response.request_focus();
        }
        let submit_text = response.lost_focus()
            || (response.has_focus()
                && ui
                    .input(|input| input.modifiers.command && input.key_pressed(egui::Key::Enter)));
        let mut pending = InspectorEdits::default();
        if submit_text && draft.1.as_str() != title.text.as_ref() {
            pending.push(title_param_operation(
                clip.id,
                "text",
                ParamValue::Text(draft.1.clone()),
            ));
        }
        let title_document = Arc::clone(self.focused().view());
        let playhead_local = clip_playhead_local(clip, self.focused().position);
        clip_enable_header(ui, &title_document, clip, playhead_local, &mut pending);

        let mut size_token = title.font_size_token;
        egui::ComboBox::from_id_salt(("title-size", clip.id.0))
            .selected_text(
                TITLE_FONT_SIZES
                    .iter()
                    .find(|item| item.token == size_token)
                    .map_or("Unknown", |item| item.name),
            )
            .show_ui(ui, |ui| {
                for item in TITLE_FONT_SIZES {
                    ui.selectable_value(&mut size_token, item.token, item.name);
                }
            });
        if size_token != title.font_size_token {
            pending.push(title_param_operation(
                clip.id,
                "font_size_token",
                ParamValue::Integer(i64::from(size_token)),
            ));
        }

        let mut color_token = title.color_token;
        egui::ComboBox::from_id_salt(("title-color", clip.id.0))
            .selected_text(
                TITLE_COLORS
                    .iter()
                    .find(|item| item.token == color_token)
                    .map_or("Unknown", |item| item.name),
            )
            .show_ui(ui, |ui| {
                for item in TITLE_COLORS {
                    ui.selectable_value(&mut color_token, item.token, item.name);
                }
            });
        if color_token != title.color_token {
            pending.push(title_param_operation(
                clip.id,
                "color_token",
                ParamValue::Integer(i64::from(color_token)),
            ));
        }

        let mut position = title.position;
        egui::ComboBox::from_id_salt(("title-position", clip.id.0))
            .selected_text(position.as_str())
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut position, TitlePosition::Top, "top");
                ui.selectable_value(&mut position, TitlePosition::Center, "center");
                ui.selectable_value(&mut position, TitlePosition::LowerThird, "lower third");
            });
        if position != title.position {
            pending.push(title_param_operation(
                clip.id,
                "position",
                ParamValue::Text(position.as_str().to_owned()),
            ));
        }

        title_alignment(ui, clip.id, title.alignment, &mut pending);

        let mut scrim = title.background_scrim;
        if ui.checkbox(&mut scrim, "Background scrim").changed() {
            pending.push(title_param_operation(
                clip.id,
                "background_scrim",
                ParamValue::Boolean(scrim),
            ));
        }
        let maximum = self
            .focused()
            .view()
            .clip_duration(clip)
            .map_or(0, |value| value.0.max(0));
        for (name, label, current) in [
            ("fade_in_frames", "Fade in", title.fade_in_frames.0),
            ("fade_out_frames", "Fade out", title.fade_out_frames.0),
        ] {
            let mut value = current;
            let slider = ui.add(crate::inspector_ui::intent_slider(
                &mut value,
                0..=maximum,
                |slider| slider.text(label).integer(),
            ));
            if slider.drag_started() {
                pending.begin_gesture();
            }
            if slider.changed() {
                let operation = title_param_operation(clip.id, name, ParamValue::Integer(value));
                if is_live_drag(&slider) {
                    pending.push_live_value(
                        operation,
                        format!("title_param:{}:{name}", clip.id.0),
                        value == current,
                    );
                } else {
                    pending.push_value(operation, value == current);
                }
            }
        }
        let clip_duration = title_document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        word_reveal_section(
            ui,
            clip.id,
            title,
            playhead_local,
            clip_duration,
            &mut pending,
        );
        crate::title_moves_ui::section(
            ui,
            clip.id,
            title,
            title_document.fps,
            playhead_local,
            clip_duration,
            &mut pending,
        );
        // N5 K5: audio-only clips show no MOTION section at all.
        if clip_shows_motion(&title_document, clip) {
            motion_section(
                ui,
                clip,
                playhead_local,
                title_document.duration,
                clip_duration,
                clip_keeps_still_fit(&title_document, clip),
                &mut pending,
            );
        }
        self.submit_inspector_edits(pending);
    }

    fn marker_inspector(&mut self, ui: &mut egui::Ui, marker: &Marker) {
        ui.strong("Marker");
        data_row(
            ui,
            "Position",
            &frame_readout(marker.position, self.focused().view().fps),
        );
        let draft = self
            .focused_mut()
            .marker_label_draft
            .get_or_insert_with(|| (marker.id, marker.label.clone()));
        if draft.0 != marker.id {
            *draft = (marker.id, marker.label.clone());
        }
        let response = ui
            .scope(|ui| {
                theme::apply_input_visuals(ui);
                ui.text_edit_singleline(&mut draft.1)
            })
            .inner;
        let mut pending = InspectorEdits::default();
        if response.lost_focus() && draft.1 != marker.label {
            pending.push(marker_param_operation(
                marker.id,
                "label",
                ParamValue::Text(draft.1.clone()),
            ));
        }
        let mut color_token = marker.color_token;
        egui::ComboBox::from_id_salt(("marker-color", marker.id.0))
            .selected_text(format!("Color {}", color_token + 1))
            .show_ui(ui, |ui| {
                for token in 0..MARKER_COLOR_TOKEN_COUNT {
                    ui.selectable_value(&mut color_token, token, format!("Color {}", token + 1));
                }
            });
        if color_token != marker.color_token {
            pending.push(marker_param_operation(
                marker.id,
                "color_token",
                ParamValue::Integer(i64::from(color_token)),
            ));
        }
        let mut position = marker.position.0;
        let response = ui.add(crate::inspector_ui::intent_drag_value(
            &mut position,
            |field| field.range(0..=i64::MAX).prefix("Frame "),
        ));
        if response.drag_started() {
            pending.begin_gesture();
        }
        if relative_value_changed(&response) {
            let operation =
                marker_param_operation(marker.id, "position", ParamValue::Integer(position));
            if is_live_drag(&response) {
                pending.push_live_value(
                    operation,
                    format!("marker_position:{}", marker.id.0),
                    position == marker.position.0,
                );
            } else {
                pending.push_value(operation, position == marker.position.0);
            }
        }
        self.submit_inspector_edits(pending);
    }
}

/// Everything a look card needs that lives outside the document (CC4 §7).
///
/// Availability is runtime state, never project state, so it is injected here
/// exactly as M41 injects media availability rather than being read back out
/// of the `Document`.
pub(crate) struct LookInspectorContext<'a> {
    /// Clip-local frame for reporting animated colour nodes.
    at: TimeCode,
    pub(crate) document: &'a Document,
    pub(crate) availability: &'a BTreeMap<LutAssetId, LutAvailabilityStatus>,
    /// The last `ColorQcReport`'s per-node clipping attribution (CC6 §8.3).
    ///
    /// A snapshot cloned out of the report rather than a borrow of the app,
    /// and a *report of the last measurement* rather than a live computation:
    /// the line prints the frame it was measured at so a stale reading is
    /// visible instead of misleading.
    pub(crate) qc_clipping: &'a crate::color_qc_ui::ColorQcNodeClipping,
    /// Why this project cannot own LUT bytes, or `None` when it can.
    ///
    /// Two different refusals reach the same disabled controls: a project that
    /// was never saved (`project_not_saved`) and a saved project whose derived
    /// store root is a symlink or a non-directory (`lut_store_root_invalid`).
    /// Carrying the reason rather than a bool keeps the second one from being
    /// reported as the first, which would send the operator round a "save the
    /// project first" loop on a project they just saved (CC4 §2.2).
    pub(crate) store_unavailable: Option<String>,
}

impl LookInspectorContext<'_> {
    fn reference(&self) -> WorkingReference {
        self.document.color_context.management.working_reference
    }

    fn is_hdr(&self) -> bool {
        self.reference().space == WorkingSpace::Hdr2020
    }

    fn reset_button(
        &self,
        ui: &mut egui::Ui,
        clip: ClipId,
        effect: EffectId,
        label: &str,
    ) -> egui::Response {
        ui.add_enabled(
            !self.document.has_linked_windows(clip, effect),
            egui::Button::new(label).small(),
        )
        .on_disabled_hover_text(
            "Detach the colour windows on this effect in Saved tracks before resetting it.",
        )
    }

    /// Whether imports, restores, and conversions are available.
    fn has_store(&self) -> bool {
        self.store_unavailable.is_none()
    }

    /// The disabled-control reason, for a tooltip or an inline label.
    fn store_reason(&self) -> &str {
        self.store_unavailable.as_deref().unwrap_or_default()
    }
}

/// The inspector heading for one colour stage (CC4 §7).
const fn stage_heading(stage: ColorStage) -> &'static str {
    match stage {
        ColorStage::Input => "Input transform",
        ColorStage::Correction => "Correction",
        ColorStage::Look => "Creative look",
    }
}

/// What each stage is for, so the ordering rule is visible rather than
/// discovered through a rejection.
const fn stage_hint(stage: ColorStage) -> &'static str {
    match stage {
        ColorStage::Input => "Normalizes the source. Runs before every correction.",
        ColorStage::Correction => "Exposure, balance, wheels, and curves.",
        ColorStage::Look => "Runs after every correction.",
    }
}

fn effects_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    ui.add_space(space::TWO);
    ui.strong("Colour");
    for stage in ColorStage::ALL {
        color_stage_section(ui, clip, stage, looks, pending);
    }

    ui.add_space(space::TWO);
    ui.strong("Effects");
    for effect in &clip.effects {
        if ColorNodeKind::from_effect_name(&effect.name).is_some() {
            continue;
        }
        // MO1 R22: motion effects live on MOTION cards, whose sliders
        // auto-key; the generic static slider would write shadowed statics.
        if is_motion_effect(&effect.name) || generated_section::owns(&effect.name) {
            continue;
        }

        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label(&effect.name);
                if ui.small_button("Remove").clicked() {
                    pending.push(Operation::RemoveEffect {
                        clip: clip.id,
                        effect: effect.id,
                    });
                }
            });
            if let Some(descriptor) = EFFECT_DESCRIPTORS
                .iter()
                .find(|descriptor| descriptor.name == effect.name)
            {
                for parameter in descriptor.parameters {
                    if !should_render_effect_parameter(descriptor, parameter.name) {
                        continue;
                    }
                    let mut value = effect
                        .parameters
                        .get(parameter.name)
                        .and_then(|value| match value {
                            ParamValue::Integer(value) => Some(*value),
                            ParamValue::Boolean(_) | ParamValue::Text(_) => None,
                        })
                        .unwrap_or(parameter.neutral);
                    let original = value;
                    let slider = ui.add(crate::inspector_ui::intent_slider(
                        &mut value,
                        parameter.min..=parameter.max,
                        |slider| slider.text(parameter.name).integer(),
                    ));
                    if slider.drag_started() {
                        pending.begin_gesture();
                    }
                    if slider.changed() {
                        let operation =
                            effect_param_operation(clip.id, effect.id, parameter.name, value);
                        if is_live_drag(&slider) {
                            pending.push_live_value(
                                operation,
                                format!(
                                    "effect_param:{}:{}:{}",
                                    clip.id.0, effect.id.0, parameter.name
                                ),
                                value == original,
                            );
                        } else {
                            pending.push_value(operation, value == original);
                        }
                    }
                }
            }
            if let Some(stage) = effect_compatibility_stage(&effect.name) {
                ui.colored_label(color::STATUS_WARNING, stage.inspector_warning());
                legacy_look_conversion_row(ui, clip, effect, looks, pending);
            }
        });
    }
    add_effect_menu(ui, clip, looks, pending);
}

fn add_effect_menu(
    ui: &mut egui::Ui,
    clip: &Clip,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    ui.menu_button("+ Effect", |ui| {
        for descriptor in EFFECT_DESCRIPTORS {
            if !is_effect_insertable(descriptor.name) {
                continue;
            }
            if clip
                .effects
                .iter()
                .any(|effect| effect.name == descriptor.name)
            {
                continue;
            }
            let label = effect_display_name(descriptor.name);
            if let Some(kind) =
                ColorNodeKind::from_effect_name(descriptor.name).filter(|kind| kind.is_lut())
            {
                if let Some(authored_space) = lut_insert_button(ui, label, None, looks) {
                    pending.push_look(LookRequest::Import {
                        clip: clip.id,
                        stage: kind.stage(),
                        authored_space,
                    });
                }
            } else if ui.button(label).clicked() {
                pending.push(add_effect_operation(clip, descriptor));
                ui.close();
            }
        }
    });
}

/// One colour stage's heading, insert controls, and nodes (CC4 §7).
fn color_stage_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    stage: ColorStage,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    ui.add_space(space::TWO);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(stage_heading(stage)).font(theme::semibold(type_size::BODY)));
        ui.colored_label(color::TEXT_MUTED, stage_hint(stage));
        stage_insert_controls(ui, clip, stage, looks, pending);
    });
    let mut rendered = 0usize;
    for (stage_index, effect) in clip.effects.iter().enumerate() {
        let Some(kind) = ColorNodeKind::from_effect_name(&effect.name) else {
            continue;
        };
        if kind.stage() != stage {
            continue;
        }
        rendered += 1;
        match kind {
            ColorNodeKind::Primary => {
                primary_correction_section(ui, clip, effect, looks, pending);
            }
            ColorNodeKind::Wheels => {
                color_wheels_section(ui, clip, effect, stage_index, looks, pending);
            }
            ColorNodeKind::Curves => {
                color_curves_section(ui, clip, effect, stage_index, looks, pending);
            }
            ColorNodeKind::TechnicalLut | ColorNodeKind::CreativeLook => {
                lut_node_section(ui, clip, effect, kind, stage_index, looks, pending);
            }
        }
    }
    if rendered == 0 {
        ui.colored_label(color::TEXT_MUTED, "No nodes in this stage.");
    }
}

/// The per-stage insert controls, each computing the `InsertEffect` index that
/// satisfies the stage order so a human can never author a violation.
fn stage_insert_controls(
    ui: &mut egui::Ui,
    clip: &Clip,
    stage: ColorStage,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    match stage {
        ColorStage::Input | ColorStage::Look => {
            let label = if stage == ColorStage::Input {
                "+ Technical LUT…"
            } else {
                "+ Import look…"
            };
            let index = color_stage_insert_index(&clip.effects, stage);
            if let Some(authored_space) = lut_insert_button(ui, label, Some(index), looks) {
                pending.push_look(LookRequest::Import {
                    clip: clip.id,
                    stage,
                    authored_space,
                });
            }
            if stage == ColorStage::Look
                && ui
                    .small_button("Browse looks…")
                    .on_hover_text("Built-in looks and this project's imported LUT assets")
                    .clicked()
            {
                pending.push_look(LookRequest::Browse {
                    clip: clip.id,
                    effect: None,
                });
            }
        }
        ColorStage::Correction => {
            ui.menu_button("+ Correction", |ui| {
                for descriptor in EFFECT_DESCRIPTORS {
                    let is_correction = ColorNodeKind::from_effect_name(descriptor.name)
                        .is_some_and(|kind| kind.stage() == ColorStage::Correction);
                    if !is_correction
                        || clip
                            .effects
                            .iter()
                            .any(|effect| effect.name == descriptor.name)
                    {
                        continue;
                    }
                    if ui.button(effect_display_name(descriptor.name)).clicked() {
                        pending.push(add_effect_operation(clip, descriptor));
                        ui.close();
                    }
                }
            });
        }
    }
}

/// The SDR stage buttons include an insertion hint. The + Effect menu omits it.
fn lut_insert_button(
    ui: &mut egui::Ui,
    label: &str,
    index: Option<usize>,
    looks: &LookInspectorContext<'_>,
) -> Option<WorkingSpace> {
    if !looks.has_store() {
        ui.add_enabled(false, egui::Button::new(label).small())
            .on_disabled_hover_text(looks.store_reason());
        return None;
    }
    if looks.is_hdr() {
        let mut choice = None;
        ui.menu_button(label, |ui| {
            choice = crate::media_workflow::lut_space_buttons(ui);
            if choice.is_some() {
                ui.close();
            }
        });
        return choice;
    }
    let button = match index {
        Some(index) => ui.small_button(label).on_hover_text(format!(
            "Inserts at position {index} in this clip's effect stack"
        )),
        None => ui.button(label),
    };
    if !button.clicked() {
        return None;
    }
    if index.is_none() {
        ui.close();
    }
    Some(WorkingSpace::Sdr709)
}

/// One availability state rendered as the media card's warning treatment.
fn availability_chip(kind: Option<LutAvailabilityKind>) -> (&'static str, egui::Color32) {
    match kind {
        Some(LutAvailabilityKind::Verified) => ("verified", color::STATUS_SUCCESS),
        Some(LutAvailabilityKind::Missing) => ("missing", color::STATUS_DANGER),
        Some(LutAvailabilityKind::Changed) => ("changed", color::STATUS_DANGER),
        Some(LutAvailabilityKind::Unreadable) => ("unreadable", color::STATUS_DANGER),
        None => ("unchecked", color::STATUS_WARNING),
    }
}

/// One asset's provenance, as the browser and the manifest report it.
fn provenance_label(asset: &LutAsset) -> String {
    match &asset.source {
        LutAssetSource::Builtin { name } => format!("built-in · {name}"),
        LutAssetSource::Imported { source_path } => std::path::Path::new(source_path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map_or_else(|| source_path.clone(), std::borrow::ToOwned::to_owned),
    }
}

/// The CC4 §7 `technical_lut` / `creative_look` card.
///
/// Title, provenance, and availability; the mix slider on a creative look
/// only; a bypass toggle; the press-and-hold A/B; a reset that excludes the
/// binding; the keyframe rows; and the recovery banner for an asset whose
/// bytes are not where the project says they are.
#[allow(clippy::too_many_lines)]
fn lut_node_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    kind: ColorNodeKind,
    stage_index: usize,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    let Some(descriptor) = kinewright_core::effect_descriptor(kind.effect_name()) else {
        return;
    };
    let params = LutNodeParams::from_effect(effect);
    let hdr = HdrLut::for_node(looks.document, clip, effect, looks.at);
    let binding = LutReplacement::sample(clip.id, effect, looks.at);
    let asset_id = binding.asset;
    let asset = looks.document.lut_asset(asset_id);
    let availability = asset.map(|asset| looks.availability.get(&asset.id));
    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(effect_display_name(kind.effect_name()))
                    .font(theme::semibold(type_size::BODY)),
            );
            ui.colored_label(
                color::TEXT_MUTED,
                format!("Stage {stage_index} · {}", kind.role()),
            );
            let mut bypass = params.bypass();
            if ui
                .checkbox(&mut bypass, "Bypass")
                .on_hover_text(
                    "A bypassed node keeps its position and every value and renders as the exact \
                     identity (CC4 §3.6).",
                )
                .changed()
            {
                pending.push(effect_param_operation(
                    clip.id,
                    effect.id,
                    COLOR_NODE_BYPASS_PARAMETER,
                    i64::from(bypass),
                ));
            }
            if looks
                .reset_button(ui, clip.id, effect.id, "Reset look controls")
                .on_hover_text(
                    "Return the mix, encoding, and bypass to their neutrals. The binding is kept: \
                     unbinding a node is rejected (CC4 §6).",
                )
                .clicked()
            {
                pending.extend(color_node_reset_operations(clip.id, effect, &descriptor));
            }
            if ui.small_button("Remove").clicked() {
                pending.push(Operation::RemoveEffect {
                    clip: clip.id,
                    effect: effect.id,
                });
            }
        });

        match asset {
            Some(asset) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(&asset.title).strong());
                    let provenance = format!("{}³ · {}", asset.size, provenance_label(asset));
                    let text = display_text(&[&provenance], ROW_CHARS);
                    copyable_label(
                        ui,
                        egui::RichText::new(text).color(color::TEXT_MUTED),
                        &provenance,
                    );
                    let (chip_text, chip_color) =
                        availability_chip(availability.flatten().map(|status| status.kind));
                    ui.colored_label(chip_color, chip_text);
                    if ui
                        .small_button("Change…")
                        .on_hover_text("Pick another look for this node")
                        .clicked()
                    {
                        pending.push_look(LookRequest::Browse {
                            clip: clip.id,
                            effect: Some(effect.id),
                        });
                    }
                });
                ui.monospace(
                    egui::RichText::new(&asset.sha256[..16.min(asset.sha256.len())])
                        .size(type_size::CAPTION)
                        .color(color::TEXT_MUTED),
                );
                lut_recovery_banner(
                    ui,
                    binding,
                    asset,
                    availability.flatten(),
                    looks,
                    pending,
                );
            }
            None => {
                ui.colored_label(
                    color::STATUS_DANGER,
                    format!(
                        "This node references LUT asset {asset_id}, which this project does not record."
                    ),
                );
            }
        }

        // Export still needs the base binding even when a Hold covers the entire clip.
        if params.lut_asset_id != asset_id
            && let Some(base) = looks.document.lut_asset(params.lut_asset_id)
            && let Some(status) = looks.availability.get(&base.id)
            && status.kind != LutAvailabilityKind::Verified
        {
            ui.label("Base LUT");
            lut_recovery_banner(
                ui,
                LutReplacement::base(clip.id, effect),
                base,
                Some(status),
                looks,
                pending,
            );
        }

        if kind == ColorNodeKind::CreativeLook {
            look_mix_row(ui, clip, effect, params, pending);
            look_ab_row(ui, clip, effect, params, pending);
        } else if !looks.is_hdr() {
            ui.colored_label(
                color::TEXT_MUTED,
                "Mix is pinned at full strength: a partially applied technical normalization is \
                 not a meaningful state (CC4 §5.1).",
            );
        }
        if let Some(hdr) = hdr {
            hdr.show(ui);
        } else {
            ui.colored_label(
                color::TEXT_MUTED,
                format!(
                    "Input encoding: {}",
                    input_encoding_label(params.input_encoding_token)
                ),
            );
            if let Some(reason) = color_node_inactive_reason(effect) {
                ui.colored_label(
                    color::TEXT_MUTED,
                    format!("Inactive for this frame: {}", reason.as_str()),
                );
            }
        }
        color_node_clipping_line(ui, clip, effect, looks);
        let names: Vec<&'static str> = descriptor
            .parameters
            .iter()
            .map(|parameter| parameter.name)
            .filter(|name| !is_matte_parameter(name))
            .collect();
        color_node_keyframe_rows(ui, clip.id, effect, &names, pending);
        if kind == ColorNodeKind::CreativeLook {
            matte_section(ui, looks.document, clip, effect, pending);
        }
    });
}

/// The `0..=100 %` mix slider, writing `mix_basis_points = percent * 100`.
///
/// A drag emits one operation per frame under the node's mix key so the
/// preview stays live; `is_live_drag` keeps the release frame inside the
/// gesture, so the whole drag is exactly one undo entry (CC4 §7).
///
/// `pub(crate)` so CC7 §6's (e) person-path test can drive it from
/// `look_browser_ui`, where the **Add as new look** builder it pairs with
/// lives.
pub(crate) fn look_mix_row(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    params: LutNodeParams,
    pending: &mut InspectorEdits,
) {
    let mut percent = mix_percent(params.mix_basis_points, LUT_MIX_BASIS_POINTS_MAX);
    ui.horizontal(|ui| {
        let slider = ui.add(mix_slider(
            &mut percent,
            LUT_MIX_BASIS_POINTS_MAX,
            "Mix",
            " %",
        ));
        if slider.drag_started() {
            pending.begin_gesture();
        }
        if slider.changed() {
            let operation = effect_param_operation(
                clip.id,
                effect.id,
                LUT_MIX_PARAMETER,
                percent.saturating_mul(100),
            );
            if is_live_drag(&slider) {
                pending.push_live_value(
                    operation,
                    look_mix_coalesce_key(clip.id, effect.id),
                    percent.saturating_mul(100) == params.mix_basis_points,
                );
            } else {
                pending.push_value(
                    operation,
                    percent.saturating_mul(100) == params.mix_basis_points,
                );
            }
        }
        ui.monospace(format!("{} bp", params.mix_basis_points));
    });
}

/// A `*_mix_basis_points` as its slider's whole percent.
///
/// `max_basis_points` is the bound of the parameter being shown, not a shared
/// constant: `mix_basis_points` and `matte_mix_basis_points` are separate
/// contracts (CC4 §7, CC5 §2.2) that happen to agree on 10000 today, and
/// clamping one to the other's bound is a coincidence waiting to become a bug.
fn mix_percent(basis_points: i64, max_basis_points: i64) -> i64 {
    basis_points.clamp(0, max_basis_points) / 100
}

/// The whole-percent range a mix slider offers, derived from the same bound
/// [`mix_percent`] converts against.
///
/// Hard-coding `0..=100` beside a `mix_percent(bp, MAX)` call ties the control
/// to today's coincidence that both mix contracts stop at 10000 bp: raise one
/// descriptor's `max` and the slider would silently clamp the value the card
/// just read back down, which reads as a control that refuses to hold what the
/// document stores.
fn mix_percent_range(max_basis_points: i64) -> std::ops::RangeInclusive<i64> {
    0..=(max_basis_points.max(0) / 100)
}

/// A whole-percent mix slider bounded by its own parameter's max.
///
/// Shared by the look mix (CC4 §7) and the matte mix (CC5 §2.2) so neither can
/// be built with the other's bound.
fn mix_slider<'a>(
    percent: &'a mut i64,
    max_basis_points: i64,
    text: &str,
    suffix: &str,
) -> impl egui::Widget + 'a {
    let text = text.to_owned();
    let suffix = suffix.to_owned();
    crate::inspector_ui::intent_slider(
        percent,
        mix_percent_range(max_basis_points),
        move |slider| slider.text(text).suffix(suffix).integer(),
    )
}

/// The press-and-hold A/B control (CC4 §7).
///
/// The hold writes the real `bypass = 1` through the coalesced gesture path
/// and restores the captured value on release, so the comparison is provably
/// lossless rather than a preview shortcut.
fn look_ab_row(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    params: LutNodeParams,
    pending: &mut InspectorEdits,
) {
    let keyframed = !ab_hold_is_available(effect);
    let id = ab_hold_id(clip.id, effect.id);
    let previous: AbHoldState = ui.data(|data| data.get_temp(id)).unwrap_or_default();
    let response = ui.add_enabled(!keyframed, egui::Button::new("A / B (hold)").small());
    let response = if keyframed {
        response.on_disabled_hover_text(
            "bypass is keyframed on this node, so a hold would write a static value the curve \
             overrides. Clear the bypass keyframes first.",
        )
    } else {
        response.on_hover_text(
            "Hold to bypass this look and release to restore it. One hold is one undo entry.",
        )
    };
    let step = ab_hold_step(
        clip.id,
        effect.id,
        previous,
        !keyframed && response.is_pointer_button_down_on(),
        params.bypass_token,
    );
    ui.data_mut(|data| data.insert_temp(id, step.state));
    if step.gesture_started {
        pending.begin_gesture();
    }
    if let Some(operation) = step.operation {
        let desired = if step.state.held { 1 } else { previous.restore };
        pending.push_live_value(
            operation,
            look_ab_coalesce_key(clip.id, effect.id),
            desired == params.bypass_token,
        );
    }
    if step.state.held {
        pending.record_ab_hold(AbHoldRecord {
            clip: clip.id,
            effect: effect.id,
            restore: step.state.restore,
        });
        ui.colored_label(color::STATUS_WARNING, "Bypassed while held");
    } else if previous.held {
        pending.record_ab_release(clip.id, effect.id);
    }
    if keyframed {
        ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
    }
}

/// The `display709` / `linear` / `grade709` token as its contract name.
const fn input_encoding_label(token: i64) -> &'static str {
    match token {
        1 => "linear",
        2 => "grade709",
        _ => "display709",
    }
}

/// The inline banner a `missing` or `changed` asset shows on every node that
/// references it, with its two typed recovery actions (CC4 §2.3, §7).
fn lut_recovery_banner(
    ui: &mut egui::Ui,
    binding: LutReplacement,
    asset: &LutAsset,
    availability: Option<&LutAvailabilityStatus>,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    let Some(status) = availability else {
        return;
    };
    if status.kind == LutAvailabilityKind::Verified {
        return;
    }
    ui.colored_label(
        color::STATUS_DANGER,
        format!(
            "{} is {:?}. Export and proof are blocked until it is restored or replaced.",
            asset.title, status.kind
        ),
    );
    if let Some(path) = &status.path {
        let path = path.to_string_lossy();
        copyable_label(
            ui,
            egui::RichText::new(display_text(&["Expected at ", &path], ROW_CHARS))
                .color(color::TEXT_MUTED),
            &path,
        );
    }
    if let Some(reason) = &status.reason {
        copyable_label(
            ui,
            egui::RichText::new(display_text(&[reason], ROW_CHARS)).color(color::TEXT_MUTED),
            reason,
        );
    }
    ui.horizontal_wrapped(|ui| {
        let locate = ui.add_enabled(looks.has_store(), egui::Button::new("Locate file…").small());
        if locate
            .on_hover_text(
                "Point at the original file. Its bytes are hashed and accepted only on an exact \
                 match, so a restore can never substitute a different look.",
            )
            .clicked()
        {
            pending.push_look(LookRequest::Locate {
                lut_asset: asset.id,
            });
        }
        let replace = ui.add_enabled(looks.has_store(), egui::Button::new("Replace…").small());
        if replace
            .on_hover_text(
                "Import a different LUT and retarget this node. A different LUT is a different \
                 asset: no operation ever rewrites a hash in place.",
            )
            .clicked()
        {
            pending.push_look(LookRequest::Replace(binding));
        }
        if let Some(reason) = &looks.store_unavailable {
            ui.colored_label(color::TEXT_MUTED, reason);
        }
    });
}

/// Route one **Convert to managed look** click (CC4 §7, §9).
///
/// A `look_lut` resolves its `preset_token` to a built-in generated asset and
/// converts in one visible batch. A `cube_lut` names an external file the
/// import worker has to place in the store first.
///
/// Every refusal goes to the app's error log. Drawing it inside the click
/// branch showed it for exactly one frame — the frame the pointer came up — so
/// a conversion that could not be built was indistinguishable from a button
/// that did nothing.
fn request_legacy_conversion(
    document: &Document,
    clip: ClipId,
    effect: &Effect,
    pending: &mut InspectorEdits,
) {
    if effect.name == "look_lut" {
        match convert_builtin_look_operations(document, clip, effect) {
            Ok(operations) => pending.extend(operations),
            Err(reason) => pending.push_error(reason),
        }
        return;
    }
    let Some(path) = stored_text(effect, "path") else {
        pending.push_error(format!(
            "legacy {} node {} stores no path, so there is no .cube to import and convert",
            effect.name, effect.id
        ));
        return;
    };
    pending.push_look(LookRequest::ConvertLegacyCube {
        clip,
        effect: effect.id,
        path: std::path::PathBuf::from(path),
    });
}

/// The **Convert to managed look** control on a legacy `look_lut` / `cube_lut`
/// (CC4 §7, §9).
///
/// A `look_lut` resolves its `preset_token` to a built-in generated asset and
/// converts in one visible `[AddLutAsset, ConvertLegacyLook]` batch. A
/// `cube_lut` names an external file, which has to be imported into the store
/// first, so it routes through the import worker and converts on the response.
fn legacy_look_conversion_row(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    if !matches!(effect.name.as_str(), "look_lut" | "cube_lut") {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        let convert = ui.add_enabled(
            looks.has_store(),
            egui::Button::new("Convert to managed look").small(),
        );
        let reorders = !legacy_conversion_keeps_stage_order(&clip.effects, effect.id);
        let hover = if reorders {
            "Replaces this legacy stage with a managed creative look. It sits before a managed \
             correction, and a creative look runs after every correction, so the conversion also \
             moves it to the end of the colour stack. The result is not bit-identical: the legacy \
             path clamped to [0, 1] in display space and mixed in the encoded domain (CC4 §9). \
             Undoable."
        } else {
            "Replaces this legacy stage with a managed creative look at the same position. \
             The result is not bit-identical: the legacy path clamped to [0, 1] in display \
             space and mixed in the encoded domain (CC4 §9). Undoable."
        };
        if convert.on_hover_text(hover).clicked() {
            request_legacy_conversion(looks.document, clip.id, effect, pending);
        }
        if let Some(reason) = &looks.store_unavailable {
            ui.colored_label(color::TEXT_MUTED, reason);
        } else if reorders {
            ui.colored_label(
                color::TEXT_MUTED,
                "Converting moves this stage after the managed corrections.",
            );
        }
    });
}

fn primary_header(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    descriptor: &kinewright_core::EffectDescriptor,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Primary correction").strong());
        ui.colored_label(
            color::TEXT_MUTED,
            if looks.is_hdr() {
                "Linear Rec.2020"
            } else {
                "Managed SDR"
            },
        );
        if ui.small_button("Remove").clicked() {
            pending.push(Operation::RemoveEffect {
                clip: clip.id,
                effect: effect.id,
            });
        }
    });
    ui.horizontal_wrapped(|ui| {
        if looks.is_hdr() {
            let white = looks.reference().reference_white_nits;
            ui.colored_label(
                color::TEXT_MUTED,
                format!("Tone weights hold above reference white ({white} nits)"),
            );
        } else {
            ui.colored_label(
                color::TEXT_MUTED,
                "Exposure · white balance · tone · saturation",
            );
        }
        if looks
            .reset_button(ui, clip.id, effect.id, "Reset Primary")
            .clicked()
        {
            pending.extend(color_node_reset_operations(clip.id, effect, descriptor));
        }
    });
}

fn primary_correction_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    let Some(descriptor) = EFFECT_DESCRIPTORS
        .iter()
        .find(|descriptor| descriptor.name == "primary_correction")
    else {
        return;
    };

    ui.group(|ui| {
        primary_header(ui, clip, effect, descriptor, looks, pending);
        for parameter in descriptor.parameters {
            if !should_render_effect_parameter(descriptor, parameter.name) {
                continue;
            }
            let mut value = effect
                .parameters
                .get(parameter.name)
                .and_then(|value| match value {
                    ParamValue::Integer(value) => Some(*value),
                    ParamValue::Boolean(_) | ParamValue::Text(_) => None,
                })
                .unwrap_or(parameter.neutral);
            let original = value;
            let keyframed = parameter_is_keyframed(effect, parameter.name);
            ui.horizontal(|ui| {
                let mut slider = ui.add(crate::inspector_ui::intent_slider(
                    &mut value,
                    parameter.min..=parameter.max,
                    |slider| {
                        slider
                            .text(primary_parameter_label(parameter.name))
                            .integer()
                    },
                ));
                if keyframed {
                    slider = slider.on_hover_text(
                        "Automation drives this parameter. The slider shows the static value; \
                         clear the keyframes to grade it directly.",
                    );
                }
                ui.monospace(primary_parameter_readout(parameter.name, value));
                if slider.drag_started() {
                    pending.begin_gesture();
                }
                if slider.changed() {
                    let operation =
                        effect_param_operation(clip.id, effect.id, parameter.name, value);
                    if is_live_drag(&slider) {
                        pending.push_live_value(
                            operation,
                            primary_coalesce_key(clip.id, effect.id, parameter.name),
                            value == original,
                        );
                    } else {
                        pending.push(operation);
                    }
                }
                if keyframed {
                    ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
                    if ui
                        .small_button("Clear keyframes")
                        .on_hover_text(
                            "Remove this parameter's automation so the slider value applies.",
                        )
                        .clicked()
                    {
                        pending.push(clear_keyframes_operation(
                            clip.id,
                            effect.id,
                            parameter.name,
                        ));
                    }
                }
            });
        }
        color_node_clipping_line(ui, clip, effect, looks);
        matte_section(ui, looks.document, clip, effect, pending);
    });
}

/// Reset one effect: every descriptor parameter set to its neutral, plus
/// `ClearEffectKeyframes` for each parameter that carries automation, emitted
/// as one batch and therefore one undo entry.
///
/// CC3 §5 names this the `primary_reset_operations` pattern; it is the same
/// code for `primary_correction`, `color_wheels`, and `color_curves`, which is
/// why CC3 introduces no new operation kind.
///
/// `color_curves` is the one node whose parameters cannot be written in
/// descriptor order: core re-validates the strictly-increasing-`x` rule on
/// every intermediate document, and descriptor order writes `x0` before `x1`.
/// From a stored `x0 = -2000, x1 = -1000` that first write already crosses, so
/// the operation - and with it the whole reset batch - would be rejected. The
/// curve half is therefore routed through the same ordering strategy the curve
/// editor uses.
fn color_node_reset_operations(
    clip: ClipId,
    effect: &Effect,
    descriptor: &kinewright_core::EffectDescriptor,
) -> Vec<Operation> {
    let mut operations = Vec::with_capacity(descriptor.parameters.len() + effect.keyframes.len());
    if kinewright_core::ColorNodeKind::from_effect_name(descriptor.name)
        == Some(kinewright_core::ColorNodeKind::Curves)
    {
        for curve in ColorCurveChannel::ALL {
            operations.extend(curve_reset_parameter_operations(clip, effect, curve));
        }
        operations.push(effect_param_operation(
            clip,
            effect.id,
            COLOR_NODE_BYPASS_PARAMETER,
            0,
        ));
        for parameter in descriptor.parameters {
            if is_matte_parameter(parameter.name) && matte_reset_needs_write(effect, parameter) {
                operations.push(effect_param_operation(
                    clip,
                    effect.id,
                    parameter.name,
                    parameter.neutral,
                ));
            }
        }
        for parameter in descriptor.parameters {
            if parameter_is_keyframed(effect, parameter.name) {
                operations.push(clear_keyframes_operation(clip, effect.id, parameter.name));
            }
        }
        return operations;
    }
    for parameter in descriptor.parameters {
        if parameter.name == LUT_ASSET_ID_PARAMETER && is_lut_color_node(descriptor.name) {
            continue;
        }
        if !is_matte_parameter(parameter.name) || matte_reset_needs_write(effect, parameter) {
            operations.push(effect_param_operation(
                clip,
                effect.id,
                parameter.name,
                parameter.neutral,
            ));
        }
        if parameter_is_keyframed(effect, parameter.name) {
            operations.push(clear_keyframes_operation(clip, effect.id, parameter.name));
        }
    }
    operations
}

/// Whether a reset has to write this matte parameter's neutral.
///
/// An omitted parameter already resolves to its neutral (CC5 §2.2), and one
/// stored *at* its neutral is already there, so writing either changes nothing
/// except to add an entry. Resetting a CC4-era node that never carried a matte
/// would otherwise grow its stored JSON by all 47, and a one-window node by the
/// 24 belonging to the three empty slots.
///
/// The keyframe clear is deliberately **not** gated on this: a static neutral
/// under an automation curve still renders the curve, so the clear is what
/// makes the reset a reset.
fn matte_reset_needs_write(
    effect: &Effect,
    parameter: &kinewright_core::EffectParameterDescriptor,
) -> bool {
    match effect.parameters.get(parameter.name) {
        None => false,
        Some(stored) => *stored != ParamValue::Integer(parameter.neutral),
    }
}

/// The `matte_*` node controls the section writes by name.
///
/// The names are the CC5 §2.2 contract strings rather than indices into
/// [`kinewright_core::matte_parameter_names`], so a reordering of that table
/// cannot silently retarget a control here; a test asserts every one of them is
/// a real matte parameter.
const MATTE_ENABLED_PARAMETER: &str = "matte_enabled";
const MATTE_WINDOW_COUNT_PARAMETER: &str = "matte_window_count";
const MATTE_COMBINE_PARAMETER: &str = "matte_combine_token";
const MATTE_INVERT_PARAMETER: &str = "matte_invert";
const MATTE_MIX_PARAMETER: &str = "matte_mix_basis_points";

/// The qualifier leg's ten parameters, enable first, in descriptor order.
const MATTE_QUALIFIER_PARAMETERS: [&str; 10] = [
    "matte_qualifier_enabled",
    "matte_hue_center_centidegrees",
    "matte_hue_width_centidegrees",
    "matte_hue_softness_centidegrees",
    "matte_saturation_low_basis_points",
    "matte_saturation_high_basis_points",
    "matte_saturation_softness_basis_points",
    "matte_luma_low_basis_points",
    "matte_luma_high_basis_points",
    "matte_luma_softness_basis_points",
];

/// Human labels for the qualifier scalars, in [`MATTE_QUALIFIER_PARAMETERS`]
/// order after the enable toggle.
const MATTE_QUALIFIER_LABELS: [&str; 9] = [
    "Hue centre (cd)",
    "Hue width (cd)",
    "Hue softness (cd)",
    "Sat low (bp)",
    "Sat high (bp)",
    "Sat softness (bp)",
    "Luma low (bp)",
    "Luma high (bp)",
    "Luma softness (bp)",
];

/// The label of the tracking control (CC5 §6).
pub(crate) const MATTE_TRACK_BUTTON_LABEL: &str = "Track window…";

/// CC5 defers manual keyframe authoring, and says so rather than implying it.
const MATTE_KEYFRAME_NOTE: &str = "Automation is shown and clearable here. Setting keyframes by \
     hand is deferred in CC5 (§11); editing a keyframed control writes its static value.";

/// The Hold-only rule, surfaced where the tokens are (CC5 §5.1).
const MATTE_HOLD_ONLY_NOTE: &str =
    "Tokens and counts accept Hold keyframes only; core rejects any other interpolation.";

/// Stable coalesce key for one window-move gesture (CC5 §6).
pub(crate) fn matte_window_move_coalesce_key(
    clip: ClipId,
    effect: EffectId,
    window: usize,
) -> String {
    format!("matte_window_move:{}:{}:{window}", clip.0, effect.0)
}

/// Stable coalesce key for one window-resize gesture (CC5 §6).
pub(crate) fn matte_window_resize_coalesce_key(
    clip: ClipId,
    effect: EffectId,
    window: usize,
) -> String {
    format!("matte_window_resize:{}:{}:{window}", clip.0, effect.0)
}

/// Stable coalesce key for one window-rotate gesture (CC5 §6).
pub(crate) fn matte_window_rotate_coalesce_key(
    clip: ClipId,
    effect: EffectId,
    window: usize,
) -> String {
    format!("matte_window_rotate:{}:{}:{window}", clip.0, effect.0)
}

/// Stable coalesce key for one matte mix drag (CC5 §6).
pub(crate) fn matte_mix_coalesce_key(clip: ClipId, effect: EffectId) -> String {
    format!("matte_mix:{}:{}", clip.0, effect.0)
}

/// The coalesce key one overlay gesture belongs to (CC5 §6).
pub(crate) fn matte_gesture_coalesce_key(
    hit: MatteHit,
    clip: ClipId,
    effect: EffectId,
    window: usize,
) -> String {
    match hit {
        MatteHit::Move => matte_window_move_coalesce_key(clip, effect, window),
        MatteHit::Resize(_) => matte_window_resize_coalesce_key(clip, effect, window),
        MatteHit::Rotate => matte_window_rotate_coalesce_key(clip, effect, window),
        MatteHit::Feather => format!("matte_window_feather:{}:{}:{window}", clip.0, effect.0),
    }
}

/// A per-control key for the matte scalars the overlay never drives.
fn matte_parameter_coalesce_key(clip: ClipId, effect: EffectId, name: &str) -> String {
    format!("matte_param:{}:{}:{name}", clip.0, effect.0)
}

/// One window's eight stored integers, in `matte_window_parameter_names` order.
fn matte_window_values(window: &MatteWindowParams) -> [i64; 8] {
    [
        window.shape_token,
        window.center_x_bp,
        window.center_y_bp,
        window.half_width_bp,
        window.half_height_bp,
        window.rotation_cd,
        window.feather_bp,
        window.invert,
    ]
}

/// Write window `index` to `values`: one `SetEffectParam` per control that
/// actually changes.
///
/// Every window control is independently bounded, so the batch is valid in any
/// order and every intermediate document is valid — which is what lets the
/// remove path shift a later window down before it decrements the count.
///
/// `stored` is what the slot holds now. A parameter already at its new value is
/// skipped, the same rule [`matte_reset_needs_write`] applies: re-stating a
/// value writes it into the stored map, which is how a shift down the window
/// list turns unstored neutrals into stored ones and grows the project file
/// with parameters nobody set.
#[must_use]
pub(crate) fn matte_window_edit_operations(
    clip: ClipId,
    effect: EffectId,
    index: usize,
    values: &MatteWindowParams,
    stored: &MatteWindowParams,
) -> Vec<Operation> {
    let Some(names) = kinewright_core::matte_window_parameter_names(index) else {
        return Vec::new();
    };
    names
        .iter()
        .zip(matte_window_values(values))
        .zip(matte_window_values(stored))
        .filter(|((_, value), previous)| value != previous)
        .map(|((name, value), _)| effect_param_operation(clip, effect, name, value))
        .collect()
}

/// Move window `from`'s automation onto window `to`, or clear `to`'s when
/// `from` is `None` (CC5 §5.1).
///
/// CC5 §5.1 makes a window's centre, half-extents, rotation and feather fully
/// keyframable and its tokens `Hold`-keyframable, so a slot rewrite that moved
/// only the eight stored integers would leave the rewritten window rendering
/// the *previous* occupant's curves — and a keyframed parameter is resolved from
/// its curve, so those curves override the values the rewrite just wrote. The
/// tracks travel with the values, which is also what makes a tracked window
/// survive the removal of the window above it.
///
/// Only parameters that actually carry automation produce an operation, so an
/// unkeyframed matte's Add and Remove batches are byte-identical to before.
fn matte_window_keyframe_shift_operations(
    clip: ClipId,
    effect: &Effect,
    to: usize,
    from: Option<usize>,
) -> Vec<Operation> {
    let Some(destination) = kinewright_core::matte_window_parameter_names(to) else {
        return Vec::new();
    };
    let source = from.and_then(kinewright_core::matte_window_parameter_names);
    let mut operations = Vec::new();
    for (control, name) in destination.iter().enumerate() {
        match source.and_then(|names| effect.keyframes.get(names[control])) {
            Some(curve) => operations.push(Operation::SetEffectKeyframes {
                clip,
                effect: effect.id,
                name: (*name).to_owned(),
                curve: curve.clone(),
            }),
            None if effect.keyframes.contains_key(*name) => {
                operations.push(clear_keyframes_operation(clip, effect.id, name));
            }
            None => {}
        }
    }
    operations
}

/// Add one geometric window (CC5 §6).
///
/// The new window is the descriptor neutral — a centred rect covering the
/// middle half of the frame — so only what the slot does not already store is
/// written; a fresh node therefore grows by exactly the count, and a slot left
/// behind by an earlier removal is reset instead of resurfacing. `matte_enabled`
/// is written first when the master switch is off, because a window on a
/// disabled matte would draw an outline over a node that ignores it. The count
/// is written last, so no intermediate document names a window whose parameters
/// have not landed yet.
#[must_use]
pub(crate) fn matte_add_window_operations(clip: ClipId, effect: &Effect) -> Vec<Operation> {
    let params = MatteParams::from_effect(effect);
    let index = params.window_count;
    if index >= MATTE_WINDOW_LIMIT {
        return Vec::new();
    }
    let Some(names) = kinewright_core::matte_window_parameter_names(index) else {
        return Vec::new();
    };
    let mut operations = Vec::with_capacity(names.len() + 2);
    if !params.is_enabled() {
        operations.push(effect_param_operation(
            clip,
            effect.id,
            MATTE_ENABLED_PARAMETER,
            1,
        ));
    }
    let stored = params.windows[index];
    let fresh = MatteWindowParams::NEUTRAL;
    for ((name, value), previous) in names
        .iter()
        .zip(matte_window_values(&fresh))
        .zip(matte_window_values(&stored))
    {
        if value != previous {
            operations.push(effect_param_operation(clip, effect.id, name, value));
        }
    }
    operations.extend(matte_window_keyframe_shift_operations(
        clip, effect, index, None,
    ));
    operations.push(effect_param_operation(
        clip,
        effect.id,
        MATTE_WINDOW_COUNT_PARAMETER,
        i64::try_from(index + 1).unwrap_or(0),
    ));
    operations
}

/// Remove window `index` (CC5 §6).
///
/// Later windows shift down first and the count is decremented last, so every
/// intermediate document is a legal project: the count never names a slot whose
/// values have not been written yet, and the windows keep their order.
#[must_use]
pub(crate) fn matte_remove_window_operations(
    clip: ClipId,
    effect: &Effect,
    index: usize,
) -> Vec<Operation> {
    let params = MatteParams::from_effect(effect);
    if index >= params.window_count {
        return Vec::new();
    }
    let mut operations = Vec::new();
    let vacated = params.window_count - 1;
    for slot in index..vacated {
        operations.extend(matte_window_edit_operations(
            clip,
            effect.id,
            slot,
            &params.windows[slot + 1],
            &params.windows[slot],
        ));
        // The automation moves with the values it belongs to (CC5 §5.1).
        operations.extend(matte_window_keyframe_shift_operations(
            clip,
            effect,
            slot,
            Some(slot + 1),
        ));
    }
    operations.extend(matte_window_keyframe_shift_operations(
        clip, effect, vacated, None,
    ));
    operations.push(effect_param_operation(
        clip,
        effect.id,
        MATTE_WINDOW_COUNT_PARAMETER,
        i64::try_from(vacated).unwrap_or(0),
    ));
    operations
}

/// Write the whole qualifier leg from one resolved value (CC5 §2.2).
#[must_use]
pub(crate) fn matte_qualifier_operations(
    clip: ClipId,
    effect: EffectId,
    qualifier: &MatteQualifierParams,
) -> Vec<Operation> {
    let values = [
        qualifier.enabled,
        qualifier.hue_center_cd,
        qualifier.hue_width_cd,
        qualifier.hue_softness_cd,
        qualifier.sat_low_bp,
        qualifier.sat_high_bp,
        qualifier.sat_softness_bp,
        qualifier.luma_low_bp,
        qualifier.luma_high_bp,
        qualifier.luma_softness_bp,
    ];
    MATTE_QUALIFIER_PARAMETERS
        .iter()
        .zip(values)
        .map(|(name, value)| effect_param_operation(clip, effect, name, value))
        .collect()
}

/// The parameters one overlay gesture owns, and nothing else (CC5 §6).
///
/// A move writes exactly two parameters, which is why the overlay uses the
/// multi-operation live push; a rotate writes one; a resize writes the axes its
/// handle drives.
#[must_use]
pub(crate) fn matte_window_drag_operations(
    clip: ClipId,
    effect: EffectId,
    index: usize,
    hit: MatteHit,
    values: &MatteWindowParams,
) -> Vec<Operation> {
    let Some(names) = kinewright_core::matte_window_parameter_names(index) else {
        return Vec::new();
    };
    let mut operations = Vec::with_capacity(2);
    let mut write = |slot: usize, value: i64| {
        operations.push(effect_param_operation(clip, effect, names[slot], value));
    };
    match hit {
        MatteHit::Move => {
            write(1, values.center_x_bp);
            write(2, values.center_y_bp);
        }
        MatteHit::Resize(handle) => {
            if handle.drives_width() {
                write(3, values.half_width_bp);
            }
            if handle.drives_height() {
                write(4, values.half_height_bp);
            }
        }
        MatteHit::Rotate => write(5, values.rotation_cd),
        MatteHit::Feather => write(6, values.feather_bp),
    }
    operations
}

/// The CC5 §6 matte section, collapsed by default so a CC4 project's inspector
/// is unchanged.
///
/// The section reports its own expansion through [`InspectorEdits`]; the viewer
/// reads that report on the following frame to decide whether it takes pointer
/// input at all (CC5 §6, §12).
fn matte_section(
    ui: &mut egui::Ui,
    document: &Document,
    clip: &Clip,
    effect: &Effect,
    pending: &mut InspectorEdits,
) {
    let params = MatteParams::from_effect(effect);
    let id = matte_section_id(clip.id, effect.id);
    let was_open = matte_section_is_open(ui, id);
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
        .show_header(ui, |ui| {
            ui.label(egui::RichText::new("Matte (this correction)").strong());
            ui.colored_label(color::TEXT_MUTED, "Secondary");
        })
        .body(|ui| {
            matte_section_body(ui, clip, effect, &params, document, pending);
        });
    if matte_section_is_open(ui, id) {
        let node = MatteTarget::new(clip.id, effect.id);
        if !was_open {
            pending.matte_choice = Some(node);
        }
        pending.record_matte_expanded(node);
    }
}

/// The persistent id of one node's matte section.
///
/// Derived from the node's own identity alone, not from the `Ui` it happens to
/// be nested in: a clip id and an effect id already name exactly one node, and
/// an id that also depended on the surrounding groups would silently collapse
/// everybody's open sections the next time a card's layout changed. It also
/// means the section's open state can be named from outside the card — by the
/// rest of the app, and by a test without a window.
fn matte_section_id(clip: ClipId, effect: EffectId) -> egui::Id {
    egui::Id::new(("matte-section", clip.0, effect.0))
}

/// Whether the section is expanded, read after the header so a click this
/// frame is already reflected.
fn matte_section_is_open(ui: &egui::Ui, id: egui::Id) -> bool {
    egui::collapsing_header::CollapsingState::load(ui.ctx(), id)
        .is_some_and(|state| state.is_open())
}

#[allow(clippy::too_many_lines)]
fn matte_section_body(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    params: &MatteParams,
    document: &Document,
    pending: &mut InspectorEdits,
) {
    let linked_windows = document.has_linked_windows(clip.id, effect.id);
    ui.colored_label(
        color::TEXT_MUTED,
        "Gates this correction only. The layer Mask (layer alpha) is a compositing operation and \
         is not a secondary (CC5 §1).",
    );
    let mut enabled = params.is_enabled();
    let blocked =
        !enabled && hdr::skin_unavailable(ui, document, clip, effect, MATTE_ENABLED_PARAMETER);
    if ui
        .add_enabled(!blocked, egui::Checkbox::new(&mut enabled, "Enable matte"))
        .on_hover_text(MATTE_HOLD_ONLY_NOTE)
        .changed()
    {
        pending.push(effect_param_operation(
            clip.id,
            effect.id,
            MATTE_ENABLED_PARAMETER,
            i64::from(enabled),
        ));
    }

    if blocked {
        ui.colored_label(color::STATUS_WARNING, "Skin preset · SDR only");
    }
    let degenerate = params.degenerate_bands();
    if !degenerate.is_empty() {
        ui.colored_label(
            color::STATUS_WARNING,
            format!(
                "matte_band_inverted_by_automation: {} resolves with its low edge above its high \
                 edge, so that band evaluates to 0 (CC5 §2.6).",
                degenerate.join(", ")
            ),
        );
    }

    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "Windows {}/{MATTE_WINDOW_LIMIT}",
            params.window_count
        ));
        if ui
            .add_enabled(
                !blocked && params.window_count < MATTE_WINDOW_LIMIT,
                egui::Button::new("Add window"),
            )
            .on_hover_text("Add a centred rect window and enable the matte.")
            .clicked()
        {
            pending.extend(matte_add_window_operations(clip.id, effect));
        }
        ui.colored_label(color::TEXT_MUTED, "Combine");
        for (token, label) in [(0_i64, "Union"), (1, "Intersection")] {
            if ui
                .selectable_label(params.combine_token == token, label)
                .on_hover_text(MATTE_HOLD_ONLY_NOTE)
                .clicked()
                && params.combine_token != token
            {
                pending.push(effect_param_operation(
                    clip.id,
                    effect.id,
                    MATTE_COMBINE_PARAMETER,
                    token,
                ));
            }
        }
    });

    for index in 0..params.window_count {
        matte_window_row(ui, clip, effect, index, params, linked_windows, pending);
    }
    if params.window_count == 0 {
        ui.colored_label(
            color::TEXT_MUTED,
            "No windows: the geometric leg selects the whole frame.",
        );
    }

    matte_qualifier_rows(ui, clip, effect, params, document, pending);

    let mut invert = params.is_inverted();
    if ui
        .checkbox(&mut invert, "Invert matte")
        .on_hover_text(MATTE_HOLD_ONLY_NOTE)
        .changed()
    {
        pending.push(effect_param_operation(
            clip.id,
            effect.id,
            MATTE_INVERT_PARAMETER,
            i64::from(invert),
        ));
    }

    let mut percent = mix_percent(params.mix_bp, MATTE_MIX_BASIS_POINTS_MAX);
    ui.horizontal(|ui| {
        let slider = ui.add(mix_slider(
            &mut percent,
            MATTE_MIX_BASIS_POINTS_MAX,
            "Matte mix",
            "",
        ));
        if slider.drag_started() {
            pending.begin_gesture();
        }
        if slider.changed() {
            let operation = effect_param_operation(
                clip.id,
                effect.id,
                MATTE_MIX_PARAMETER,
                percent.saturating_mul(100),
            );
            if is_live_drag(&slider) {
                pending.push_live_value(
                    operation,
                    matte_mix_coalesce_key(clip.id, effect.id),
                    percent.saturating_mul(100) == params.mix_bp,
                );
            } else {
                pending.push_value(operation, percent.saturating_mul(100) == params.mix_bp);
            }
        }
        ui.monospace(format!("{} bp", params.mix_bp));
        ui.colored_label(
            color::TEXT_MUTED,
            "Scales the coverage: 0 % makes the node inactive while the matte is enabled.",
        );
    });

    color_node_keyframe_rows(
        ui,
        clip.id,
        effect,
        kinewright_core::matte_parameter_names(),
        pending,
    );
    ui.colored_label(color::TEXT_MUTED, MATTE_KEYFRAME_NOTE);
}

/// One window's row: shape, geometry, feather, invert, select, remove.
#[allow(clippy::too_many_lines)]
fn matte_window_row(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    index: usize,
    params: &MatteParams,
    linked_windows: bool,
    pending: &mut InspectorEdits,
) {
    let window = &params.windows[index];
    let Some(names) = kinewright_core::matte_window_parameter_names(index) else {
        return;
    };
    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("W{index}"));
            for (token, label) in [(1_i64, "Rect"), (2, "Ellipse")] {
                if ui
                    .selectable_label(window.shape_token == token, label)
                    .on_hover_text(MATTE_HOLD_ONLY_NOTE)
                    .clicked()
                    && window.shape_token != token
                {
                    pending.push(effect_param_operation(clip.id, effect.id, names[0], token));
                }
            }
            if ui
                .small_button("Select in viewer")
                .on_hover_text("Draw this window's handles on the Program viewer.")
                .clicked()
            {
                pending.matte_choice = Some(MatteTarget::new(clip.id, effect.id));
                pending.record_matte_window_selection(index, params.window_count);
            }
            if matches!(clip.content, ClipContent::Media)
                && ui.small_button(MATTE_TRACK_BUTTON_LABEL).clicked()
            {
                let target = MatteTarget::new(clip.id, effect.id);
                pending.matte_choice = Some(target);
                pending.record_matte_window_selection(index, params.window_count);
                pending.choose_viewer_tool(ToolChoice::Close);
                pending.track_window = Some((target, index));
            }
            if ui.add_enabled(!linked_windows, egui::Button::new("Remove").small())
                .on_disabled_hover_text("Detach the colour windows on this effect in Saved tracks before removing a window.")
                .clicked() {
                pending.extend(matte_remove_window_operations(clip.id, effect, index));
            }
        });
        let move_key = matte_window_move_coalesce_key(clip.id, effect.id, index);
        let resize_key = matte_window_resize_coalesce_key(clip.id, effect.id, index);
        let rotate_key = matte_window_rotate_coalesce_key(clip.id, effect.id, index);
        ui.horizontal_wrapped(|ui| {
            matte_integer_control(
                ui,
                clip.id,
                effect,
                names[1],
                "Centre X",
                window.center_x_bp,
                &move_key,
                pending,
            );
            matte_integer_control(
                ui,
                clip.id,
                effect,
                names[2],
                "Centre Y",
                window.center_y_bp,
                &move_key,
                pending,
            );
        });
        ui.horizontal_wrapped(|ui| {
            matte_integer_control(
                ui,
                clip.id,
                effect,
                names[3],
                "Half width",
                window.half_width_bp,
                &resize_key,
                pending,
            );
            matte_integer_control(
                ui,
                clip.id,
                effect,
                names[4],
                "Half height",
                window.half_height_bp,
                &resize_key,
                pending,
            );
        });
        ui.horizontal_wrapped(|ui| {
            matte_integer_control(
                ui,
                clip.id,
                effect,
                names[5],
                "Rotation (cd)",
                window.rotation_cd,
                &rotate_key,
                pending,
            );
            matte_integer_control(
                ui,
                clip.id,
                effect,
                names[6],
                "Feather",
                window.feather_bp,
                &matte_parameter_coalesce_key(clip.id, effect.id, names[6]),
                pending,
            );
            let mut invert = window.is_inverted();
            if ui
                .checkbox(&mut invert, "Invert")
                .on_hover_text(MATTE_HOLD_ONLY_NOTE)
                .changed()
            {
                pending.push(effect_param_operation(
                    clip.id,
                    effect.id,
                    names[7],
                    i64::from(invert),
                ));
            }
        });
    });
}

/// The inclusive bounds one matte control is stored under (CC5 §2.2).
///
/// Read from the node's own `EFFECT_DESCRIPTORS` entry rather than transcribed
/// at the call site: the descriptor is what `SetEffectParam` validates against,
/// so a slider built from anything else can offer a value core will reject — or
/// refuse one core would accept. An unregistered name yields an inert control
/// rather than an invented range; the section only draws registered names, and
/// a test pins that.
fn matte_parameter_range(effect: &Effect, name: &str, value: i64) -> std::ops::RangeInclusive<i64> {
    let Some(parameter) = kinewright_core::effect_descriptor(&effect.name)
        .and_then(|descriptor| descriptor.parameter(name))
    else {
        debug_assert!(
            !is_matte_capable_color_node(&effect.name),
            "unregistered matte control {name} on {}",
            effect.name
        );
        return value..=value;
    };
    parameter.min..=parameter.max
}

/// One bounded integer matte control, live-coalesced under `coalesce_key`.
#[allow(clippy::too_many_arguments)]
fn matte_integer_control(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    name: &str,
    label: &str,
    value: i64,
    coalesce_key: &str,
    pending: &mut InspectorEdits,
) {
    let mut edited = value;
    ui.label(label);
    let response = ui.add(crate::inspector_ui::intent_drag_value(
        &mut edited,
        |field| field.range(matte_parameter_range(effect, name, value)),
    ));
    record_matte_edit(
        &response,
        clip,
        effect.id,
        name,
        (value, edited),
        coalesce_key,
        pending,
    );
}

fn record_matte_edit(
    response: &egui::Response,
    clip: ClipId,
    effect: EffectId,
    name: &str,
    (value, edited): (i64, i64),
    coalesce_key: &str,
    pending: &mut InspectorEdits,
) {
    if response.drag_started() {
        pending.begin_gesture();
    }
    if relative_value_changed(response) {
        let operation = effect_param_operation(clip, effect, name, edited);
        if is_live_drag(response) {
            pending.push_live_value(operation, coalesce_key.to_owned(), edited == value);
        } else {
            pending.push_value(operation, edited == value);
        }
    }
}

/// The HSL qualifier controls (CC5 §2.4).
fn matte_qualifier_rows(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    params: &MatteParams,
    document: &Document,
    pending: &mut InspectorEdits,
) {
    let reference = document.color_context.management.working_reference;
    let qualifier = params.qualifier;
    let blocked = !qualifier.is_enabled()
        && hdr::skin_unavailable(ui, document, clip, effect, MATTE_QUALIFIER_PARAMETERS[0]);
    ui.horizontal_wrapped(|ui| {
        let mut enabled = qualifier.is_enabled();
        if ui
            .add_enabled(
                !blocked,
                egui::Checkbox::new(&mut enabled, "Qualifier (HSL)"),
            )
            .on_hover_text(
                "Judged on the value entering this node, in the grade709 encoding (CC5 §2.4).",
            )
            .changed()
        {
            pending.push(effect_param_operation(
                clip.id,
                effect.id,
                MATTE_QUALIFIER_PARAMETERS[0],
                i64::from(enabled),
            ));
        }
        if qualifier.hue_leg_disabled() {
            ui.colored_label(
                color::TEXT_MUTED,
                "Hue leg disabled at 180°: achromatic pixels are included.",
            );
        }
    });
    if blocked {
        ui.colored_label(color::STATUS_WARNING, "Skin preset · SDR only");
    }
    hdr::qualifier_actions(ui, reference.space, clip.id, effect, params, pending);
    let mut labels = MATTE_QUALIFIER_LABELS;
    let mut groups = ["Hue", "Saturation", "Luma"];
    if reference.space == WorkingSpace::Hdr2020 {
        groups[2] = "Luma · neutral reference";
        labels[6..].copy_from_slice(&["Low (nits)", "High (nits)", "Softness (selector bp)"]);
    }
    let values = [
        qualifier.hue_center_cd,
        qualifier.hue_width_cd,
        qualifier.hue_softness_cd,
        qualifier.sat_low_bp,
        qualifier.sat_high_bp,
        qualifier.sat_softness_bp,
        qualifier.luma_low_bp,
        qualifier.luma_high_bp,
        qualifier.luma_softness_bp,
    ];
    for (index, ((name, label), value)) in MATTE_QUALIFIER_PARAMETERS
        .iter()
        .skip(1)
        .zip(labels)
        .zip(values)
        .enumerate()
    {
        if index % 3 == 0 {
            ui.label(
                egui::RichText::new(groups[index / 3])
                    .size(type_size::CAPTION)
                    .strong(),
            );
        }
        ui.horizontal(|ui| {
            if reference.space == WorkingSpace::Hdr2020 && matches!(index, 6 | 7) {
                ui.label(label);
                hdr::endpoint(ui, reference, clip.id, effect, name, value, pending);
                return;
            }
            matte_integer_control(
                ui,
                clip.id,
                effect,
                name,
                label,
                value,
                &matte_parameter_coalesce_key(clip.id, effect.id, name),
                pending,
            );
        });
    }
}

/// Stable per-wheel coalesce key for one live trackball or master drag.
fn wheels_coalesce_key(clip: ClipId, effect: EffectId, control: ColorWheelControl) -> String {
    format!(
        "wheels:{}:{}:{}",
        clip.0,
        effect.0,
        color_wheel_widget::control_token(control)
    )
}

/// Stable per-curve coalesce key for one live curve-point drag.
fn curves_coalesce_key(clip: ClipId, effect: EffectId, curve: ColorCurveChannel) -> String {
    format!("curves:{}:{}:{}", clip.0, effect.0, curve.name())
}

/// The CC3 §7 `color_wheels` card: three trackballs, a bypass toggle, a reset,
/// and the keyframe state of every control.
fn color_wheels_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    stage_index: usize,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    let Some(descriptor) = kinewright_core::effect_descriptor("color_wheels") else {
        return;
    };
    let params = ColorWheelsParams::from_effect(effect);
    ui.group(|ui| {
        color_node_header(
            ui,
            clip,
            effect,
            &descriptor,
            stage_index,
            "Colour wheels",
            looks,
            pending,
        );
        if looks.is_hdr() {
            ui.colored_label(
                color::TEXT_MUTED,
                "Rec.2020 · grade709 · unbounded signed CDL",
            );
        }
        ui.horizontal_wrapped(|ui| {
            for control in ColorWheelControl::ALL {
                let state = wheel_state(effect, params, control);
                let response = color_wheel(ui, &state);
                apply_wheel_response(clip.id, effect, control, &response, pending);
            }
        });
        let names: Vec<&'static str> = descriptor
            .parameters
            .iter()
            .map(|parameter| parameter.name)
            .filter(|name| !is_matte_parameter(name))
            .collect();
        color_node_keyframe_rows(ui, clip.id, effect, &names, pending);
        matte_section(ui, looks.document, clip, effect, pending);
    });
}

/// One trackball's document state, read from the stored integers.
fn wheel_state(
    effect: &Effect,
    params: ColorWheelsParams,
    control: ColorWheelControl,
) -> ColorWheelState {
    ColorWheelState {
        control,
        values: ColorWheelControlSet {
            master: params.control(control, ColorWheelChannel::Master),
            red: params.control(control, ColorWheelChannel::Red),
            green: params.control(control, ColorWheelChannel::Green),
            blue: params.control(control, ColorWheelChannel::Blue),
        },
        keyframed: ColorWheelChannel::ALL
            .map(|channel| parameter_is_keyframed(effect, control.parameter_name(channel))),
    }
}

/// Turn one frame of trackball interaction into operations.
///
/// A drag emits one batch per frame under the wheel's coalesce key, so the
/// preview stays live while the whole gesture collapses to a single undo entry
/// (CC3 §7). A double-click is a discrete reset of that wheel's four controls.
fn apply_wheel_response(
    clip: ClipId,
    effect: &Effect,
    control: ColorWheelControl,
    response: &crate::color_wheel_widget::ColorWheelResponse,
    pending: &mut InspectorEdits,
) {
    if response.gesture_started {
        pending.begin_gesture();
    }
    if response.reset {
        pending.extend(wheel_reset_operations(clip, effect, control));
        return;
    }
    if response.changes.is_empty() {
        return;
    }
    let operations = response.changes.iter().map(|(channel, value)| {
        effect_param_operation(clip, effect.id, control.parameter_name(*channel), *value)
    });
    if response.live {
        let params = ColorWheelsParams::from_effect(effect);
        let unchanged = response
            .changes
            .iter()
            .all(|(channel, value)| params.control(control, *channel) == *value);
        pending.extend_live_value(
            operations,
            wheels_coalesce_key(clip, effect.id, control),
            unchanged,
        );
    } else {
        pending.extend(operations);
    }
}

/// Reset one wheel: its four controls to their neutrals, plus a keyframe clear
/// for each that carries automation.
fn wheel_reset_operations(
    clip: ClipId,
    effect: &Effect,
    control: ColorWheelControl,
) -> Vec<Operation> {
    let (_, _, neutral) = control.bounds();
    let mut operations = Vec::with_capacity(ColorWheelChannel::ALL.len());
    for channel in ColorWheelChannel::ALL {
        let name = control.parameter_name(channel);
        operations.push(effect_param_operation(clip, effect.id, name, neutral));
        if parameter_is_keyframed(effect, name) {
            operations.push(clear_keyframes_operation(clip, effect.id, name));
        }
    }
    operations
}

/// The CC3 §7 `color_curves` card: a channel selector, the curve editor, a
/// per-curve reset, and the automation-truncation warning.
fn color_curves_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    stage_index: usize,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    let Some(descriptor) = kinewright_core::effect_descriptor("color_curves") else {
        return;
    };
    let resolved = ResolvedCurves::from_effect(effect);
    ui.group(|ui| {
        color_node_header(
            ui,
            clip,
            effect,
            &descriptor,
            stage_index,
            "Colour curves",
            looks,
            pending,
        );
        if looks.is_hdr() {
            ui.colored_label(
                color::TEXT_MUTED,
                "Rec.2020 · grade709 · endpoint extrapolation",
            );
        }

        let truncated = automation_truncated_curves_cached(ui, effect, &resolved);
        if !truncated.is_empty() {
            let names = truncated
                .iter()
                .map(|curve| curve.name())
                .collect::<Vec<_>>()
                .join(", ");
            ui.colored_label(
                color::STATUS_WARNING,
                format!(
                    "curve_truncated_by_automation: {names} resolves without strictly increasing \
                     x, so the curve renders as its longest valid prefix (CC3 §3.4)."
                ),
            );
        }

        let selection_id = ui.make_persistent_id(("color-curves-channel", clip.id.0, effect.id.0));
        let mut selected = ui
            .data(|data| data.get_temp::<ColorCurveChannel>(selection_id))
            .unwrap_or(ColorCurveChannel::Master);
        ui.horizontal(|ui| {
            for curve in ColorCurveChannel::ALL {
                if ui
                    .selectable_label(selected == curve, curve_editor_widget::curve_label(curve))
                    .clicked()
                {
                    selected = curve;
                }
            }
            if ui
                .small_button("Reset curve")
                .on_hover_text("Restore this curve to (0, 0) and (10000, 10000).")
                .clicked()
            {
                pending.extend(curve_reset_operations(clip.id, effect, selected));
            }
        });
        ui.data_mut(|data| data.insert_temp(selection_id, selected));

        let points = resolved.curve(selected).points.clone();
        let editor_id = ui.make_persistent_id(("color-curve-editor", clip.id.0, effect.id.0));
        let response = curve_editor(ui, &points, selected, editor_id);
        apply_curve_response(clip.id, effect, selected, &points, &response, pending);
        ui.colored_label(
            color::TEXT_MUTED,
            format!(
                "{} points · click to add · drag to shape · right-click or Delete to remove · \
                 double-click to reset",
                points.len()
            ),
        );

        color_curve_keyframe_rows(ui, clip.id, effect, pending);
        matte_section(ui, looks.document, clip, effect, pending);
    });
}

/// The keyframe indicators of a `color_curves` card (CC3 §7).
///
/// §7 requires an indicator per keyframed control, not per keyframed control
/// *of the curve that happens to be selected*: automation on the red curve
/// must stay visible while the master curve is on screen, otherwise switching
/// tabs is the only way to discover it. Rows are grouped by owning curve so a
/// bare `red_y3` is still attributable.
fn color_curve_keyframe_rows(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    pending: &mut InspectorEdits,
) {
    let groups = color_curve_keyframe_groups(effect);
    if groups.is_empty() {
        return;
    }
    ui.colored_label(color::STATUS_WARNING, KEYFRAME_ROWS_NOTE);
    for (label, names) in groups {
        ui.label(egui::RichText::new(label).size(type_size::CAPTION).strong());
        for name in names {
            keyframed_parameter_row(ui, clip, effect, name, pending);
        }
    }
}

/// The keyframed controls of a `color_curves` node, grouped by owner in
/// `ColorCurveChannel::ALL` order with the node-owned `bypass` last.
fn color_curve_keyframe_groups(effect: &Effect) -> Vec<(&'static str, Vec<&'static str>)> {
    let mut groups: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    for curve in ColorCurveChannel::ALL {
        let keyframed: Vec<&'static str> = curve
            .parameter_names()
            .iter()
            .copied()
            .filter(|name| parameter_is_keyframed(effect, name))
            .collect();
        if !keyframed.is_empty() {
            groups.push((curve_group_label(curve), keyframed));
        }
    }
    if parameter_is_keyframed(effect, COLOR_NODE_BYPASS_PARAMETER) {
        groups.push(("Node", vec![COLOR_NODE_BYPASS_PARAMETER]));
    }
    groups
}

/// The heading of one keyframe group. The tab strip abbreviates the three
/// channels to `R`/`G`/`B`; a group heading standing above a bare `red_y3` has
/// to spell the curve out.
const fn curve_group_label(curve: ColorCurveChannel) -> &'static str {
    match curve {
        ColorCurveChannel::Master => "Master",
        ColorCurveChannel::Red => "Red",
        ColorCurveChannel::Green => "Green",
        ColorCurveChannel::Blue => "Blue",
    }
}

/// Turn one frame of curve interaction into operations.
fn apply_curve_response(
    clip: ClipId,
    effect: &Effect,
    curve: ColorCurveChannel,
    current: &[(i32, i32)],
    response: &crate::curve_editor_widget::CurveEditorResponse,
    pending: &mut InspectorEdits,
) {
    if response.gesture_started {
        pending.begin_gesture();
    }
    if response.reset {
        pending.extend(curve_reset_operations(clip, effect, curve));
        return;
    }
    let Some(points) = response.points.as_deref() else {
        return;
    };
    let operations = curve_edit_operations(clip, effect.id, curve, current, points);
    if response.live {
        pending.extend_live_value(
            operations,
            curves_coalesce_key(clip, effect.id, curve),
            current == points,
        );
    } else {
        pending.extend(operations);
    }
}

/// The operations that turn one curve's stored points into `next`.
///
/// CC3 §2.4: only `{curve}_point_count` and the active points' coordinates are
/// written, because an omitted parameter resolves to its neutral.
///
/// Core validates every `SetEffectParam` against the document the change would
/// produce, so the *order* inside the batch is load-bearing: an intermediate
/// state whose active prefix is not strictly increasing in `x` would be
/// rejected even though both the start and the end state are legal. Inserting a
/// point moves every later coordinate to a smaller `x`, so ascending writes are
/// safe; removing one moves them to a larger `x`, so the count shrinks first
/// and the writes run descending. Anything else collapses the active prefix to
/// two points, rewrites, and restores the count.
fn curve_edit_operations(
    clip: ClipId,
    effect: EffectId,
    curve: ColorCurveChannel,
    current: &[(i32, i32)],
    next: &[(i32, i32)],
) -> Vec<Operation> {
    let mut operations = Vec::with_capacity(2 + next.len() * 2);
    let count = |operations: &mut Vec<Operation>, value: usize| {
        operations.push(effect_param_operation(
            clip,
            effect,
            curve.point_count_parameter(),
            i64::try_from(value).unwrap_or(i64::MAX),
        ));
    };
    let point = |operations: &mut Vec<Operation>, index: usize| {
        let (Some(x_name), Some(y_name)) = (curve.x_parameter(index), curve.y_parameter(index))
        else {
            return;
        };
        let (x, y) = next[index];
        operations.push(effect_param_operation(clip, effect, x_name, i64::from(x)));
        operations.push(effect_param_operation(clip, effect, y_name, i64::from(y)));
    };

    let moves_left = next
        .iter()
        .zip(current)
        .all(|(next, current)| next.0 <= current.0);
    let moves_right = next.len() <= current.len()
        && next
            .iter()
            .zip(current)
            .all(|(next, current)| next.0 >= current.0);
    debug_assert!(
        !moves_right || next.len() <= current.len(),
        "the count-first curve branch must never grow the active prefix",
    );
    if moves_left {
        for index in 0..next.len() {
            point(&mut operations, index);
        }
        count(&mut operations, next.len());
    } else if moves_right {
        count(&mut operations, next.len());
        for index in (0..next.len()).rev() {
            point(&mut operations, index);
        }
    } else {
        count(&mut operations, kinewright_core::COLOR_CURVE_MIN_POINTS);
        for index in kinewright_core::COLOR_CURVE_MIN_POINTS..next.len() {
            point(&mut operations, index);
        }
        if next
            .first()
            .is_some_and(|first| current.get(1).is_some_and(|second| first.0 < second.0))
        {
            point(&mut operations, 0);
            point(&mut operations, 1);
        } else {
            point(&mut operations, 1);
            point(&mut operations, 0);
        }
        count(&mut operations, next.len());
    }
    operations
}

/// The structural identity a curve reset targets: `(0, 0)` and
/// `(10000, 10000)` (CC3 §2.3).
const CURVE_RESET_POINTS: [(i32, i32); COLOR_CURVE_MIN_POINTS] = [
    (0, 0),
    (
        COLOR_CURVE_WHITE_BASIS_POINTS,
        COLOR_CURVE_WHITE_BASIS_POINTS,
    ),
];

/// Reset one curve: its 33 parameters to their neutrals, plus a keyframe clear
/// for each that carries automation (CC3 §5).
fn curve_reset_operations(
    clip: ClipId,
    effect: &Effect,
    curve: ColorCurveChannel,
) -> Vec<Operation> {
    let mut operations = curve_reset_parameter_operations(clip, effect, curve);
    for parameter in curve.parameters() {
        if parameter_is_keyframed(effect, parameter.name) {
            operations.push(clear_keyframes_operation(clip, effect.id, parameter.name));
        }
    }
    operations
}

/// The `SetEffectParam`s of one curve reset, in an order core accepts.
///
/// Descriptor order is *not* accepted: it writes `x0` first, and from a stored
/// `x0 = -2000, x1 = -1000` the intermediate `x0 = 0, x1 = -1000` is not
/// strictly increasing, so core rejects the operation and `apply_batch`
/// discards the entire reset. The active pair therefore goes through
/// [`curve_edit_operations`], which already owns the proof that one of the two
/// write orders is always legal; the remaining points are written afterwards,
/// while `{curve}_point_count` is back at two and they are inactive.
fn curve_reset_parameter_operations(
    clip: ClipId,
    effect: &Effect,
    curve: ColorCurveChannel,
) -> Vec<Operation> {
    let stored = stored_curve_points(effect, curve);
    let mut operations =
        curve_edit_operations(clip, effect.id, curve, &stored, &CURVE_RESET_POINTS);
    let descriptors = curve.parameters();
    let neutral = |name: &str| {
        descriptors
            .iter()
            .find(|parameter| parameter.name == name)
            .map_or(i64::from(COLOR_CURVE_WHITE_BASIS_POINTS), |parameter| {
                parameter.neutral
            })
    };
    for index in COLOR_CURVE_MIN_POINTS..COLOR_CURVE_MAX_POINTS {
        let (Some(x_name), Some(y_name)) = (curve.x_parameter(index), curve.y_parameter(index))
        else {
            break;
        };
        operations.push(effect_param_operation(
            clip,
            effect.id,
            x_name,
            neutral(x_name),
        ));
        operations.push(effect_param_operation(
            clip,
            effect.id,
            y_name,
            neutral(y_name),
        ));
    }
    operations
}

/// The *stored*, untruncated point list of one curve.
///
/// Reset ordering must reason about the prefix core validates, which is
/// `{curve}_point_count` raw parameters, not about the §3.4-truncated list the
/// editor draws.
fn stored_curve_points(effect: &Effect, curve: ColorCurveChannel) -> Vec<(i32, i32)> {
    let descriptors = curve.parameters();
    let stored = |index: usize| -> i64 {
        let descriptor = &descriptors[index];
        effect
            .parameters
            .get(descriptor.name)
            .and_then(|value| match value {
                ParamValue::Integer(value) => Some(*value),
                ParamValue::Boolean(_) | ParamValue::Text(_) => None,
            })
            .unwrap_or(descriptor.neutral)
    };
    let minimum = i64::try_from(COLOR_CURVE_MIN_POINTS).unwrap_or(2);
    let maximum = i64::try_from(COLOR_CURVE_MAX_POINTS).unwrap_or(16);
    let count =
        usize::try_from(stored(0).clamp(minimum, maximum)).unwrap_or(COLOR_CURVE_MIN_POINTS);
    let coordinate = |value: i64| {
        i32::try_from(value.clamp(COLOR_CURVE_COORDINATE_MIN, COLOR_CURVE_COORDINATE_MAX))
            .unwrap_or(COLOR_CURVE_WHITE_BASIS_POINTS)
    };
    (0..count)
        .map(|index| {
            (
                coordinate(stored(1 + index * 2)),
                coordinate(stored(2 + index * 2)),
            )
        })
        .collect()
}

/// The curves CC3 §3.4 truncation shortens at any keyframe boundary.
///
/// Truncation is a property of the *resolved* curve, so the scan evaluates the
/// node at frame zero and at every curve keyframe. The list is bounded so a
/// pathological automation curve cannot stall the inspector.
fn automation_truncated_curves(effect: &Effect) -> Vec<ColorCurveChannel> {
    const SCAN_LIMIT: usize = 64;
    let mut frames = vec![TimeCode::ZERO];
    for (name, curve) in &effect.keyframes {
        if ColorCurveChannel::owning(name).is_none() && *name != COLOR_NODE_BYPASS_PARAMETER {
            continue;
        }
        frames.extend(curve.keyframes.iter().map(|keyframe| keyframe.at));
    }
    frames.sort_unstable();
    frames.dedup();
    frames.truncate(SCAN_LIMIT);
    let mut truncated = Vec::new();
    for at in frames {
        let resolved = ResolvedCurves::from_effect(&effect.evaluated_at(at));
        if resolved.bypass() {
            continue;
        }
        for curve in resolved.truncated_curves() {
            if !truncated.contains(&curve) {
                truncated.push(curve);
            }
        }
    }
    truncated
}

/// [`automation_truncated_curves`] at UI cost.
///
/// The scan clones the node's 133-parameter map once per scanned frame, so
/// running it unconditionally every frame costs up to 64 clones for a warning
/// that changes only when the automation does. A node with no automation needs
/// no scan at all: `resolved` is already the answer. A node with automation is
/// scanned once and memoised in egui's temporary store under a fingerprint of
/// its keyframes, so editing them invalidates the entry.
fn automation_truncated_curves_cached(
    ui: &egui::Ui,
    effect: &Effect,
    resolved: &ResolvedCurves,
) -> Vec<ColorCurveChannel> {
    if effect.keyframes.is_empty() {
        return if resolved.bypass() {
            Vec::new()
        } else {
            resolved.truncated_curves()
        };
    }
    let id = ui.make_persistent_id(("color-curves-truncation", effect.id.0));
    let fingerprint = keyframe_fingerprint(effect);
    if let Some((cached, curves)) =
        ui.data(|data| data.get_temp::<(u64, Vec<ColorCurveChannel>)>(id))
        && cached == fingerprint
    {
        return curves;
    }
    let curves = automation_truncated_curves(effect);
    ui.data_mut(|data| data.insert_temp(id, (fingerprint, curves.clone())));
    curves
}

/// A cheap hash of everything the truncation scan reads out of a node's
/// automation.
///
/// Interpolation is deliberately excluded: the scan only evaluates the effect
/// *at* keyframe frames, where every interpolation mode agrees.
fn keyframe_fingerprint(effect: &Effect) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (name, curve) in &effect.keyframes {
        name.hash(&mut hasher);
        curve.keyframes.len().hash(&mut hasher);
        for keyframe in &curve.keyframes {
            keyframe.at.0.hash(&mut hasher);
            keyframe.value.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The shared header of a CC3 colour-node card: name, stage index, bypass,
/// reset, and remove, plus the CC6 §8.3 clipping-contribution line.
#[allow(clippy::too_many_arguments)]
fn color_node_header(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    descriptor: &kinewright_core::EffectDescriptor,
    stage_index: usize,
    title: &str,
    looks: &LookInspectorContext<'_>,
    pending: &mut InspectorEdits,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(title).strong());
        ui.colored_label(color::TEXT_MUTED, format!("Stage {stage_index}"));
        let mut bypass = bypass_token(effect) >= 1;
        if ui
            .checkbox(&mut bypass, "Bypass")
            .on_hover_text(
                "A bypassed node keeps its position and every value and renders as the exact \
                 identity (CC3 §5).",
            )
            .changed()
        {
            pending.push(effect_param_operation(
                clip.id,
                effect.id,
                COLOR_NODE_BYPASS_PARAMETER,
                i64::from(bypass),
            ));
        }
        if looks
            .reset_button(ui, clip.id, effect.id, "Reset")
            .on_hover_text("Return every control to its neutral and clear its automation.")
            .clicked()
        {
            pending.extend(color_node_reset_operations(clip.id, effect, descriptor));
        }
        if ui.small_button("Remove").clicked() {
            pending.push(Operation::RemoveEffect {
                clip: clip.id,
                effect: effect.id,
            });
        }
    });
    if let Some(reason) = color_node_inactive_reason(effect) {
        ui.colored_label(
            color::TEXT_MUTED,
            format!("Inactive for this frame: {}", reason.as_str()),
        );
    }
    color_node_clipping_line(ui, clip, effect, looks);
}

/// The CC6 §8.3 clipping-contribution line, in the same muted slot the
/// inactive reason occupies.
///
/// Absent when there is no report, when the node is not in it, or when both
/// deltas are `<= 0`. It never computes anything: it reads the last
/// measurement the Colour QC window took, and names the frame it was taken at.
fn color_node_clipping_line(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    looks: &LookInspectorContext<'_>,
) {
    if let Some(line) = looks.qc_clipping.line_for(clip.id, effect.id) {
        ui.add(egui::Label::new(egui::RichText::new(line).color(color::TEXT_MUTED)).wrap())
            .on_hover_text(
                "Measured at working_linear_post_composite by removing this node from a scratch \
             clone and re-measuring (CC6 §3.7). Evidence from the last Colour QC measurement, \
             not a live reading.",
            );
    }
}

/// The stored `bypass` token of a colour node.
fn bypass_token(effect: &Effect) -> i64 {
    effect
        .parameters
        .get(COLOR_NODE_BYPASS_PARAMETER)
        .and_then(|value| match value {
            ParamValue::Integer(value) => Some(*value),
            ParamValue::Boolean(_) | ParamValue::Text(_) => None,
        })
        .unwrap_or(0)
}

/// The keyframe indicator rows of a colour-node card (CC3 §7).
///
/// A keyframed control is badged, is clearable in one click, and carries the
/// note that direct editing writes the static value rather than a keyframe.
fn color_node_keyframe_rows(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    names: &[&'static str],
    pending: &mut InspectorEdits,
) {
    let keyframed: Vec<&&str> = names
        .iter()
        .filter(|name| parameter_is_keyframed(effect, name))
        .collect();
    if keyframed.is_empty() {
        return;
    }
    ui.colored_label(color::STATUS_WARNING, KEYFRAME_ROWS_NOTE);
    for name in keyframed {
        keyframed_parameter_row(ui, clip, effect, name, pending);
    }
}

const KEYFRAME_ROWS_NOTE: &str =
    "Automation drives these controls. Editing here writes the static value, not a keyframe.";

/// AU4 §5.5 rule 118: the `ENVELOPE` block's caps label.
pub(crate) const ENVELOPE_SECTION_LABEL: &str = "ENVELOPE";
/// AU4 §5.5 rule 119: the `KEYFRAMED`-style note beside the clip-gain slider.
pub(crate) const ENVELOPE_KEYFRAMED_NOTE: &str =
    "the slider shows the parked value; the list below owns the ride";
/// AU4 §5.5 rule 118: what the block says with no curve on the clip.
pub(crate) const ENVELOPE_EMPTY_NOTE: &str = "No gain envelope on this clip yet.";
/// AU4 §5.5 rule 118: the button that seeds or extends the envelope.
pub(crate) const ENVELOPE_ADD_KEY: &str = "+ Key at playhead";
/// AU4 §5.5 rule 118: the button that sends `SetClipGainEnvelope`'s `None`.
pub(crate) const ENVELOPE_CLEAR: &str = "Clear";
/// The clip gain range every envelope key is clamped to before it is written.
const ENVELOPE_VALUE_MIN: i64 = -600;
/// The clip gain range every envelope key is clamped to before it is written.
const ENVELOPE_VALUE_MAX: i64 = 120;

/// AU4 §5.5 rules 118-120: the clip envelope's keyframe list.
///
/// The precise, typeable surface DESIGN.md points the timeline's rubber band
/// at: the same [`keyframe_row`] the mixer chain pane's `AUTOMATION` section
/// uses, in tenth-dB, with `+ Key at playhead` and a `Clear` that sends
/// `SetClipGainEnvelope { curve: None }`.
///
/// `playhead_local` is the playhead in **clip-local** frames, which is the
/// frame a clip envelope key is stored at.
#[allow(clippy::too_many_arguments)]
fn envelope_block(
    ui: &mut egui::Ui,
    clip: ClipId,
    curve: Option<&AutomationCurve>,
    duration: i64,
    playhead_local: i64,
    parked_gain_tenth_db: i32,
    pending: &mut InspectorEdits,
) {
    let last = duration.saturating_sub(1).max(0);
    let range = ENVELOPE_VALUE_MIN..=ENVELOPE_VALUE_MAX;
    let mut next: Option<CurveWrite> = None;
    let mut live = false;
    ui.add_space(space::ONE);
    ui.label(theme::caps_label(ENVELOPE_SECTION_LABEL, color::TEXT_MUTED));
    match curve {
        None => {
            ui.colored_label(color::TEXT_MUTED, ENVELOPE_EMPTY_NOTE);
        }
        Some(curve) => {
            for index in 0..curve.keyframes.len() {
                let mut action = keyframe_row(ui, "envelope", curve, index, 0, false);
                if action.gesture_started {
                    pending.begin_gesture();
                }
                if let Some(edited) = action.edited.as_mut() {
                    edited.at = TimeCode(edited.at.0.clamp(0, last));
                }
                if let Some(applied) =
                    apply_keyframe_row_action(curve, index, &action, range.clone(), 0)
                {
                    live = action.live && !action.removed;
                    next = Some(applied);
                }
            }
        }
    }
    ui.horizontal(|ui| {
        let at = TimeCode(playhead_local.clamp(0, last));
        let add = ui
            .small_button(ENVELOPE_ADD_KEY)
            .on_hover_text("Add a key at the playhead, holding the gain it has there.");
        crate::mixer_ui::record_strip_rect("envelope_add_key", add.rect);
        if add.clicked() {
            let value = curve
                .and_then(|curve| curve.value_at(at))
                .unwrap_or_else(|| i64::from(parked_gain_tenth_db));
            next = Some(CurveWrite::Set(upsert_keyframe(
                curve,
                at,
                value.clamp(*range.start(), *range.end()),
            )));
            live = false;
        }
        let clear = ui
            .add_enabled(curve.is_some(), egui::Button::new(ENVELOPE_CLEAR).small())
            .on_hover_text("Remove this clip's gain envelope.");
        crate::mixer_ui::record_strip_rect("envelope_clear", clear.rect);
        if clear.clicked() {
            next = Some(CurveWrite::Clear);
            live = false;
        }
    });
    if let Some(applied) = next {
        let next_curve = applied.into_curve();
        let unchanged = next_curve.as_ref() == curve;
        let operation = Operation::SetClipGainEnvelope {
            clip,
            curve: next_curve,
        };
        if live {
            pending.push_live_value(operation, envelope_coalesce_key(clip), unchanged);
        } else {
            pending.push_value(operation, unchanged);
        }
    }
}

/// AU4 §5.4 rule 114: what one keyframe row asks its caller to do.
///
/// A pure action, not an operation: this row is shared by the inspector's
/// clip `ENVELOPE` block, which writes `SetClipGainEnvelope`, and the mixer
/// chain pane's `AUTOMATION` section, which folds an `AudioBus`/`AudioMaster`
/// fader through `MixerChainEdits` and has no `ClipId` to name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct KeyframeRowAction {
    /// The key this row now asks for, when the row changed it.
    pub(crate) edited: Option<Keyframe>,
    /// The row's remove button was pressed.
    pub(crate) removed: bool,
    /// The edit is a live drag frame, so the caller coalesces it (rule 120).
    pub(crate) live: bool,
    /// A drag began on this row this frame.
    pub(crate) gesture_started: bool,
}

/// Every interpolation a keyframe row offers, in the order it offers them.
pub(crate) const KEYFRAME_INTERPOLATIONS: [KeyframeInterpolation; 5] = [
    KeyframeInterpolation::Hold,
    KeyframeInterpolation::Linear,
    KeyframeInterpolation::EaseIn,
    KeyframeInterpolation::EaseOut,
    KeyframeInterpolation::EaseInOut,
];

/// The label one interpolation wears in a keyframe row.
pub(crate) const fn interpolation_label(interpolation: KeyframeInterpolation) -> &'static str {
    match interpolation {
        KeyframeInterpolation::Hold => "Hold",
        KeyframeInterpolation::Linear => "Linear",
        KeyframeInterpolation::EaseIn => "Ease in",
        KeyframeInterpolation::EaseOut => "Ease out",
        KeyframeInterpolation::EaseInOut => "Ease in-out",
        KeyframeInterpolation::Bezier { .. } => "Bézier",
    }
}

/// Return a selection only when the user changes the easing. A colour row
/// can combine keys whose easing differs.
fn interpolation_choice(
    ui: &mut egui::Ui,
    current: Option<KeyframeInterpolation>,
) -> Option<KeyframeInterpolation> {
    let mut chosen = current;
    let combo = egui::ComboBox::from_id_salt("interpolation")
        .selected_text(current.map_or("Mixed", interpolation_label))
        .width(76.0)
        .show_ui(ui, |ui| {
            for option in KEYFRAME_INTERPOLATIONS {
                let label = interpolation_label(option);
                let choice = ui.selectable_value(&mut chosen, Some(option), label);
                crate::mixer_ui::record_strip_rect(label, choice.rect);
            }
        });
    crate::mixer_ui::record_strip_rect("keyframe_row_easing", combo.response.rect);
    chosen.filter(|_| chosen != current)
}

/// N5 K4: the frame of the key a lane diamond click chose on this clip.
fn focused_key_frame(ui: &egui::Ui, clip: ClipId) -> Option<TimeCode> {
    ui.data(|data| {
        data.get_temp::<(ClipId, TimeCode)>(egui::Id::new(
            crate::timeline_ui::KEYFRAME_FOCUS_MEMORY_ID,
        ))
    })
    .filter(|(focused_clip, _)| *focused_clip == clip)
    .map(|(_, frame)| frame)
}

fn show_focused_key(ui: &egui::Ui, row: egui::Rect) {
    ui.scroll_to_rect(row, None);
    (ui.painter()).rect_filled(row.expand(2.0), theme::radius::SM, color::ACCENT_WASH);
}

/// AU4 §5.4 rule 114: one editable keyframe — `{frame} {value}
/// {interpolation}` and a remove button.
///
/// `key` is the owner's own name, used for the row's widget ids so two lists
/// on one frame cannot collide. Nothing here pushes an operation: the caller
/// turns the returned action into its own.
///
/// MO1 R22 generalises the row for keep-outside owners: `min_frame` is the
/// lowest frame the row offers (0 for audio owners, `-MAX_KEY_FRAME_OFFSET`
/// for motion owners whose trimmed-out keys sit below zero), and the stored
/// tangents ride the edit untouched — the row offers no tangent control, so
/// it must not zero them either. N5 K4: `focused` scrolls the row into view
/// and paints the selection wash behind it.
pub(crate) fn keyframe_row(
    ui: &mut egui::Ui,
    key: &str,
    curve: &AutomationCurve,
    index: usize,
    min_frame: i64,
    focused: bool,
) -> KeyframeRowAction {
    parameter_keyframe_row(ui, key, curve, index, min_frame, focused, None)
}

fn parameter_keyframe_row(
    ui: &mut egui::Ui,
    key: &str,
    curve: &AutomationCurve,
    index: usize,
    min_frame: i64,
    focused: bool,
    parameter: Option<(&str, &str)>,
) -> KeyframeRowAction {
    let can_ease = parameter.is_none_or(|(effect, name)| !is_hold_only_parameter(effect, name));
    let mut action = KeyframeRowAction::default();
    let Some(stored) = curve.keyframes.get(index) else {
        return action;
    };
    let mut at = stored.at.0;
    let mut value = stored.value;
    let mut interpolation = stored.interpolation;
    let mut changed = false;
    let outer = ui.push_id((key, index), |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = size::ICON_SM;
            ui.spacing_mut().item_spacing.x = space::HALF;
            ui.spacing_mut().button_padding = egui::vec2(space::HALF, 0.0);
            let frame = ui.add(crate::inspector_ui::intent_drag_value(&mut at, |field| {
                field
                    .range(min_frame..=i64::from(u32::MAX))
                    .suffix(" f")
                    .update_while_editing(false)
            }));
            let level = ui.add(crate::inspector_ui::intent_drag_value(
                &mut value,
                |field| {
                    let field = field
                        .range(i64::from(i32::MIN)..=i64::from(i32::MAX))
                        .update_while_editing(false);
                    match parameter {
                        Some((effect, name)) if generated_section::uses_display_units(effect) => {
                            generated_section::display_units(field, name)
                        }
                        _ => field,
                    }
                },
            ));
            crate::mixer_ui::record_strip_rect("keyframe_row_value", level.rect);
            if !can_ease {
                ui.label(interpolation_label(interpolation));
            } else if let Some(easing) = interpolation_choice(ui, Some(interpolation)) {
                interpolation = easing;
                changed = true;
            }
            let remove = ui.small_button("×").on_hover_text("Remove this key.");
            crate::mixer_ui::record_strip_rect("keyframe_row_remove", remove.rect);
            action.removed = remove.clicked();
            if frame.drag_started() || level.drag_started() {
                action.gesture_started = true;
            }
            action.live = is_live_drag(&frame) || is_live_drag(&level);
            changed |= relative_value_changed(&frame) || relative_value_changed(&level);
        });
    });
    if focused {
        show_focused_key(ui, outer.response.rect);
    }
    if changed {
        let edited = Keyframe {
            // N5 K1: clamp to the row's own floor, not 0 — a value edit on
            // a kept-outside key must not move it.
            at: TimeCode(at.max(min_frame)),
            value,
            interpolation,
            tangent_in: stored.tangent_in,
            tangent_out: stored.tangent_out,
        };
        action.edited = Some(edited);
    }
    action
}

/// AU4 §5.4 rule 114: what a folded [`KeyframeRowAction`] asks its owner to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CurveWrite {
    /// Replace the owner's curve with this one.
    Set(AutomationCurve),
    /// Clear it. An empty `AutomationCurve` fails `validate`, so removing the
    /// last key is a clear and not an empty list.
    Clear,
}

impl CurveWrite {
    /// The `Option<AutomationCurve>` the owning operation carries.
    #[must_use]
    pub(crate) fn into_curve(self) -> Option<AutomationCurve> {
        match self {
            Self::Set(curve) => Some(curve),
            Self::Clear => None,
        }
    }
}

fn bounded_key_frame(
    curve: &AutomationCurve,
    index: usize,
    requested: TimeCode,
    min_frame: i64,
) -> TimeCode {
    let low = index
        .checked_sub(1)
        .and_then(|previous| curve.keyframes.get(previous))
        .map_or(min_frame, |key| key.at.0.saturating_add(1));
    let high = curve
        .keyframes
        .get(index + 1)
        .map_or(i64::MAX, |key| key.at.0.saturating_sub(1));
    let at = if low > high {
        low
    } else {
        requested.0.clamp(low, high)
    };
    TimeCode(at.max(min_frame))
}

/// AU4 §5.4 rule 114 and §5.5: fold one [`KeyframeRowAction`] into the whole
/// curve its row belongs to. Pure; provable without a window.
///
/// `None` when the row asks for nothing at all.
///
/// MO1 R22 generalises the floor: `min_frame` is 0 for audio owners and
/// `-MAX_KEY_FRAME_OFFSET` for keep-outside motion owners, so editing a key
/// on a trimmed clip cannot destroy the kept-outside keys below zero. The
/// stored tangents ride the edit untouched for the same reason the row keeps
/// them: no control here edits them.
pub(crate) fn apply_keyframe_row_action(
    curve: &AutomationCurve,
    index: usize,
    action: &KeyframeRowAction,
    range: std::ops::RangeInclusive<i64>,
    min_frame: i64,
) -> Option<CurveWrite> {
    if action.removed {
        if curve.keyframes.len() <= 1 {
            return Some(CurveWrite::Clear);
        }
        if index >= curve.keyframes.len() {
            return None;
        }
        let mut keyframes = curve.keyframes.clone();
        keyframes.remove(index);
        return Some(CurveWrite::Set(AutomationCurve {
            motion: curve.motion.clone(),
            keyframes,
        }));
    }
    let edited = action.edited?;
    if index >= curve.keyframes.len() {
        return None;
    }
    let stored = &curve.keyframes[index];
    let mut keyframes = curve.keyframes.clone();
    keyframes[index] = Keyframe {
        at: bounded_key_frame(curve, index, edited.at, min_frame),
        value: edited.value.clamp(*range.start(), *range.end()),
        interpolation: edited.interpolation,
        tangent_in: stored.tangent_in,
        tangent_out: stored.tangent_out,
    };
    Some(CurveWrite::Set(AutomationCurve {
        motion: curve.motion.clone(),
        keyframes,
    }))
}

/// AU4 §5.4 rule 114 and §5.5: add or replace the key at one frame, keeping
/// the list sorted. Pure; this is what `+ Key at playhead` writes.
pub(crate) fn upsert_keyframe(
    curve: Option<&AutomationCurve>,
    at: TimeCode,
    value: i64,
) -> AutomationCurve {
    let mut keyframes = curve
        .map(|curve| curve.keyframes.clone())
        .unwrap_or_default();
    let index = keyframes.partition_point(|key| key.at.0 < at.0);
    match keyframes.get_mut(index) {
        Some(existing) if existing.at == at => existing.value = value,
        _ => keyframes.insert(
            index,
            Keyframe {
                at,
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        ),
    }
    AutomationCurve {
        motion: curve.and_then(|c| c.motion.clone()),
        keyframes,
    }
}

/// MO1 R22: the motion effects, in card order. The opacity band (R24) reads
/// the same table, so cards and band cannot disagree on what "motion" means.
/// (The R23 key lane unions *all* effect owners, motion or colour, so it
/// deliberately does not consult this table.)
pub(crate) use kinewright_core::MOTION_EFFECT_NAMES;

/// MO1 R22: whether one effect is edited on a MOTION card rather than in the
/// generic `Effects` section.
pub(crate) fn is_motion_effect(name: &str) -> bool {
    MOTION_EFFECT_NAMES.contains(&name)
}

/// MO1 R25: every §4 motion operation names its GUI sender(s) — the
/// op↔GUI parity checklist.
/// MO1 R25: the §4 motion operations, defined once — the rebuilt parity test
/// enumerates this list against the agent's operation registry.
#[cfg(test)]
pub(crate) const MOTION_OPERATIONS: [&str; 13] = [
    "UpsertEffectKeyframe",
    "RemoveEffectKeyframe",
    "SetEffectEnabled",
    "SetClipEnabled",
    "SetClipEnabledCurve",
    "CopyClipAttributes",
    "SetEffectKeyframes",
    "ClearEffectKeyframes",
    "SetEffectParam",
    "AddEffect",
    "RemoveEffect",
    "SetTitleRevealCurve",
    "SetTitleAnimation",
];

pub(crate) fn motion_gui_senders(operation: &str) -> Option<&'static [&'static str]> {
    match operation {
        "UpsertEffectKeyframe" => Some(&["keyframe editor ('+ Key', auto-key edits)"]),
        "RemoveEffectKeyframe" => Some(&[
            "keyframe editor (per-key delete)",
            "timeline key lane (hover + Delete)",
        ]),
        "SetEffectEnabled" => Some(&["effect card toggle"]),
        "SetClipEnabled" => Some(&["clip header toggle"]),
        "SetClipEnabledCurve" => Some(&["clip header (toggle auto-key, '+ Key at playhead')"]),
        "RemoveEffect" => Some(&["effect card 'Remove' button"]),
        "CopyClipAttributes" => Some(&["clip context menu (copy/paste)"]),
        "SetEffectKeyframes" => Some(&[
            "keyframe editor (row edits)",
            "opacity rubber band",
            "plan 'Apply' confirmation",
        ]),
        "ClearEffectKeyframes" => Some(&[
            "keyframe editor ('Clear' buttons)",
            "plan 'Apply' confirmation",
        ]),
        "SetEffectParam" => Some(&["effect editor (static edits)", "plan 'Apply' confirmation"]),
        "AddEffect" => Some(&["MOTION '+ effect' buttons", "plan 'Apply' confirmation"]),
        "SetTitleRevealCurve" => Some(&[
            "title inspector (word rows, '+ Key at playhead')",
            "timeline key lane (hover + Delete)",
            "plan 'Apply' confirmation",
        ]),
        "SetTitleAnimation" => Some(&[
            "title inspector (In, Out and Letter spacing)",
            "timeline key lane (hover + Delete)",
        ]),
        "plan_motion" => Some(&["plan 'Apply' confirmation"]),
        _ => None,
    }
}

/// MO1 R22: the `MOTION` section's caps label.
pub(crate) const MOTION_SECTION_LABEL: &str = "MOTION";
/// MO1 R22: the button that upserts one key at the playhead on a motion row.
pub(crate) const MOTION_ADD_KEY: &str = "+ Key at playhead";
/// MO1 R22: the button that clears one motion row's whole curve.
pub(crate) const MOTION_CLEAR: &str = "Clear";
/// MO1 R22: what a card says with no motion effect on the clip yet.
pub(crate) const MOTION_EMPTY_NOTE: &str = "No motion effects on this clip yet.";
/// MO1 R22: the parked-value note beside a keyframed motion control, mirroring
/// the `ENVELOPE` block's.
pub(crate) const MOTION_KEYFRAMED_NOTE: &str =
    "the control shows the value at the playhead; the list below owns the move";

/// MO1 R22: stable coalesce key for one live motion drag, so the whole drag
/// lands in a single undo entry and two controls never merge.
fn motion_coalesce_key(clip: ClipId, effect: EffectId, name: &str) -> String {
    format!("motion:{}:{}:{name}", clip.0, effect.0)
}

/// MO1 R22: whether one motion parameter gets a slider (narrow integer
/// ranges) or a numeric drag (the wide transform/rotation/anchor/fine rows).
/// Pure; the span rule keeps the choice off the parameter names.
fn motion_param_is_slider(min: i64, max: i64) -> bool {
    max.saturating_sub(min) <= 500
}

/// MO1 R22: the key `+ Key at playhead` writes — the value the owner has at
/// the playhead, or `fallback` with none, clamped to the owner's range. An
/// existing key at the frame keeps its interpolation; a fresh key rides
/// `Linear`, the `upsert_keyframe` precedent. Pure.
fn motion_plus_key(
    curve: Option<&AutomationCurve>,
    at: TimeCode,
    fallback: i64,
    range: std::ops::RangeInclusive<i64>,
) -> Keyframe {
    let stored = curve.and_then(|curve| curve.keyframes.iter().find(|key| key.at == at));
    let value = curve
        .and_then(|curve| curve.value_at(at))
        .unwrap_or(fallback)
        .clamp(*range.start(), *range.end());
    Keyframe {
        at,
        value,
        interpolation: stored.map_or(KeyframeInterpolation::Linear, |key| key.interpolation),
        // N5 K4: replacing the key already at the playhead keeps its tangents.
        tangent_in: stored.map_or(0, |key| key.tangent_in),
        tangent_out: stored.map_or(0, |key| key.tangent_out),
    }
}

/// MO1 R22: what one motion control edit writes. A param carrying a curve
/// auto-keys — the edit upserts a key at the playhead with the value the
/// person chose, keeping an existing key's interpolation there — instead of
/// writing a shadowed static (Premiere behaviour); a curve-free param writes
/// its static. Pure.
pub(crate) fn motion_static_operation(
    clip: ClipId,
    effect: EffectId,
    name: &str,
    value: i64,
    curve: Option<&AutomationCurve>,
    at: TimeCode,
    range: std::ops::RangeInclusive<i64>,
) -> Operation {
    match curve {
        Some(curve) => {
            let stored = curve.keyframes.iter().find(|key| key.at == at);
            Operation::UpsertEffectKeyframe {
                clip,
                effect,
                name: name.to_owned(),
                key: Keyframe {
                    at,
                    value: value.clamp(*range.start(), *range.end()),
                    interpolation: stored
                        .map_or(KeyframeInterpolation::Linear, |key| key.interpolation),
                    // N5 K4: auto-keying onto an existing key keeps its tangents.
                    tangent_in: stored.map_or(0, |key| key.tangent_in),
                    tangent_out: stored.map_or(0, |key| key.tangent_out),
                },
            }
        }
        None => effect_param_operation(clip, effect, name, value),
    }
}

/// N5 K4: keying is allowed only with the playhead over the clip —
/// auto-key and "+ Key" are disabled outside it (Premiere behaviour). Pure.
fn frame_in_clip(at: TimeCode, clip_duration: TimeCode) -> bool {
    at.0 >= 0 && at.0 < clip_duration.0
}

/// MO1 R22: the neighbour key frames around the playhead over one card's
/// keyed frames. Pure; the nav buttons clamp the winners into the project.
/// N5 K4: winners stay inside the clip (`0..clip_end`) — kept-outside keys
/// are preserved, not navigated to.
fn motion_neighbor_frames(
    frames: &[i64],
    current: i64,
    clip_end: i64,
) -> (Option<i64>, Option<i64>) {
    let mut previous = None;
    let mut next = None;
    for frame in frames {
        if *frame < 0 || *frame >= clip_end {
            continue;
        }
        if *frame < current {
            previous = Some(previous.map_or(*frame, |best: i64| best.max(*frame)));
        } else if *frame > current {
            next = Some(next.map_or(*frame, |best: i64| best.min(*frame)));
        }
    }
    (previous, next)
}

/// MO1 R22: every distinct key frame on one card — its params' curves plus
/// the `enabled` sibling — in ascending order. Pure.
fn motion_card_frames(effect: &Effect) -> Vec<i64> {
    let mut frames: Vec<i64> = effect
        .keyframes
        .values()
        .flat_map(|curve| curve.keyframes.iter().map(|key| key.at.0))
        .chain(
            effect
                .enabled_curve
                .iter()
                .flat_map(|curve| curve.keyframes.iter().map(|key| key.at.0)),
        )
        .collect();
    frames.sort_unstable();
    frames.dedup();
    frames
}

/// MO1 R22: the operations one clip-enable toggle writes — the clip plus its
/// linked partner, so a linked A/V pair toggles as one (R17). Pure.
/// N5.1 L2: what an enable toggle displays — the value at the playhead when
/// the sibling is keyed, else the parked flag. Pure; provable without a window.
fn enabled_toggle_displayed(enabled: bool, curve: Option<&AutomationCurve>, at: TimeCode) -> bool {
    curve
        .and_then(|curve| curve.value_at(at))
        .map_or(enabled, |value| value != 0)
}

/// N5 K5: R16 for the enable sibling — a last-key remove (a Clear carrying the
/// removed value) appends the parked-static write, so the value survives. The
/// `Clear` button sends no removed value and keeps the parked static (Core
/// `clear_effect_keyframes` parity). One frame, so still one undo entry.
/// Pure; provable without a window.
fn clip_enable_removed_static_operations(
    clip: ClipId,
    cleared: bool,
    last_removed_value: Option<i64>,
) -> Vec<Operation> {
    if cleared && let Some(value) = last_removed_value {
        vec![Operation::SetClipEnabled {
            clip,
            enabled: value != 0,
        }]
    } else {
        Vec::new()
    }
}

/// N5 K5: the enable-header toggle. A keyed member auto-keys — a key at the
/// playhead clamped into that member's span — instead of writing the parked
/// static the curve shadows; an unkeyed member keeps the linked static write.
/// Pure; provable without a window.
fn clip_enable_toggle_operations(
    document: &kinewright_core::Document,
    clip: ClipId,
    enabled: bool,
    at: TimeCode,
) -> Vec<Operation> {
    let value = i64::from(enabled);
    linked_members(document, clip)
        .iter()
        .map(|(_, member)| {
            let Some(curve) = member.enabled_curve.as_deref() else {
                return Operation::SetClipEnabled {
                    clip: member.id,
                    enabled,
                };
            };
            let duration = document.clip_duration(member).map_or(0, |span| span.0);
            let clamped = TimeCode(at.0.clamp(0, duration.max(1) - 1));
            Operation::SetClipEnabledCurve {
                clip: member.id,
                curve: Some(upsert_keyframe(Some(curve), clamped, value)),
            }
        })
        .collect()
}

fn motion_timing_control(ui: &mut egui::Ui, curve: &AutomationCurve) -> Option<CurveWrite> {
    let protected = curve.motion.as_ref()?.protected();
    ui.horizontal_wrapped(|ui| {
        ui.small(format!(
            "Auto-fit  ·  In {}f  ·  Out {}f",
            protected.intro, protected.outro
        ));
        let detach = ui
            .small_button("Detach")
            .on_hover_text("Keep the current keys and stop fitting this channel to later trims.");
        crate::mixer_ui::record_strip_rect("motion_detach", detach.rect);
        detach.clicked().then(|| {
            CurveWrite::Set(AutomationCurve {
                keyframes: curve.keyframes.clone(),
                motion: None,
            })
        })
    })
    .inner
}

fn hidden_motion_channel(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    name: &str,
    curve: &AutomationCurve,
    pending: &mut InspectorEdits,
) {
    if curve.motion.is_none() {
        return;
    }
    ui.separator();
    let label = mask_card::label(name);
    ui.monospace(format!("{} #{} · {label}", effect.name, effect.id));
    if let Some(CurveWrite::Set(curve)) = motion_timing_control(ui, curve) {
        pending.push(Operation::SetEffectKeyframes {
            clip,
            effect: effect.id,
            name: name.into(),
            curve,
        });
    }
}

/// A new key as this parameter takes it: a switch only holds.
fn legal_key(effect: &str, name: &str, mut key: Keyframe) -> Keyframe {
    if is_hold_only_parameter(effect, name) {
        key.interpolation = KeyframeInterpolation::Hold;
    }
    key
}

/// MO1 R22: one motion parameter's keyframe list with `+ Key at playhead` and
/// `Clear`. Row edits fold whole-curve through `SetEffectKeyframes`; the
/// row's remove button sends `RemoveEffectKeyframe` so a last-key delete
/// performs R16's last-key-to-static instead of a value-losing clear.
#[allow(clippy::too_many_arguments)]
fn motion_curve_list(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    name: &str,
    curve: Option<&AutomationCurve>,
    range: std::ops::RangeInclusive<i64>,
    at: TimeCode,
    clip_duration: TimeCode,
    fallback: i64,
    pending: &mut InspectorEdits,
) {
    let row_key = format!("motion:{}:{}:{name}", clip.0, effect.id.0);
    let graph =
        motion_graph::Graph::new(clip, effect, name, curve, range.clone(), at, clip_duration);
    let mut next: Option<CurveWrite> = None;
    let mut removed_at: Option<TimeCode> = None;
    let mut live = false;
    // N5 K4: a lane diamond click focuses its key's row here.
    let focus = focused_key_frame(ui, clip);
    if let Some(curve) = curve {
        next = motion_timing_control(ui, curve);
        for index in 0..curve.keyframes.len() {
            let focused = focus.is_some_and(|frame| {
                curve
                    .keyframes
                    .get(index)
                    .is_some_and(|key| key.at == frame)
            });
            let action = parameter_keyframe_row(
                ui,
                &row_key,
                curve,
                index,
                -MAX_KEY_FRAME_OFFSET,
                focused,
                Some((&effect.name, name)),
            );
            if action.gesture_started {
                pending.begin_gesture();
            }
            if action.removed {
                removed_at = curve.keyframes.get(index).map(|key| key.at);
            } else if let Some(applied) = apply_keyframe_row_action(
                curve,
                index,
                &action,
                range.clone(),
                -MAX_KEY_FRAME_OFFSET,
            ) {
                live = action.live;
                next = Some(applied);
            }
        }
    }
    ui.horizontal(|ui| {
        // N5 K4: "+ Key" is disabled with the playhead outside the clip.
        let keyable = frame_in_clip(at, clip_duration);
        let add = ui
            .add_enabled(keyable, egui::Button::new(MOTION_ADD_KEY).small())
            .on_hover_text("Add a key at the playhead, holding the value it has there.");
        crate::mixer_ui::record_strip_rect("motion_add_key", add.rect);
        if add.clicked() {
            let key = motion_plus_key(curve, at, fallback, range.clone());
            pending.push(Operation::UpsertEffectKeyframe {
                clip,
                effect: effect.id,
                name: name.to_owned(),
                key: legal_key(&effect.name, name, key),
            });
        }
        let clear = ui
            .add_enabled(curve.is_some(), egui::Button::new(MOTION_CLEAR).small())
            .on_hover_text("Remove this parameter's whole curve.");
        crate::mixer_ui::record_strip_rect("motion_clear", clear.rect);
        if clear.clicked() {
            pending.push(Operation::ClearEffectKeyframes {
                clip,
                effect: effect.id,
                name: name.to_owned(),
            });
        }
        graph.toggle(ui);
    });
    graph.show(ui, pending);
    if let Some(at) = removed_at {
        pending.push(Operation::RemoveEffectKeyframe {
            clip,
            effect: effect.id,
            name: name.to_owned(),
            at,
        });
    } else if let Some(applied) = next {
        let mut next_curve = applied.into_curve().expect("a row edit is never a clear");
        if let Some(displayed) = curve {
            next_curve.reanchor_moved_keys(displayed, clip_duration);
        }
        let unchanged = Some(&next_curve) == curve;
        let operation = Operation::SetEffectKeyframes {
            clip,
            effect: effect.id,
            name: name.to_owned(),
            curve: next_curve,
        };
        if live {
            pending.push_live_value(
                operation,
                motion_coalesce_key(clip, effect.id, name),
                unchanged,
            );
        } else {
            pending.push_value(operation, unchanged);
        }
    }
}

fn motion_value_control(
    ui: &mut egui::Ui,
    value: &mut i64,
    parameter: &kinewright_core::EffectParameterDescriptor,
    editable: bool,
) -> egui::Response {
    if motion_param_is_slider(parameter.min, parameter.max) {
        ui.add_enabled(
            editable,
            intent_slider(value, parameter.min..=parameter.max, |slider| {
                slider.text(mask_card::label(parameter.name)).integer()
            }),
        )
    } else {
        let mut response = ui.add_enabled(
            editable,
            crate::inspector_ui::intent_drag_value(value, |field| {
                field
                    .range(parameter.min..=parameter.max)
                    .prefix(format!("{}: ", mask_card::label(parameter.name)))
            }),
        );
        if relative_value_changed(&response) {
            response.mark_changed();
        }
        response
    }
}

/// MO1 R22: one motion parameter row — the static control with auto-keying,
/// the `KEYFRAMED` badge, per-parameter Reset, and the keyframe list.
///
/// Editing a keyframed param upserts a key at the playhead instead of writing
/// a shadowed static (Premiere behaviour); static writes happen only when the
/// param carries no curve.
#[allow(clippy::too_many_arguments)]
fn motion_param_row(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    parameter: &kinewright_core::EffectParameterDescriptor,
    at: TimeCode,
    clip_duration: TimeCode,
    keep_fit: bool,
    pending: &mut InspectorEdits,
) {
    let name = parameter.name;
    let curve = effect.keyframes.get(name);
    let parked = effect
        .parameters
        .get(name)
        .and_then(|value| match value {
            ParamValue::Integer(value) => Some(*value),
            ParamValue::Boolean(_) | ParamValue::Text(_) => None,
        })
        .unwrap_or(parameter.neutral);
    // N5 K4: a keyed control shows the value at the playhead, not the parked
    // static — nudging shows and writes the same number.
    let mut value = curve
        .and_then(|curve| curve.value_at(at))
        .unwrap_or(parked)
        .clamp(parameter.min, parameter.max);
    ui.horizontal(|ui| {
        ui.monospace(egui::RichText::new(mask_card::label(name)).size(type_size::CAPTION));
        if curve.is_some() {
            ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
            ui.colored_label(color::TEXT_MUTED, MOTION_KEYFRAMED_NOTE);
        }
    });
    // N5 K4: auto-key is disabled with the playhead outside the clip.
    // N5.1 L1: a static (curve-free) param is not keying, so it stays
    // editable outside the clip — only keyed controls disarm.
    let keyable = frame_in_clip(at, clip_duration);
    let editable = keyable || curve.is_none();
    let response = motion_value_control(ui, &mut value, parameter, editable);
    if response.drag_started() {
        pending.begin_gesture();
    }
    ui.horizontal(|ui| {
        // N5.1 L5: a fitted still's fit triple keeps its baked scale — its
        // per-param Reset disarms instead of neutralizing.
        let fit_kept = keep_fit && STILL_FIT_PARAMETERS.contains(&parameter.name);
        let reset = ui
            .add_enabled(!fit_kept, egui::Button::new("Reset").small())
            .on_hover_text(if fit_kept {
                "Kept: the still's baked fit. Reset effect keeps it too."
            } else {
                "Restore the static to neutral; keys are kept."
            });
        crate::mixer_ui::record_strip_rect("motion_reset_param", reset.rect);
        if !fit_kept && reset.clicked() {
            pending.push(effect_param_operation(
                clip,
                effect.id,
                name,
                parameter.neutral,
            ));
        }
    });
    // N5 K4: the `editable` guard is load-bearing, not belt-and-suspenders —
    // a disabled egui 0.35 slider still reports `changed()` under a drag, so
    // `add_enabled` alone greys the control without disarming it.
    if editable && response.changed() {
        // Auto-key writes the dragged value: the control shows the value at
        // the playhead, so the first drag pixel starts where the curve is.
        let operation = motion_static_operation(
            clip,
            effect.id,
            name,
            value,
            curve,
            at,
            parameter.min..=parameter.max,
        );
        if is_live_drag(&response) {
            let unchanged = effect_value_matches(effect, &operation, at);
            pending.push_live_value(
                operation,
                motion_coalesce_key(clip, effect.id, name),
                unchanged,
            );
        } else {
            let unchanged = effect_value_matches(effect, &operation, at);
            pending.push_value(operation, unchanged);
        }
    }
    motion_curve_list(
        ui,
        clip,
        effect,
        name,
        curve,
        parameter.min..=parameter.max,
        at,
        clip_duration,
        value,
        pending,
    );
}

/// MO1 R22: one card's `enabled` row — the toggle with auto-keying plus the
/// `enabled` sibling's keyframe list.
fn motion_enabled_row(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    at: TimeCode,
    clip_duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    ui.horizontal(|ui| {
        // N5.1 L2: a keyed toggle shows the value at the playhead, not the
        // parked flag — clicking writes the opposite of what is shown.
        let mut enabled =
            enabled_toggle_displayed(effect.enabled, effect.enabled_curve.as_ref(), at);
        let model_control = match effect.name.as_str() {
            kinewright_core::MODEL_FLOOR_EFFECT => Some(kinewright_core::MODEL_FLOOR_EFFECT),
            kinewright_core::MODEL_SHUTTER_EFFECT => Some(kinewright_core::MODEL_SHUTTER_EFFECT),
            _ => None,
        };
        if model_control.is_none() {
            ui.monospace(egui::RichText::new("enabled").size(type_size::CAPTION));
        }
        // N5 K4: a keyed toggle auto-keys, so it disables outside the clip;
        // a static toggle is not keying and stays live.
        let keyable = frame_in_clip(at, clip_duration) || effect.enabled_curve.is_none();
        let label = model_control.map_or("", effect_display_name);
        let toggle = ui.add_enabled(keyable, egui::Checkbox::new(&mut enabled, label));
        crate::mixer_ui::record_strip_rect("motion_toggle", toggle.rect);
        if let Some(kind) = model_control {
            crate::mixer_ui::record_strip_rect(kind, toggle.rect);
            let remove = ui.small_button("Remove");
            crate::mixer_ui::record_strip_rect("motion_remove", remove.rect);
            if remove.clicked() {
                pending.push(Operation::RemoveEffect {
                    clip,
                    effect: effect.id,
                });
            }
        }
        if effect.enabled_curve.is_some() {
            ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
        }
        // N5 K4: same guard as the value control — a disabled checkbox must
        // not auto-key even if it reports `changed()`.
        if keyable && toggle.changed() {
            if effect.enabled_curve.is_some() {
                pending.push(motion_static_operation(
                    clip,
                    effect.id,
                    "enabled",
                    i64::from(enabled),
                    effect.enabled_curve.as_ref(),
                    at,
                    0..=1,
                ));
            } else {
                pending.push(Operation::SetEffectEnabled {
                    clip,
                    effect: effect.id,
                    enabled,
                });
            }
        }
    });
    motion_curve_list(
        ui,
        clip,
        effect,
        "enabled",
        effect.enabled_curve.as_ref(),
        0..=1,
        at,
        clip_duration,
        i64::from(effect.enabled),
        pending,
    );
}

/// The R10 baked-fit triple `still_placement_operations` writes onto a still's
/// transform. N5 K5: Reset leaves exactly these statics alone on a fitted
/// still and neutralizes everything else.
const STILL_FIT_PARAMETERS: [&str; 3] = [
    "scale_x_percent",
    "scale_y_percent",
    "scale_fine_hundredths",
];

/// N5 K5: Reset-effect operations. `keep_fit` (a Freeze over an Image asset)
/// keeps the baked-fit scale triple and neutralizes the rest; everywhere else
/// every rendered static neutralizes. Keys are always kept. Pure; provable
/// without a window.
fn motion_reset_operations(
    clip: ClipId,
    effect: EffectId,
    descriptor: &kinewright_core::EffectDescriptor,
    keep_fit: bool,
) -> Vec<Operation> {
    let mut operations = Vec::new();
    for parameter in descriptor.parameters {
        if !should_render_effect_parameter(descriptor, parameter.name) {
            continue;
        }
        if keep_fit && STILL_FIT_PARAMETERS.contains(&parameter.name) {
            continue;
        }
        operations.push(effect_param_operation(
            clip,
            effect,
            parameter.name,
            parameter.neutral,
        ));
    }
    operations.push(Operation::SetEffectEnabled {
        clip,
        effect,
        enabled: true,
    });
    operations
}

/// N5 K6 (M1): the playhead in clip-local frames — one pure definition for
/// the media/freeze/title inspectors (and the audio target's), so a dropped
/// `- timeline_start` fails in the unit test instead of drifting one surface.
pub(crate) fn clip_playhead_local(clip: &Clip, position: TimeCode) -> i64 {
    position.0 - clip.timeline_start.0
}

/// N5.1 L5: MOTION is a picture section — a clip placed on an audio TRACK
/// shows no cards and no `+ Transform` row. Track kind, not asset kind: an
/// unplaced clip keeps the section (fail-open). Pure; provable without a
/// window.
fn clip_shows_motion(document: &kinewright_core::Document, clip: &Clip) -> bool {
    clip_track_kind(document, clip.id) != Some(TrackKind::Audio)
}

/// Whether this clip carries a baked still fit — a Freeze over an Image
/// asset — whose scale triple Reset must not touch (N5 K5).
fn clip_keeps_still_fit(document: &kinewright_core::Document, clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Freeze(_))
        && document
            .asset(clip.asset)
            .is_some_and(|asset| asset.kind == MediaKind::Image)
}

/// MO1 R22: one motion effect card — the `enabled` row, one row per rendered
/// parameter, prev/next-key navigation across the card's keyed params, Reset
/// and Remove.
///
/// `playhead_local` is the playhead in clip-local frames; `project` is the
/// project duration the nav winners clamp into.
#[allow(clippy::too_many_arguments)]
fn motion_effect_card(
    ui: &mut egui::Ui,
    clip: &Clip,
    effect: &Effect,
    descriptor: &kinewright_core::EffectDescriptor,
    playhead_local: i64,
    project: TimeCode,
    clip_duration: TimeCode,
    keep_fit: bool,
    pending: &mut InspectorEdits,
) {
    let at = TimeCode(playhead_local.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET));
    ui.group(|ui| {
        let filter = ui.make_persistent_id(("animated_only", clip.id, effect.id));
        let mut keyed = !effect.keyframes.is_empty()
            && ui.data(|d| d.get_temp::<bool>(filter)).unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            ui.label(effect_display_name(&effect.name));
            let (previous, next) = motion_neighbor_frames(
                &motion_card_frames(effect),
                playhead_local,
                clip_duration.0,
            );
            let project_last = project.0.saturating_sub(1).max(0);
            for (label, winner, rect) in
                [("|◀", previous, "motion_prev"), ("▶|", next, "motion_next")]
            {
                let target = winner.map(|frame| {
                    TimeCode(
                        clip.timeline_start
                            .0
                            .saturating_add(frame)
                            .clamp(0, project_last),
                    )
                });
                let button = ui
                    .add_enabled(target.is_some(), egui::Button::new(label).small())
                    .on_hover_text("Jump the playhead to the neighbouring key on this card.");
                crate::mixer_ui::record_strip_rect(rect, button.rect);
                if button.clicked()
                    && let Some(target) = target
                {
                    pending.request_playhead(target);
                }
            }
            if !effect.keyframes.is_empty() && ui.toggle_value(&mut keyed, "Keyed only").changed() {
                ui.data_mut(|d| d.insert_temp(filter, keyed));
            }
            let reset = ui.small_button("Reset effect").on_hover_text(if keep_fit {
                "Restore every static to neutral except the still's baked fit, and enable the effect; keys are kept."
            } else {
                "Restore every static to neutral and enable the effect; keys are kept."
            });
            crate::mixer_ui::record_strip_rect("motion_reset_effect", reset.rect);
            if reset.clicked() {
                let operations = mask_card::reset(clip.id, effect).unwrap_or_else(|| {
                    motion_reset_operations(clip.id, effect.id, descriptor, keep_fit)
                });
                pending.extend(
                    (operations.into_iter())
                        .filter(|operation| !key_card::keeps(effect, operation, at)),
                );
            }
            let remove = ui.small_button("Remove");
            crate::mixer_ui::record_strip_rect("motion_remove", remove.rect);
            if remove.clicked() {
                pending.push(Operation::RemoveEffect {
                    clip: clip.id,
                    effect: effect.id,
                });
            }
        });
        if !keyed || effect.enabled_curve.is_some() {
            motion_enabled_row(ui, clip.id, effect, at, clip_duration, pending);
        }
        let card = mask_card::Card {
            clip,
            effect,
            at,
            duration: clip_duration,
            keyed_only: keyed,
        };
        if effect.name == "mask" && mask_card::show(ui, card, pending) {
            return;
        }
        let key = effect.name == "chroma_key";
        if key {
            key_card::show(ui, card, pending);
        }
        for parameter in descriptor.parameters {
            if !should_render_effect_parameter(descriptor, parameter.name)
                || key && !key_card::shows(effect, parameter.name, at)
            {
                if let Some(curve) = effect.keyframes.get(parameter.name) {
                    hidden_motion_channel(ui, clip.id, effect, parameter.name, curve, pending);
                }
                continue;
            }
            if keyed && !effect.keyframes.contains_key(parameter.name) {
                continue;
            }
            ui.separator();
            motion_param_row(
                ui, clip.id, effect, parameter, at, clip_duration, keep_fit, pending,
            );
        }
    });
}

/// MO1 R22: the `MOTION` section — one card per motion effect on the clip
/// plus the add-row for the missing ones.
fn motion_section(
    ui: &mut egui::Ui,
    clip: &Clip,
    playhead_local: i64,
    project: TimeCode,
    clip_duration: TimeCode,
    keep_fit: bool,
    pending: &mut InspectorEdits,
) {
    ui.add_space(space::TWO);
    ui.horizontal(|ui| {
        ui.label(theme::caps_label(MOTION_SECTION_LABEL, color::TEXT_MUTED));
        let plan = ui.small_button("Plan move…");
        crate::mixer_ui::record_strip_rect("motion_plan_move", plan.rect);
        if plan.clicked() {
            pending.request_motion_plan(clip.id);
        }
    });
    let mut cards = 0usize;
    for effect in &clip.effects {
        if !is_motion_effect(&effect.name) || generated_section::owns(&effect.name) {
            continue;
        }
        let Some(descriptor) = EFFECT_DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.name == effect.name)
        else {
            continue;
        };
        cards += 1;
        motion_effect_card(
            ui,
            clip,
            effect,
            descriptor,
            playhead_local,
            project,
            clip_duration,
            keep_fit,
            pending,
        );
    }
    if cards == 0 && !matches!(clip.content, ClipContent::Model(_)) {
        ui.colored_label(color::TEXT_MUTED, MOTION_EMPTY_NOTE);
    }
    ui.horizontal_wrapped(|ui| {
        for name in MOTION_EFFECT_NAMES {
            if !is_effect_insertable(name) || clip.effects.iter().any(|effect| effect.name == name)
            {
                continue;
            }
            let Some(descriptor) = EFFECT_DESCRIPTORS
                .iter()
                .find(|descriptor| descriptor.name == name)
            else {
                continue;
            };
            let add = ui.small_button(format!("+ {}", effect_display_name(name)));
            crate::mixer_ui::record_strip_rect("motion_add_effect", add.rect);
            if add.clicked() {
                pending.push(add_effect_operation(clip, descriptor));
            }
        }
    });
}

/// MO1 R17/R18: the clip header's enable toggle plus the enable curve's
/// keyframe list. The toggle follows links (a linked pair toggles as one);
/// `+ Key at playhead` read-modify-writes the whole curve exactly as the AU4
/// `ENVELOPE` block does.
fn clip_enable_header(
    ui: &mut egui::Ui,
    document: &kinewright_core::Document,
    clip: &Clip,
    playhead_local: i64,
    pending: &mut InspectorEdits,
) {
    let at = TimeCode(playhead_local.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET));
    let clip_duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
    ui.horizontal(|ui| {
        // N5.1 L2: shows the value at the playhead when keyed. A keyed toggle
        // auto-keys, so it obeys the K4 outside-clip disable (no clamping to
        // the last frame); a static toggle is not keying and stays live.
        let mut enabled = enabled_toggle_displayed(clip.enabled, clip.enabled_curve.as_deref(), at);
        let keyable = frame_in_clip(at, clip_duration) || clip.enabled_curve.is_none();
        let toggle = ui.add_enabled(keyable, egui::Checkbox::new(&mut enabled, "Enabled"));
        crate::mixer_ui::record_strip_rect("clip_enable_toggle", toggle.rect);
        if clip.enabled_curve.is_some() {
            ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
        }
        if keyable && toggle.changed() {
            for operation in clip_enable_toggle_operations(document, clip.id, enabled, at) {
                pending.push(operation);
            }
        }
    });
    match clip_track_kind(document, clip.id) {
        Some(TrackKind::Video) => {
            blend_and_solo_row(ui, clip, pending);
            crate::track_matte_ui::section(ui, document, clip, pending);
            let playhead = TimeCode(clip.timeline_start.0.saturating_add(playhead_local));
            crate::parent_ui::section(ui, document, clip, playhead, pending);
        }
        Some(TrackKind::Audio) => hidden_motion_controls(ui, clip, pending),
        None => {}
    }
    if clip.sample_audio().is_some() {
        return;
    }
    let row_key = format!("clip_enable:{}", clip.id.0);
    let mut next: Option<CurveWrite> = None;
    let mut live = false;
    // N5 K5: R16 for the enable sibling — removing its last key writes the
    // removed value into the parked static instead of losing it.
    let mut last_removed_value: Option<i64> = None;
    if let Some(curve) = clip.enabled_curve.as_ref() {
        for index in 0..curve.keyframes.len() {
            let action = keyframe_row(ui, &row_key, curve, index, -MAX_KEY_FRAME_OFFSET, false);
            if action.gesture_started {
                pending.begin_gesture();
            }
            if action.removed && curve.keyframes.len() == 1 {
                last_removed_value = curve.keyframes.get(index).map(|key| key.value);
            }
            if let Some(applied) =
                apply_keyframe_row_action(curve, index, &action, 0..=1, -MAX_KEY_FRAME_OFFSET)
            {
                live = action.live && !action.removed;
                next = Some(applied);
            }
        }
    }
    ui.horizontal(|ui| {
        // N5 K4 parity: `+ Key` is disabled with the playhead outside the clip.
        let keyable = frame_in_clip(at, clip_duration);
        let add = ui
            .add_enabled(keyable, egui::Button::new(MOTION_ADD_KEY).small())
            .on_hover_text("Add an enable key at the playhead, holding the state it has there.");
        crate::mixer_ui::record_strip_rect("clip_enable_add_key", add.rect);
        if add.clicked() {
            let value = clip
                .enabled_curve
                .as_ref()
                .and_then(|curve| curve.value_at(at))
                .unwrap_or_else(|| i64::from(clip.enabled))
                .clamp(0, 1);
            next = Some(CurveWrite::Set(upsert_keyframe(
                clip.enabled_curve.as_deref(),
                at,
                value,
            )));
            live = false;
        }
        let clear = ui
            .add_enabled(
                clip.enabled_curve.is_some(),
                egui::Button::new(MOTION_CLEAR).small(),
            )
            .on_hover_text("Remove this clip's enable curve.");
        crate::mixer_ui::record_strip_rect("clip_enable_clear", clear.rect);
        if clear.clicked() {
            next = Some(CurveWrite::Clear);
            live = false;
        }
    });
    if let Some(applied) = next {
        let cleared = matches!(applied, CurveWrite::Clear);
        let next_curve = applied.into_curve();
        let unchanged = next_curve.as_ref() == clip.enabled_curve.as_deref();
        let operation = Operation::SetClipEnabledCurve {
            clip: clip.id,
            curve: next_curve,
        };
        if live {
            pending.push_live_value(operation, format!("clip_enable:{}", clip.id.0), unchanged);
        } else {
            pending.push_value(operation, unchanged);
        }
        for operation in clip_enable_removed_static_operations(clip.id, cleared, last_removed_value)
        {
            pending.push_value(operation, unchanged);
        }
    }
}

/// MO2 R26: the clip-header blend dropdown (all seven modes) and the two
/// solo buttons, which request the `preview_solo` strip dialog.
fn blend_and_solo_row(ui: &mut egui::Ui, clip: &Clip, pending: &mut InspectorEdits) {
    ui.horizontal(|ui| {
        let mut blend = clip.blend_mode;
        let combo = egui::ComboBox::from_id_salt(("clip-blend", clip.id.0))
            .selected_text(blend_label(blend))
            .height(f32::INFINITY)
            .show_ui(ui, |ui| {
                for mode in BlendMode::ALL {
                    let item = ui.selectable_value(&mut blend, mode, blend_label(mode));
                    crate::mixer_ui::record_strip_rect(blend_label(mode), item.rect);
                }
            });
        crate::mixer_ui::record_strip_rect("clip_blend_mode", combo.response.rect);
        if blend != clip.blend_mode {
            let (clip, blend_mode) = (clip.id, blend);
            pending.push(Operation::SetClipBlendMode { clip, blend_mode });
        }
        for (label, full_res, id) in [
            ("Solo…", false, "clip_solo"),
            ("Solo full-res…", true, "clip_solo_full"),
        ] {
            let button = ui.small_button(label).on_hover_text(
                "Render this clip on its own (adjustments as before/after pairs) — preview_solo",
            );
            crate::mixer_ui::record_strip_rect(id, button.rect);
            if button.clicked() {
                pending.solo_request = Some((clip.id, full_res));
            }
        }
    });
}

/// MO2 R26: the wire spelling of one blend mode, for the dropdown.
pub(crate) const fn blend_label(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "normal",
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Overlay => "overlay",
        BlendMode::Darken => "darken",
        BlendMode::Lighten => "lighten",
        BlendMode::Add => "add",
    }
}

fn clip_track_kind(document: &kinewright_core::Document, clip: ClipId) -> Option<TrackKind> {
    document
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|c| c.id == clip))
        .map(|track| track.kind)
}

fn hidden_motion_controls(ui: &mut egui::Ui, clip: &Clip, pending: &mut InspectorEdits) {
    for effect in &clip.effects {
        for (name, curve) in &effect.keyframes {
            hidden_motion_channel(ui, clip.id, effect, name, curve, pending);
        }
        if let Some(curve) = &effect.enabled_curve {
            hidden_motion_channel(ui, clip.id, effect, "enabled", curve, pending);
        }
    }
}

/// MO2 R26: the solid colour editor — picker plus R/G/B fields, each drag or
/// picker session one undo step.
fn solid_color_row(
    ui: &mut egui::Ui,
    clip: ClipId,
    color: kinewright_core::SolidColor,
    desired: Option<kinewright_core::SolidColor>,
    pending: &mut InspectorEdits,
) {
    let input = desired.unwrap_or(color);
    let mut rgb = [input.r, input.g, input.b];
    ui.horizontal(|ui| {
        ui.label("Colour");
        let picker = ui.color_edit_button_srgb(&mut rgb);
        let (mut started, mut changed) = (picker.clicked(), picker.changed());
        let channels = [
            ("solid_r", "R ", "Red"),
            ("solid_g", "G ", "Green"),
            ("solid_b", "B ", "Blue"),
        ];
        for (channel, (id, prefix, name)) in rgb.iter_mut().zip(channels) {
            let field = crate::inspector_ui::intent_drag_value(channel, |field| {
                field.range(0..=255).prefix(prefix)
            });
            let field = ui.add(field).on_hover_text(format!("{name}, 0–255"));
            crate::mixer_ui::record_strip_rect(id, field.rect);
            // A drag, or a typed-entry session (focus), is its own undo step.
            started |= field.drag_started() || field.gained_focus();
            changed |= relative_value_changed(&field);
        }
        if started {
            pending.begin_gesture();
        }
        if changed {
            let [r, g, b] = rgb;
            let desired = kinewright_core::SolidColor { r, g, b };
            let operation = Operation::SetSolidColor {
                clip,
                color: desired,
            };
            pending.push_live_value(
                operation,
                format!("solid_color:{}", clip.0),
                desired == color,
            );
        }
    });
}

/// One keyframed control's badge and its one-click clear.
fn keyframed_parameter_row(
    ui: &mut egui::Ui,
    clip: ClipId,
    effect: &Effect,
    name: &str,
    pending: &mut InspectorEdits,
) {
    ui.horizontal(|ui| {
        ui.monospace(egui::RichText::new(name).size(type_size::CAPTION));
        ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
        if ui
            .small_button("Clear keyframes")
            .on_hover_text("Remove this parameter's automation so the edited value applies.")
            .clicked()
        {
            pending.push(clear_keyframes_operation(clip, effect.id, name));
        }
    });
}

/// True when automation, not the static parameter value, drives the render.
/// The inspector badges these parameters so a slider that appears inert is
/// explained instead of looking broken.
fn parameter_is_keyframed(effect: &Effect, parameter: &str) -> bool {
    effect.keyframes.contains_key(parameter)
}

fn clear_keyframes_operation(clip: ClipId, effect: EffectId, name: &str) -> Operation {
    Operation::ClearEffectKeyframes {
        clip,
        effect,
        name: name.to_owned(),
    }
}

fn primary_parameter_label(name: &str) -> &str {
    match name {
        "exposure_milli_stops" => "Exposure",
        "temperature_percent" => "Temperature",
        "tint_percent" => "Tint",
        "contrast_percent" => "Contrast",
        "contrast_pivot_basis_points" => "Pivot",
        "blacks_percent" => "Blacks",
        "shadows_percent" => "Shadows",
        "highlights_percent" => "Highlights",
        "whites_percent" => "Whites",
        "saturation_percent" => "Saturation",
        _ => name,
    }
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn primary_parameter_readout(name: &str, value: i64) -> String {
    match name {
        "exposure_milli_stops" => format!("{:+.3} stops", value as f64 / 1_000.0),
        "contrast_pivot_basis_points" => format!("{:.4}", value as f64 / 10_000.0),
        _ => format!("{value:+}%"),
    }
}

/// The human name of one effect node.
///
/// AU2 §6.7 adds all eight audio nodes, and the mixer's chain cards share this
/// table so a node cannot be called two things in two docks. The two legacy
/// pairs keep `(legacy)` for a different reason since AU3 §6.3: the planner
/// now ends its bus in an `audio_true_peak_limiter`, so an `audio_limiter` in
/// a chain is a node an older plan or an older project left there, and a chain
/// listing `Limiter` beside `True-peak limiter` with nothing to tell them
/// apart is unreadable.
pub(crate) fn effect_display_name(name: &str) -> &str {
    match name {
        "primary_correction" => "Primary correction",
        "color_wheels" => "Colour wheels",
        "color_curves" => "Colour curves",
        "technical_lut" => "Technical LUT",
        "creative_look" => "Creative look",
        "audio_gain" => "Gain",
        "audio_eq" => "EQ (legacy)",
        "audio_compressor" => "Compressor",
        "audio_ducking" => "Ducking",
        "audio_limiter" => "Limiter (legacy)",
        "audio_parametric_eq" => "Parametric EQ",
        "audio_gate" => "Gate",
        "audio_true_peak_limiter" => "True-peak limiter",
        // AU5 §6.1 rule 120: the three repair nodes.
        "audio_denoise" => "Denoise",
        "audio_hum_removal" => "Hum removal",
        "audio_declick" => "De-click",
        "mask" => "Mask",
        "chroma_key" => "Chroma key",
        kinewright_core::MODEL_EFFECT => "Model",
        kinewright_core::MODEL_FLOOR_EFFECT => "Floor",
        kinewright_core::MODEL_SHUTTER_EFFECT => "Shutter",
        "gaussian_blur" => "Gaussian blur",
        "glow" => "Glow",
        "drop_shadow" => "Drop shadow",
        _ => name,
    }
}

/// Whether the `+ Effect` menu offers one effect for new insertion.
///
/// CC4 §7 adds `look_lut` to the exclusions: the managed `technical_lut` and
/// `creative_look` kinds now cover every look, so a new project never grows a
/// legacy stage. The legacy nodes already in a project stay visible, keep
/// rendering, and offer **Convert to managed look**.
pub(crate) fn is_effect_insertable(name: &str) -> bool {
    kinewright_core::effect_descriptor(name).is_some()
        && !is_audio_effect(name)
        && !is_legacy_display_effect(name)
        && !generated_section::owns(name)
        && !matches!(name, "cube_lut" | "look_lut")
}

/// Keep internal, high-precision reframe storage out of the generic inspector
/// when the matching percent control is available. The basis-point parameters
/// remain in the core descriptor for agent-authored edits and rendering.
fn should_render_effect_parameter(
    descriptor: &kinewright_core::EffectDescriptor,
    parameter_name: &str,
) -> bool {
    if is_matte_parameter(parameter_name) {
        return false;
    }
    if matches!(descriptor.name, "color_wheels" | "color_curves") {
        return false;
    }
    if descriptor.name == "mask" && mask_card::owns(parameter_name) {
        return false;
    }
    if is_lut_color_node(descriptor.name) {
        return !matches!(
            (descriptor.name, parameter_name),
            (_, LUT_ASSET_ID_PARAMETER | LUT_INPUT_ENCODING_PARAMETER)
                | ("technical_lut", LUT_MIX_PARAMETER)
        );
    }
    let Some(legacy_name) = (match (descriptor.name, parameter_name) {
        ("reframe", "focus_x_basis_points") => Some("focus_x_percent"),
        ("reframe", "focus_y_basis_points") => Some("focus_y_percent"),
        _ => None,
    }) else {
        return true;
    };

    !descriptor
        .parameters
        .iter()
        .any(|parameter| parameter.name == legacy_name)
}

fn transition_section(
    ui: &mut egui::Ui,
    document: &kinewright_core::Document,
    clip: &Clip,
    pending: &mut InspectorEdits,
) {
    ui.add_space(space::TWO);
    ui.strong("Transition in");
    if let Some(transition) = &clip.transition_in {
        let maximum = document
            .clip_duration(clip)
            .map_or(1, |value| value.0.max(1));
        let mut name = transition.name.to_string();
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Type");
            // Grow to the popup cap, not 200 px: most of the fifteen show.
            let combo = egui::ComboBox::from_id_salt(("transition-type", clip.id.0))
                .selected_text(&name)
                .height(f32::INFINITY)
                .show_ui(ui, |ui| {
                    for descriptor in TRANSITION_DESCRIPTORS {
                        let item = ui.selectable_value(
                            &mut name,
                            descriptor.name.to_owned(),
                            descriptor.name,
                        );
                        crate::mixer_ui::record_strip_rect(descriptor.name, item.rect);
                        changed |= item.on_hover_text(descriptor.description).changed();
                    }
                });
            crate::mixer_ui::record_strip_rect("transition_type", combo.response.rect);
        });
        let type_changed = changed;
        let mut duration = transition.duration.0;
        let response = ui.add(crate::inspector_ui::intent_slider(
            &mut duration,
            1..=maximum,
            |slider| slider.text("frames").integer(),
        ));
        if response.drag_started() {
            pending.begin_gesture();
        }
        changed |= response.changed();
        if changed {
            let operations = transition_duration_operations(document, clip.id, &name, duration);
            if !type_changed && is_live_drag(&response) {
                let unchanged = linked_members(document, clip.id)
                    .into_iter()
                    .all(|(_, member)| {
                        member.transition_in.as_ref().is_some_and(|t| {
                            t.name.as_ref() == name.as_str() && t.duration.0 == duration
                        })
                    });
                pending.extend_live_value(
                    operations,
                    format!("transition_duration:{}", clip.id.0),
                    unchanged,
                );
            } else {
                pending.extend(operations);
            }
        }
        if ui.small_button("Remove transition").clicked() {
            pending.extend(linked_transition_operations(document, clip.id, None));
        }
    } else {
        let duration = document
            .clip_duration(clip)
            .map_or(1, |value| value.0.clamp(1, 15));
        let menu = ui.menu_button("+ Transition", |ui| {
            for descriptor in TRANSITION_DESCRIPTORS {
                let item = ui.button(descriptor.name);
                crate::mixer_ui::record_strip_rect(descriptor.name, item.rect);
                if item.on_hover_text(descriptor.description).clicked() {
                    let transition = Transition {
                        name: descriptor.name.into(),
                        duration: TimeCode(duration),
                    };
                    pending.extend(linked_transition_operations(
                        document,
                        clip.id,
                        Some(&transition),
                    ));
                    ui.close();
                }
            }
        });
        crate::mixer_ui::record_strip_rect("transition_add", menu.response.rect);
    }
}

pub(crate) fn title_param_operation(clip: ClipId, name: &str, value: ParamValue) -> Operation {
    Operation::SetTitleParam {
        clip,
        name: name.to_owned(),
        value,
    }
}

fn title_alignment(
    ui: &mut egui::Ui,
    clip: ClipId,
    current: TitleAlignment,
    pending: &mut InspectorEdits,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Align");
        for (alignment, label, button) in [
            (TitleAlignment::Left, "Left", "title_align_left"),
            (TitleAlignment::Center, "Center", "title_align_center"),
            (TitleAlignment::Right, "Right", "title_align_right"),
        ] {
            let response = ui.selectable_label(current == alignment, label);
            crate::mixer_ui::record_strip_rect(button, response.rect);
            if response.clicked() && current != alignment {
                pending.push(title_param_operation(
                    clip,
                    "alignment",
                    ParamValue::Text(alignment.as_str().to_owned()),
                ));
            }
        }
    });
}

/// The slider for a title whose word count is fixed.
fn word_count_slider(
    ui: &mut egui::Ui,
    clip: ClipId,
    shown: i64,
    total: i64,
    pending: &mut InspectorEdits,
) {
    let mut value = shown;
    let slider = ui.add(crate::inspector_ui::intent_slider(
        &mut value,
        0..=total,
        |slider| slider.text("Words shown").integer(),
    ));
    if slider.drag_started() {
        pending.begin_gesture();
    }
    if slider.changed() {
        let words = if value >= total {
            i64::from(TITLE_MAX_WORDS)
        } else {
            value
        };
        let operation = title_param_operation(clip, "words_revealed", ParamValue::Integer(words));
        if is_live_drag(&slider) {
            pending.push_live_value(
                operation,
                format!("title_param:{}:words_revealed", clip.0),
                value == shown,
            );
        } else {
            pending.push_value(operation, value == shown);
        }
    }
}

/// The keys of one of a title's own curves: a row for each, then the buttons
/// that add one at the playhead and clear them all.
pub(crate) struct TitleKeys<'a> {
    pub(crate) clip: ClipId,
    pub(crate) curve: Option<&'a AutomationCurve>,
    pub(crate) range: std::ops::RangeInclusive<i64>,
    /// The playhead in the clip, and the value a new key there holds.
    pub(crate) at: TimeCode,
    pub(crate) value: i64,
    pub(crate) clip_duration: TimeCode,
    pub(crate) live_key: &'a str,
    pub(crate) buttons: [&'static str; 2],
}

impl TitleKeys<'_> {
    /// The change the person made, and whether a drag is still making it.
    pub(crate) fn show(
        self,
        ui: &mut egui::Ui,
        pending: &mut InspectorEdits,
    ) -> Option<(CurveWrite, bool)> {
        let mut next = None;
        if let Some(curve) = self.curve {
            let focus = ui
                .data(|data| {
                    data.get_temp::<(ClipId, TimeCode)>(egui::Id::new(
                        crate::timeline_ui::KEYFRAME_FOCUS_MEMORY_ID,
                    ))
                })
                .filter(|(focused_clip, _)| *focused_clip == self.clip)
                .map(|(_, frame)| frame);
            let first = -MAX_KEY_FRAME_OFFSET;
            for (index, key) in curve.keyframes.iter().enumerate() {
                let focused = focus == Some(key.at);
                let action = keyframe_row(ui, self.live_key, curve, index, first, focused);
                if action.gesture_started {
                    pending.begin_gesture();
                }
                let range = self.range.clone();
                if let Some(applied) =
                    apply_keyframe_row_action(curve, index, &action, range, first)
                {
                    next = Some((applied, action.live && !action.removed));
                }
            }
        }
        ui.horizontal(|ui| {
            let add = ui.add_enabled(
                frame_in_clip(self.at, self.clip_duration),
                egui::Button::new(MOTION_ADD_KEY).small(),
            );
            crate::mixer_ui::record_strip_rect(self.buttons[0], add.rect);
            if add.clicked() {
                let curve = upsert_keyframe(self.curve, self.at, self.value);
                next = Some((CurveWrite::Set(curve), false));
            }
            let clear = ui.add_enabled(
                self.curve.is_some(),
                egui::Button::new(MOTION_CLEAR).small(),
            );
            crate::mixer_ui::record_strip_rect(self.buttons[1], clear.rect);
            if clear.clicked() {
                next = Some((CurveWrite::Clear, false));
            }
        });
        next
    }
}

/// How many words of a title show: a slider, or the rows of its keys.
fn word_reveal_section(
    ui: &mut egui::Ui,
    clip: ClipId,
    title: &Title,
    playhead_local: i64,
    clip_duration: TimeCode,
    pending: &mut InspectorEdits,
) {
    let total = i64::try_from(title.word_count()).unwrap_or(i64::MAX);
    let curve = title.words_revealed_curve.as_deref();
    if total == 0 && curve.is_none() {
        return;
    }
    let every_word = i64::from(TITLE_MAX_WORDS);
    let at = TimeCode(playhead_local.clamp(-MAX_KEY_FRAME_OFFSET, MAX_KEY_FRAME_OFFSET));
    let shown = i64::from(title.words_shown_at(at)).min(total);
    let live_key = format!("title_reveal:{}", clip.0);
    if curve.is_some() {
        ui.horizontal(|ui| {
            ui.label(format!("Words shown: {shown} of {total}"));
            ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
        });
    } else {
        word_count_slider(ui, clip, shown, total, pending);
    }
    let keys = TitleKeys {
        clip,
        curve,
        range: 0..=every_word,
        at,
        value: curve.and_then(|curve| curve.value_at(at)).unwrap_or(shown),
        clip_duration,
        live_key: &live_key,
        buttons: ["title_reveal_add_key", "title_reveal_clear"],
    };
    if let Some((applied, live)) = keys.show(ui, pending) {
        let next_curve = applied.into_curve();
        let unchanged = next_curve.as_ref() == curve;
        let operation = Operation::SetTitleRevealCurve {
            clip,
            curve: next_curve,
        };
        if live {
            pending.push_live_value(operation, live_key, unchanged);
        } else {
            pending.push_value(operation, unchanged);
        }
    }
}

/// The clip whose sound the inspector adjusts for `selected`: its own, then
/// the sound that moves with it, then linked sound playing under it. The last
/// case is a picture cut into pieces over one uncut sound clip.
fn audio_target_clip(document: &kinewright_core::Document, selected: ClipId) -> Option<Clip> {
    let mut members = linked_members(document, selected);
    members.sort_by_key(|(_, clip)| clip.id != selected);
    members
        .into_iter()
        .map(|(_, clip)| clip)
        .find(|clip| clip_carries_audio(document, clip))
        .or_else(|| {
            let end = |clip: &Clip| {
                let duration = document.clip_duration(clip).ok()?;
                clip.timeline_start.checked_add(duration)
            };
            let piece = document.clip(selected)?;
            let piece_end = end(piece)?;
            document
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .find(|clip| {
                    clip.link.is_some()
                        && clip.link == piece.link
                        && clip.timeline_start < piece_end
                        && end(clip).is_some_and(|end| piece.timeline_start < end)
                        && clip_carries_audio(document, clip)
                })
                .cloned()
        })
}

/// Whether this clip's media, or the shot it shows, carries audio.
///
/// `pub(crate)` for the AU1 mixer, which asks the same question per track:
/// the two surfaces must agree on what "no audio" means (AU1 §5.1).
pub(crate) fn clip_carries_audio(document: &kinewright_core::Document, clip: &Clip) -> bool {
    if let Some(shot) = clip.content.composite() {
        // Which of the shot's tracks it plays depends on the track it is on.
        return document
            .tracks
            .iter()
            .find(|track| track.clips.iter().any(|held| held.id == clip.id))
            .is_some_and(|track| crate::shots::has_sound(document, shot, track.kind));
    }
    document.clip_plays_media(clip)
}

#[allow(
    clippy::too_many_lines,
    reason = "Gain and both fades form one complete control value in this frame"
)]
fn clip_audio_controls(
    ui: &mut egui::Ui,
    document: &Document,
    audio_clip: &Clip,
    playhead_local: i64,
    pending: &mut InspectorEdits,
) {
    ui.add_space(space::TWO);
    ui.strong("Audio");
    let duration = document
        .clip_duration(audio_clip)
        .map_or(0, |duration| duration.0.max(0));
    let mut gain_tenth_db = audio_clip.audio_gain_tenth_db;
    let mut fade_in_frames = audio_clip.audio_fade_in_frames.0;
    let mut fade_out_frames = audio_clip.audio_fade_out_frames.0;
    let gain = ui.add(crate::inspector_ui::intent_slider(
        &mut gain_tenth_db,
        -600..=120,
        |slider| {
            slider
                .text("Gain")
                .integer()
                .custom_formatter(|value, _| format!("{:+.1} dB", value / 10.0))
                .custom_parser(crate::mixer_ui::parse_gain_db)
                .update_while_editing(false)
        },
    ));
    if gain.drag_started() {
        pending.begin_gesture();
    }
    if audio_clip.audio_gain_curve.is_some() {
        ui.horizontal(|ui| {
            ui.colored_label(color::STATUS_WARNING, "KEYFRAMED");
            ui.colored_label(color::TEXT_MUTED, ENVELOPE_KEYFRAMED_NOTE);
        });
    }
    let mut changed = gain.changed();
    let mut live = is_live_drag(&gain);
    ui.horizontal(|ui| {
        ui.label("Fade in");
        let fade_in = ui.add(crate::inspector_ui::intent_drag_value(
            &mut fade_in_frames,
            |field| {
                field
                    .range(0..=duration.saturating_sub(fade_out_frames))
                    .suffix(" f")
            },
        ));
        crate::mixer_ui::record_strip_rect("clip_fade_in", fade_in.rect);
        ui.label("Fade out");
        let fade_out = ui.add(crate::inspector_ui::intent_drag_value(
            &mut fade_out_frames,
            |field| {
                field
                    .range(0..=duration.saturating_sub(fade_in_frames))
                    .suffix(" f")
            },
        ));
        if fade_in.drag_started() || fade_out.drag_started() {
            pending.begin_gesture();
        }
        changed |= relative_value_changed(&fade_in) || relative_value_changed(&fade_out);
        live |= is_live_drag(&fade_in) || is_live_drag(&fade_out);
    });
    if audio_clip.audio_gain_tenth_db != 0
        || audio_clip.audio_fade_in_frames != TimeCode::ZERO
        || audio_clip.audio_fade_out_frames != TimeCode::ZERO
    {
        ui.horizontal(|ui| {
            ui.colored_label(
                color::TEXT_MUTED,
                format!(
                    "gain:{:+.1} dB  fade_in:{}f  fade_out:{}f",
                    tenth_db_to_db(audio_clip.audio_gain_tenth_db),
                    audio_clip.audio_fade_in_frames.0,
                    audio_clip.audio_fade_out_frames.0
                ),
            );
            if ui.small_button("Reset").clicked() {
                gain_tenth_db = 0;
                fade_in_frames = 0;
                fade_out_frames = 0;
                changed = true;
            }
        });
    }
    let differs = gain_tenth_db != audio_clip.audio_gain_tenth_db
        || fade_in_frames != audio_clip.audio_fade_in_frames.0
        || fade_out_frames != audio_clip.audio_fade_out_frames.0;
    if changed {
        let operation = clip_audio_operation(
            audio_clip.id,
            gain_tenth_db,
            fade_in_frames,
            fade_out_frames,
        );
        if live {
            pending.push_live_value(operation, audio_gain_coalesce_key(audio_clip.id), !differs);
        } else {
            pending.push_value(operation, !differs);
        }
    }
    envelope_block(
        ui,
        audio_clip.id,
        audio_clip.audio_gain_curve.as_deref(),
        duration,
        playhead_local,
        audio_clip.audio_gain_tenth_db,
        pending,
    );
}

pub(crate) const fn clip_audio_operation(
    clip: ClipId,
    gain_tenth_db: i32,
    fade_in_frames: i64,
    fade_out_frames: i64,
) -> Operation {
    Operation::SetClipAudio {
        clip,
        gain_tenth_db,
        fade_in_frames: TimeCode(fade_in_frames),
        fade_out_frames: TimeCode(fade_out_frames),
    }
}

fn tenth_db_to_db(value: i32) -> f64 {
    f64::from(value) / 10.0
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
fn db_to_tenth_db(value: f64) -> i32 {
    (value * 10.0).round() as i32
}

fn marker_param_operation(marker: MarkerId, name: &str, value: ParamValue) -> Operation {
    Operation::SetMarkerParam {
        marker,
        name: name.to_owned(),
        value,
    }
}

fn effect_param_operation(clip: ClipId, effect: EffectId, name: &str, value: i64) -> Operation {
    Operation::SetEffectParam {
        clip,
        effect,
        name: name.to_owned(),
        value: ParamValue::Integer(value),
    }
}

/// The operation that places one new effect on a clip.
///
/// A managed colour node is *inserted* at the first index its stage allows
/// rather than appended: appending a correction onto
/// `[primary_correction, creative_look]` puts it after the look, which Core
/// rejects with `ColorStageOrderViolation` (CC4 §3.2, §7). Every other effect
/// is unconstrained and still appends.
fn add_effect_operation(clip: &Clip, descriptor: &kinewright_core::EffectDescriptor) -> Operation {
    let id = clip
        .effects
        .iter()
        .map(|effect| effect.id.0)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut parameters = descriptor
        .parameters
        .iter()
        .filter(|parameter| should_render_effect_parameter(descriptor, parameter.name))
        .map(|parameter| {
            (
                parameter.name.to_owned(),
                ParamValue::Integer(parameter.neutral),
            )
        })
        .collect::<BTreeMap<_, _>>();
    if descriptor.name == "mask" {
        // A new mask starts with a window instead of the old single shape.
        let count = kinewright_core::MASK_WINDOW_COUNT_PARAMETER.to_owned();
        parameters = [(count, ParamValue::Integer(1))].into();
    } else if descriptor.name == "chroma_key" {
        parameters = key_card::new_parameters();
    }
    let effect = Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: descriptor.name.to_owned(),
        parameters,
        keyframes: BTreeMap::new(),
    };
    match ColorNodeKind::from_effect_name(descriptor.name) {
        Some(kind) => Operation::InsertEffect {
            clip: clip.id,
            index: color_stage_insert_index(&clip.effects, kind.stage()),
            effect,
        },
        None => Operation::AddEffect {
            clip: clip.id,
            effect,
        },
    }
}

fn transition_duration_operations(
    document: &kinewright_core::Document,
    clip: ClipId,
    name: &str,
    duration: i64,
) -> Vec<Operation> {
    let transition = Transition {
        name: name.into(),
        duration: TimeCode(duration),
    };
    linked_transition_operations(document, clip, Some(&transition))
}

fn data_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color::TEXT_MUTED, label);
        ui.monospace(value);
    });
}

#[allow(clippy::cast_precision_loss)]
fn frame_readout(frame: TimeCode, fps: kinewright_core::Rational) -> String {
    let seconds = frame.0 as f64 * f64::from(fps.denominator()) / f64::from(fps.numerator());
    format!("{}f · {seconds:.3}s", frame.0)
}

fn range_readout(range: &std::ops::Range<TimeCode>, fps: kinewright_core::Rational) -> String {
    format!(
        "{} → {}",
        frame_readout(range.start, fps),
        frame_readout(range.end, fps)
    )
}

#[cfg(test)]
mod tests {
    mod hdr_inspector;

    use std::path::PathBuf;

    use kinewright_core::{
        AssetId, AutomationCurve, Document, EffectDescriptor, EffectParameterDescriptor,
        EffectUniform, Keyframe, KeyframeInterpolation, LinkId, MediaAsset, Rational, Track,
        TrackId, TrackKind,
    };

    use super::*;
    use crate::{color_wheel_widget::ColorWheelResponse, curve_editor_widget::CurveEditorResponse};

    #[test]
    fn ix1_inspector_path_bounds_the_written_locator_before_layout() {
        use crate::app::in1_tests::{in1_harness, in1_shutdown};
        use crate::ix1_tests::{
            assert_locator_layout, assert_locator_tooltip, click_text, hostile_session_locator,
            layout_text_position, prepare_edit, write_edit,
        };
        use kinewright_media::test_support::TempDirectory;
        use kinewright_project::interchange::commit;

        let directory = TempDirectory::new("ix1-inspector-path");
        let path = directory.path("edit.otio");
        let locator = hostile_session_locator();
        write_edit(&path, &locator);
        let prepared = prepare_edit(&path, Arc::new(kinewright_core::RefusedMedia));
        let document = commit(prepared, |_, document, _| Ok::<_, ()>(document)).unwrap();
        let clip = document.tracks[0].clips[0].clone();
        let (mut app, _engine) = in1_harness(document);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut draw = |ui: &mut egui::Ui| app.media_clip_inspector(ui, &clip);
        let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
        assert_locator_layout(&output, 160);
        let at = layout_text_position(&output, |text| text.contains(r"\u{202e}tail"));
        assert_locator_tooltip(&ctx, at, &mut draw);

        let ctx = egui::Context::default();
        theme::install(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
        let _ = click_text(&ctx, at, egui::PointerButton::Secondary, &mut draw);
        let menu = ctx.run_ui(egui::RawInput::default(), &mut draw);
        let copy = layout_text_position(&menu, |text| text == "Copy full text");
        let copied = click_text(&ctx, copy, egui::PointerButton::Primary, &mut draw);
        assert!(
            copied.platform_output.commands.iter().any(|command| {
                matches!(command, egui::OutputCommand::CopyText(text) if text == &locator)
            }),
            "the clipboard received the full original locator"
        );
        assert_eq!(
            app.focused()
                .document
                .asset(clip.asset)
                .unwrap()
                .display_location(),
            locator
        );

        let local = locator.strip_prefix("file://unapproved.invalid/").unwrap();
        let asset = &mut Arc::make_mut(&mut app.focused_mut().document).media_pool[0];
        asset.remote_locator = None;
        asset.path = PathBuf::from(local);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.media_clip_inspector(ui, &clip);
        });
        assert_locator_layout(&output, 160);
        in1_shutdown(&mut app);
    }

    #[test]
    fn ix1_lut_inspector_bounds_source_provenance_and_recovery_paths() {
        let locator = crate::ix1_tests::hostile_locator();
        let mut asset = BuiltinLook::Warm.to_lut_asset(LutAssetId(1));
        asset.source = LutAssetSource::Imported {
            source_path: locator.clone(),
        };
        let effect = lut_effect(1, "creative_look", 1, None);
        let clip = look_clip(vec![effect.clone()]);
        let document = look_document(vec![effect.clone()], vec![asset]);
        let availability = BTreeMap::from([(
            LutAssetId(1),
            LutAvailabilityStatus {
                kind: LutAvailabilityKind::Unreadable,
                observed_sha256: None,
                reason: Some(format!("Could not read {locator}")),
                path: Some(PathBuf::from(locator)),
            },
        )]);
        let context = LookInspectorContext {
            at: TimeCode::ZERO,
            document: &document,
            availability: &availability,
            qc_clipping: &crate::color_qc_ui::ColorQcNodeClipping::default(),
            store_unavailable: None,
        };
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            lut_node_section(
                ui,
                &clip,
                &effect,
                ColorNodeKind::CreativeLook,
                1,
                &context,
                &mut InspectorEdits::default(),
            );
        });
        let painted = crate::theme::painted_text(&output);
        let provenance_prefix = format!("{}³ · ", document.lut_assets[0].size);
        for prefix in [
            provenance_prefix.as_str(),
            "Expected at ",
            "Could not read ",
        ] {
            let row = painted
                .iter()
                .find(|text| text.starts_with(prefix))
                .unwrap_or_else(|| panic!("missing {prefix}"));
            assert!(row.chars().count() <= 160, "{prefix} exceeds the row limit");
            assert!(row.contains(r"\u{202e}tail") && row.contains('…'));
        }
        crate::ix1_tests::assert_locator_layout(&output, 160);
    }

    #[test]
    fn converted_look_effect_carries_enabled_and_curve() {
        let curve = AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(0),
                value: 0,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        };
        let legacy = Effect {
            enabled: false,
            enabled_curve: Some(curve.clone()),
            id: EffectId(2),
            name: "look_lut".to_owned(),
            parameters: BTreeMap::from([("intensity_percent".to_owned(), ParamValue::Integer(65))]),
            keyframes: BTreeMap::new(),
        };
        let converted = converted_look_effect(&legacy, LutAssetId(1));
        assert!(!converted.enabled);
        assert_eq!(converted.enabled_curve, Some(curve));
        assert_eq!(converted.id, EffectId(2));
    }

    #[test]
    fn inspector_control_builders_emit_only_operations() {
        assert_eq!(
            title_param_operation(ClipId(3), "text", ParamValue::Text("New".to_owned())),
            Operation::SetTitleParam {
                clip: ClipId(3),
                name: "text".to_owned(),
                value: ParamValue::Text("New".to_owned()),
            }
        );
        assert_eq!(
            marker_param_operation(MarkerId(4), "position", ParamValue::Integer(90)),
            Operation::SetMarkerParam {
                marker: MarkerId(4),
                name: "position".to_owned(),
                value: ParamValue::Integer(90),
            }
        );
        let mut document = Document::default();
        document.tracks.push(Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(3),
                asset: AssetId(1),
                source_range: TimeCode(0)..TimeCode(30),
                content: ClipContent::Media,
                timeline_start: TimeCode::ZERO,
                effects: Vec::new(),
                transition_in: Some(Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(6),
                }),
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        });
        assert_eq!(
            transition_duration_operations(&document, ClipId(3), "fade_from_black", 12),
            vec![
                Operation::RemoveTransition { clip: ClipId(3) },
                Operation::AddTransition {
                    clip: ClipId(3),
                    transition: Transition {
                        name: "fade_from_black".into(),
                        duration: TimeCode(12),
                    },
                },
            ]
        );
    }

    #[test]
    fn descriptor_driven_add_effect_uses_neutral_integer_values() {
        static PARAMETERS: &[EffectParameterDescriptor] = &[EffectParameterDescriptor {
            name: "percent",
            min: -100,
            max: 100,
            neutral: 0,
            uniform: EffectUniform::Brightness,
        }];
        let descriptor = EffectDescriptor {
            name: "brightness",
            parameters: PARAMETERS,
        };
        let clip = Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(1),
            asset: AssetId(1),
            source_range: TimeCode(0)..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(8),
                name: "contrast".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            }],
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };
        assert_eq!(
            add_effect_operation(&clip, &descriptor),
            Operation::AddEffect {
                clip: ClipId(1),
                effect: Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(9),
                    name: "brightness".to_owned(),
                    parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(0),)]),
                    keyframes: BTreeMap::new(),
                },
            }
        );
    }

    #[test]
    fn primary_correction_card_uses_contract_defaults_and_reset_batch() {
        let descriptor = EFFECT_DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.name == "primary_correction")
            .expect("CC1 descriptor");
        let clip = Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(3),
            asset: AssetId(1),
            source_range: TimeCode(0)..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };

        let Operation::InsertEffect { effect, index, .. } = add_effect_operation(&clip, descriptor)
        else {
            panic!("primary correction must emit InsertEffect");
        };
        assert_eq!(index, 0);
        assert_eq!(
            effect.parameters.len(),
            descriptor.parameters.len() - kinewright_core::MATTE_PARAMETER_COUNT
        );
        assert!(
            effect
                .parameters
                .keys()
                .all(|name| !is_matte_parameter(name)),
            "an inserted node stores no matte parameter"
        );
        assert!(effect.parameters.iter().all(|(name, value)| value
            == &ParamValue::Integer(descriptor.parameter(name).unwrap().neutral)));

        let reset_effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(8),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::from([(
                "shadows_percent".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value: 40,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            )]),
        };
        let reset = color_node_reset_operations(clip.id, &reset_effect, descriptor);
        let non_matte = descriptor
            .parameters
            .iter()
            .filter(|parameter| !is_matte_parameter(parameter.name))
            .count();
        assert_eq!(reset.len(), non_matte + 1);
        let reset_values = reset
            .iter()
            .filter(|operation| matches!(operation, Operation::SetEffectParam { .. }));
        for (operation, parameter) in reset_values.zip(
            descriptor
                .parameters
                .iter()
                .filter(|parameter| !is_matte_parameter(parameter.name)),
        ) {
            assert_eq!(
                operation,
                &Operation::SetEffectParam {
                    clip: clip.id,
                    effect: EffectId(8),
                    name: parameter.name.to_owned(),
                    value: ParamValue::Integer(parameter.neutral),
                }
            );
        }
        assert!(reset.contains(&Operation::ClearEffectKeyframes {
            clip: clip.id,
            effect: EffectId(8),
            name: "shadows_percent".to_owned(),
        }));
    }

    #[test]
    fn live_slider_frames_coalesce_while_discrete_edits_stay_separate() {
        let key = primary_coalesce_key(ClipId(3), EffectId(8), "exposure_milli_stops");
        assert_eq!(key, "primary:3:8:exposure_milli_stops");

        let mut edits = InspectorEdits::default();
        edits.begin_gesture();
        for value in [10, 20, 30] {
            edits.push_live(
                effect_param_operation(ClipId(3), EffectId(8), "exposure_milli_stops", value),
                key.clone(),
            );
        }
        assert_eq!(edits.operations().len(), 3);
        assert_eq!(edits.coalesce_key(), Some(key.as_str()));
        assert!(edits.gesture_started);

        // A discrete edit in the same frame is never folded into a drag.
        edits.push(clear_keyframes_operation(
            ClipId(3),
            EffectId(8),
            "exposure_milli_stops",
        ));
        assert_eq!(edits.coalesce_key(), None);
        assert_eq!(edits.operations().len(), 4);

        // A frame with no drag stays an ordinary batch.
        let mut typed = InspectorEdits::default();
        typed.push(effect_param_operation(
            ClipId(3),
            EffectId(8),
            "exposure_milli_stops",
            40,
        ));
        assert_eq!(typed.coalesce_key(), None);
        assert!(!typed.gesture_started);
    }

    /// egui reports the release frame of a drag as `changed() == true` with
    /// `dragged() == false`. Gating coalescing on `dragged()` alone therefore
    /// files the final value of every drag as a second undo entry.
    #[test]
    fn the_release_frame_of_a_drag_keeps_the_gesture_key() {
        let key = primary_coalesce_key(ClipId(3), EffectId(8), "exposure_milli_stops");

        // Frames 1..n of the drag, then the release frame, all share one key.
        let mut edits = InspectorEdits::default();
        edits.begin_gesture();
        for value in [10, 20] {
            edits.push_live(
                effect_param_operation(ClipId(3), EffectId(8), "exposure_milli_stops", value),
                key.clone(),
            );
        }
        edits.push_live(
            effect_param_operation(ClipId(3), EffectId(8), "exposure_milli_stops", 30),
            key.clone(),
        );
        assert_eq!(edits.operations().len(), 3);
        assert_eq!(
            edits.coalesce_key(),
            Some(key.as_str()),
            "the release frame must not open a second undo entry"
        );
    }

    /// The Speed and Audio-Gain sliders coalesce like the primary controls, on
    /// their own keys so two different controls never merge.
    #[test]
    fn speed_and_audio_gain_drags_coalesce_on_their_own_keys() {
        assert_eq!(speed_coalesce_key(ClipId(3)), "speed:3");
        assert_eq!(audio_gain_coalesce_key(ClipId(7)), "audio_gain:7");
        assert_ne!(
            speed_coalesce_key(ClipId(3)),
            audio_gain_coalesce_key(ClipId(3)),
            "two controls on one clip must not merge into one undo entry"
        );
        assert_ne!(
            speed_coalesce_key(ClipId(3)),
            primary_coalesce_key(ClipId(3), EffectId(8), "exposure_milli_stops")
        );

        let mut edits = InspectorEdits::default();
        edits.begin_gesture();
        edits.extend_live(
            [
                Operation::SetClipSpeed {
                    clip: ClipId(3),
                    speed_percent: 200,
                },
                Operation::SetClipSpeed {
                    clip: ClipId(4),
                    speed_percent: 200,
                },
            ],
            speed_coalesce_key(ClipId(3)),
        );
        assert_eq!(edits.operations().len(), 2);
        assert_eq!(edits.coalesce_key(), Some("speed:3"));

        // Yielding no operation leaves no key behind to attach to a later edit.
        let mut empty = InspectorEdits::default();
        empty.extend_live(Vec::new(), speed_coalesce_key(ClipId(3)));
        assert_eq!(empty.coalesce_key(), None);
        assert!(empty.operations().is_empty());

        let mut gain = InspectorEdits::default();
        gain.push_live(
            clip_audio_operation(ClipId(7), -120, 0, 0),
            audio_gain_coalesce_key(ClipId(7)),
        );
        assert_eq!(gain.coalesce_key(), Some("audio_gain:7"));
    }

    #[test]
    fn keyframed_primary_parameters_are_badged_and_clearable() {
        let effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(8),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value: 250,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            )]),
        };

        assert!(parameter_is_keyframed(&effect, "exposure_milli_stops"));
        assert!(!parameter_is_keyframed(&effect, "saturation_percent"));
        assert_eq!(
            clear_keyframes_operation(ClipId(3), effect.id, "exposure_milli_stops"),
            Operation::ClearEffectKeyframes {
                clip: ClipId(3),
                effect: EffectId(8),
                name: "exposure_milli_stops".to_owned(),
            }
        );
    }

    #[test]
    fn primary_correction_readouts_use_human_units() {
        assert_eq!(primary_parameter_label("exposure_milli_stops"), "Exposure");
        assert_eq!(
            primary_parameter_label("contrast_pivot_basis_points"),
            "Pivot"
        );
        assert_eq!(primary_parameter_label("blacks_percent"), "Blacks");
        assert_eq!(primary_parameter_label("saturation_percent"), "Saturation");
        assert_eq!(
            primary_parameter_readout("exposure_milli_stops", 1_250),
            "+1.250 stops"
        );
        assert_eq!(
            primary_parameter_readout("contrast_pivot_basis_points", 5_000),
            "0.5000"
        );
        assert_eq!(primary_parameter_readout("whites_percent", -25), "-25%");
    }

    #[test]
    fn legacy_display_effects_are_visible_but_not_offered_for_new_insertion() {
        for name in ["brightness", "contrast", "saturation"] {
            assert!(!is_effect_insertable(name));
            assert!(is_legacy_display_effect(name));
        }
        assert!(is_effect_insertable("primary_correction"));
        assert!(!is_effect_insertable("look_lut"));
        assert!(!is_effect_insertable("color_grade"));
        assert!(!is_effect_insertable("cube_lut"));
        for name in ["look_lut", "cube_lut"] {
            assert_eq!(
                effect_compatibility_stage(name)
                    .expect("LUT compatibility stage")
                    .issue_code(),
                "legacy_lut_stage"
            );
        }
    }

    #[test]
    fn inspector_hides_reframe_basis_points_only_when_percent_control_exists() {
        const BASIS_ONLY_PARAMETERS: &[EffectParameterDescriptor] = &[EffectParameterDescriptor {
            name: "focus_x_basis_points",
            min: 0,
            max: 10_000,
            neutral: 5_000,
            uniform: EffectUniform::ReframeFocusX,
        }];
        let descriptor = EFFECT_DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.name == "reframe")
            .expect("reframe descriptor");

        assert!(should_render_effect_parameter(
            descriptor,
            "focus_x_percent"
        ));
        assert!(!should_render_effect_parameter(
            descriptor,
            "focus_x_basis_points"
        ));
        assert!(!should_render_effect_parameter(
            descriptor,
            "focus_y_basis_points"
        ));
        assert!(should_render_effect_parameter(
            descriptor,
            "target_aspect_basis_points"
        ));

        let basis_only_descriptor = EffectDescriptor {
            name: "reframe",
            parameters: BASIS_ONLY_PARAMETERS,
        };
        assert!(should_render_effect_parameter(
            &basis_only_descriptor,
            "focus_x_basis_points"
        ));

        let clip = Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(1),
            asset: AssetId(1),
            source_range: TimeCode(0)..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };
        let Operation::AddEffect { effect, .. } = add_effect_operation(&clip, descriptor) else {
            panic!("expected add effect operation");
        };
        assert!(!effect.parameters.contains_key("focus_x_basis_points"));
        assert!(!effect.parameters.contains_key("focus_y_basis_points"));
    }

    #[test]
    fn crop_neutral_add_and_shared_freeze_controls_emit_media_style_ops() {
        let descriptor = EFFECT_DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.name == "crop")
            .unwrap();
        let media = Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(1),
            asset: AssetId(1),
            source_range: TimeCode(0)..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };
        let mut freeze = media.clone();
        freeze.content = ClipContent::Freeze(kinewright_core::FreezeFrame {
            source_frame: TimeCode(12),
        });

        let media_effect = add_effect_operation(&media, descriptor);
        let freeze_effect = add_effect_operation(&freeze, descriptor);
        assert_eq!(media_effect, freeze_effect);
        let Operation::AddEffect { effect, .. } = freeze_effect else {
            panic!("crop control must emit AddEffect");
        };
        assert_eq!(
            effect.parameters,
            BTreeMap::from([
                ("bottom_percent".to_owned(), ParamValue::Integer(0)),
                ("left_percent".to_owned(), ParamValue::Integer(0)),
                ("right_percent".to_owned(), ParamValue::Integer(0)),
                ("top_percent".to_owned(), ParamValue::Integer(0)),
            ])
        );

        let document = Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![freeze],
            }],
            color_context: kinewright_core::ColorContext::default(),
            ..Document::default()
        };
        assert_eq!(
            transition_duration_operations(&document, ClipId(1), "crossfade", 6),
            vec![Operation::AddTransition {
                clip: ClipId(1),
                transition: Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(6),
                },
            }]
        );
    }

    #[test]
    fn audio_controls_route_to_the_linked_audio_member() {
        let link = Some(LinkId(7));
        let document = Document {
            media_pool: vec![
                MediaAsset {
                    remote_locator: None,
                    id: AssetId(1),
                    path: PathBuf::from("picture.mov"),
                    name: "Picture".to_owned(),
                    duration: TimeCode(30),
                    fps: Rational::new(30, 1).expect("valid fps"),
                    kind: MediaKind::Video,
                    resolution: Some((1920, 1080)),
                    source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                    color_description: kinewright_core::ColorDescription::default(),
                    hdr_source_metadata: Vec::new(),
                    assumed_from: None,
                },
                MediaAsset {
                    remote_locator: None,
                    id: AssetId(2),
                    path: PathBuf::from("sound.wav"),
                    name: "Sound".to_owned(),
                    duration: TimeCode(30),
                    fps: Rational::new(30, 1).expect("valid fps"),
                    kind: MediaKind::Audio,
                    resolution: None,
                    source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                    color_description: kinewright_core::ColorDescription::default(),
                    hdr_source_metadata: Vec::new(),
                    assumed_from: None,
                },
            ],
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(ClipId(10), AssetId(1), link)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(ClipId(11), AssetId(2), link)],
                },
            ],
            color_context: kinewright_core::ColorContext::default(),
            ..Document::default()
        };

        let target = audio_target_clip(&document, ClipId(10)).expect("linked audio target");
        assert_eq!(target.id, ClipId(11));
        assert_eq!(
            clip_audio_operation(target.id, -60, 12, 4),
            Operation::SetClipAudio {
                clip: ClipId(11),
                gain_tenth_db: -60,
                fade_in_frames: TimeCode(12),
                fade_out_frames: TimeCode(4),
            }
        );
        assert_eq!(
            audio_target_clip(&document, ClipId(11)).map(|clip| clip.id),
            Some(ClipId(11))
        );
    }

    /// N5 K5: the enable-header toggle on a keyed clip auto-keys — a key at
    /// the playhead clamped into the clip — instead of writing the parked
    /// static the curve shadows. Unkeyed linked members keep the static write.
    #[test]
    fn keyed_enable_header_toggle_auto_keys_at_the_clamped_playhead() {
        fn asset(id: u64, name: &str, kind: MediaKind) -> MediaAsset {
            MediaAsset {
                remote_locator: None,
                id: AssetId(id),
                path: PathBuf::from(name),
                name: name.to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }
        }
        let link = Some(LinkId(7));
        let mut keyed = media_clip(ClipId(10), AssetId(1), link);
        keyed.enabled_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(0),
                value: 1,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            }],
        }));
        let document = Document {
            media_pool: vec![
                asset(1, "picture.mov", MediaKind::Video),
                asset(2, "sound.wav", MediaKind::Audio),
            ],
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![keyed],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(ClipId(11), AssetId(2), link)],
                },
            ],
            ..Document::default()
        };
        let operations = clip_enable_toggle_operations(&document, ClipId(10), false, TimeCode(9));
        assert_eq!(operations.len(), 2);
        assert!(
            matches!(
                &operations[0],
                Operation::SetClipEnabledCurve {
                    clip,
                    curve: Some(curve),
                } if clip == &ClipId(10)
                    && curve
                        .keyframes
                        .iter()
                        .map(|key| (key.at.0, key.value))
                        .collect::<Vec<_>>()
                        == vec![(0, 1), (9, 0)]
            ),
            "keyed member auto-keys: {operations:?}"
        );
        assert_eq!(
            operations[1],
            Operation::SetClipEnabled {
                clip: ClipId(11),
                enabled: false,
            }
        );
        // Outside the clip the key clamps to the last frame, not ±MAX.
        let operations = clip_enable_toggle_operations(&document, ClipId(10), false, TimeCode(999));
        assert!(
            matches!(
                &operations[0],
                Operation::SetClipEnabledCurve {
                    curve: Some(curve),
                    ..
                } if curve.keyframes.iter().any(|key| key.at.0 == 29)
            ),
            "clamped into the clip: {operations:?}"
        );
    }

    /// N5 K5: R16 for the enable sibling — a last-key remove appends the
    /// parked-static write so the removed value survives; a plain Clear or a
    /// row edit sends no static.
    #[test]
    fn enable_header_last_key_remove_writes_the_static() {
        assert_eq!(
            clip_enable_removed_static_operations(ClipId(10), true, Some(0)),
            [Operation::SetClipEnabled {
                clip: ClipId(10),
                enabled: false,
            }]
        );
        assert_eq!(
            clip_enable_removed_static_operations(ClipId(10), true, Some(1)),
            [Operation::SetClipEnabled {
                clip: ClipId(10),
                enabled: true,
            }]
        );
        assert!(
            clip_enable_removed_static_operations(ClipId(10), true, None).is_empty(),
            "the Clear button keeps the parked static"
        );
        assert!(
            clip_enable_removed_static_operations(ClipId(10), false, Some(1)).is_empty(),
            "a row edit is not a remove"
        );
    }

    /// N5 K5: stills offer no audio section — a Freeze over an Image asset,
    /// alone or linked to another still, yields no audio target. A still
    /// linked to a real audio member still routes to that member.
    #[test]
    fn stills_offer_no_audio_target() {
        fn asset(id: u64, name: &str, kind: MediaKind) -> MediaAsset {
            MediaAsset {
                remote_locator: None,
                id: AssetId(id),
                path: PathBuf::from(name),
                name: name.to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }
        }
        fn freeze(id: u64, link: Option<LinkId>) -> Clip {
            let mut clip = media_clip(ClipId(id), AssetId(1), link);
            clip.content = ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode::ZERO,
            });
            clip
        }
        let link = Some(LinkId(9));
        let document = Document {
            media_pool: vec![
                asset(1, "still.png", MediaKind::Image),
                asset(2, "sound.wav", MediaKind::Audio),
            ],
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![freeze(10, link), freeze(11, link)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(ClipId(12), AssetId(2), None)],
                },
            ],
            ..Document::default()
        };
        assert_eq!(audio_target_clip(&document, ClipId(10)), None);
        assert_eq!(audio_target_clip(&document, ClipId(11)), None);
        let mut routed = document.clone();
        routed.tracks[1].clips[0].link = link;
        assert_eq!(
            audio_target_clip(&routed, ClipId(10)).map(|clip| clip.id),
            Some(ClipId(12)),
            "a still linked to audio routes to that member"
        );
        // Two pieces of one picture over sound that was never cut.
        routed.tracks[0].clips[1].timeline_start = TimeCode(30);
        routed.tracks[1].clips[0].source_range = TimeCode(0)..TimeCode(60);
        routed.media_pool[1].duration = TimeCode(60);
        for piece in [ClipId(10), ClipId(11)] {
            assert_eq!(
                audio_target_clip(&routed, piece).map(|clip| clip.id),
                Some(ClipId(12)),
                "each piece adjusts the sound playing under it"
            );
        }
        // Sound that has moved away is no longer this piece's sound.
        routed.tracks[1].clips[0].timeline_start = TimeCode(500);
        assert_eq!(audio_target_clip(&routed, ClipId(10)), None);
    }

    /// N5 K5: Reset on a fitted still keeps the baked fit — the scale triple
    /// is untouched — and neutralizes everything else; a media clip resets
    /// every rendered static.
    #[test]
    fn motion_reset_on_a_fitted_still_keeps_the_baked_fit() {
        const FIT: [&str; 3] = [
            "scale_x_percent",
            "scale_y_percent",
            "scale_fine_hundredths",
        ];
        let descriptor =
            kinewright_core::effect_descriptor("transform").expect("transform descriptor");
        let fitted = motion_reset_operations(ClipId(10), EffectId(1), &descriptor, true);
        assert!(
            fitted.iter().all(|operation| !matches!(
                operation,
                Operation::SetEffectParam { name, .. } if FIT.contains(&name.as_str())
            )),
            "fit triple untouched: {fitted:?}"
        );
        assert!(
            fitted.contains(&Operation::SetEffectParam {
                clip: ClipId(10),
                effect: EffectId(1),
                name: "rotation_centidegrees".to_owned(),
                value: ParamValue::Integer(0),
            }),
            "the rest neutralizes: {fitted:?}"
        );
        assert!(fitted.contains(&Operation::SetEffectEnabled {
            clip: ClipId(10),
            effect: EffectId(1),
            enabled: true,
        }));
        let full = motion_reset_operations(ClipId(10), EffectId(1), &descriptor, false);
        assert!(
            full.iter().any(|operation| matches!(
                operation,
                Operation::SetEffectParam {
                    name,
                    value: ParamValue::Integer(100),
                    ..
                } if name == "scale_x_percent"
            )),
            "a media clip resets fully: {full:?}"
        );
    }

    /// N5 K6 (M1): the clip-local playhead subtracts the clip's timeline start —
    /// one pure definition for the media/freeze/title inspectors, so a dropped
    /// subtrahend fails here instead of drifting one surface.
    #[test]
    fn clip_playhead_local_subtracts_the_clip_start() {
        let mut clip = media_clip(ClipId(10), kinewright_core::AssetId(1), None);
        clip.timeline_start = TimeCode(100);
        assert_eq!(clip_playhead_local(&clip, TimeCode(109)), 9);
        assert_eq!(clip_playhead_local(&clip, TimeCode(95)), -5);
        clip.timeline_start = TimeCode::ZERO;
        assert_eq!(clip_playhead_local(&clip, TimeCode(7)), 7);
    }

    /// N5.1 L5: MOTION is a picture section — a clip placed on an audio TRACK
    /// shows no cards and no `+ Transform` row, whatever its asset kind. A
    /// video-track clip and an unplaced clip keep the section.
    #[test]
    fn audio_track_clips_show_no_motion_section() {
        let document = Document {
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(ClipId(10), AssetId(1), None)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(ClipId(11), AssetId(1), None)],
                },
            ],
            ..Document::default()
        };
        assert!(!clip_shows_motion(
            &document,
            &document.tracks[1].clips[0].clone()
        ));
        assert!(clip_shows_motion(
            &document,
            &document.tracks[0].clips[0].clone()
        ));
        assert!(
            clip_shows_motion(&document, &media_clip(ClipId(99), AssetId(1), None)),
            "an unplaced clip keeps the section (fail-open)"
        );
    }

    /// N5 K6 (survivor): the still-fit predicate is exactly Freeze-over-Image —
    /// a video hold-frame, a media clip, and a missing asset keep full Reset.
    #[test]
    fn still_fit_predicate_is_freeze_over_image_only() {
        fn asset(id: u64, kind: MediaKind) -> MediaAsset {
            MediaAsset {
                remote_locator: None,
                id: AssetId(id),
                path: PathBuf::from("a"),
                name: "a".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }
        }
        fn freeze(id: u64, asset: AssetId) -> Clip {
            let mut clip = media_clip(ClipId(id), asset, None);
            clip.content = ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode::ZERO,
            });
            clip
        }
        let document = Document {
            media_pool: vec![asset(1, MediaKind::Image), asset(2, MediaKind::Video)],
            ..Document::default()
        };
        assert!(clip_keeps_still_fit(&document, &freeze(10, AssetId(1))));
        assert!(
            !clip_keeps_still_fit(&document, &freeze(11, AssetId(2))),
            "a video hold-frame resets fully"
        );
        assert!(
            !clip_keeps_still_fit(
                &document,
                &media_clip(ClipId(12), kinewright_core::AssetId(1), None)
            ),
            "a media clip resets fully"
        );
        assert!(
            !clip_keeps_still_fit(&document, &freeze(13, AssetId(999))),
            "a missing asset resets fully"
        );
    }

    /// N5 K6 (survivor): the auto-key clamp has a floor, not just a ceiling —
    /// a negative playhead keys frame 0.
    #[test]
    fn keyed_enable_toggle_clamps_a_negative_playhead_to_zero() {
        let mut keyed = media_clip(ClipId(10), kinewright_core::AssetId(1), None);
        keyed.enabled_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: Vec::new(),
        }));
        let document = Document {
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from("picture.mov"),
                name: "Picture".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![keyed],
            }],
            ..Document::default()
        };
        let operations = clip_enable_toggle_operations(&document, ClipId(10), true, TimeCode(-5));
        assert!(
            matches!(
                operations.as_slice(),
                [Operation::SetClipEnabledCurve {
                    curve: Some(curve),
                    ..
                }] if curve.keyframes.as_slice()
                    == [Keyframe {
                        at: TimeCode(0),
                        value: 1,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }]
            ),
            "keys frame 0: {operations:?}"
        );
    }

    /// N5.1 L5: per-parameter Reset on a still's baked-fit params keeps the
    /// fit — the fit triple's reset writes nothing; other params still
    /// neutralize to their descriptor neutral.
    #[test]
    fn per_param_reset_on_a_fitted_still_keeps_the_fit() {
        fn press_param_reset(name: &str) -> Vec<Operation> {
            let descriptor = EFFECT_DESCRIPTORS
                .iter()
                .find(|descriptor| descriptor.name == "transform")
                .expect("the transform descriptor");
            let parameter = descriptor
                .parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap_or_else(|| panic!("{name} is a transform param"));
            let effect = Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "transform".to_owned(),
                parameters: BTreeMap::from([
                    ("scale_x_percent".to_owned(), ParamValue::Integer(150)),
                    ("rotation_centidegrees".to_owned(), ParamValue::Integer(900)),
                ]),
                keyframes: BTreeMap::new(),
            };
            let clip = media_clip(ClipId(2), AssetId(1), None);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            press_recorded("motion_reset_param", |events, time| {
                let mut pending = InspectorEdits::default();
                let _ = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(400.0, 400.0),
                        )),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let _ = crate::mixer_ui::take_strip_rects();
                        motion_param_row(
                            ui,
                            clip.id,
                            &effect,
                            parameter,
                            TimeCode(9),
                            TimeCode(30),
                            true,
                            &mut pending,
                        );
                    },
                );
                (crate::mixer_ui::take_strip_rects(), pending)
            })
            .operations()
            .to_vec()
        }

        assert!(
            press_param_reset("scale_x_percent").is_empty(),
            "the fitted still's fit triple keeps its baked scale"
        );
        assert_eq!(
            press_param_reset("rotation_centidegrees"),
            [Operation::SetEffectParam {
                clip: ClipId(2),
                effect: EffectId(1),
                name: "rotation_centidegrees".to_owned(),
                value: ParamValue::Integer(0),
            }]
        );
    }

    /// N5.1 (`K5_reset` survivor): card Reset on a fitted still keeps the fit
    /// through the real card — pressing Reset effect writes no fit-triple
    /// op while the rest neutralizes. Kills a `keep_fit` forced false at
    /// the card call site.
    #[test]
    fn card_reset_on_a_fitted_still_keeps_the_fit() {
        let clip = media_clip(ClipId(2), AssetId(1), None);
        let effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([
                ("scale_x_percent".to_owned(), ParamValue::Integer(150)),
                ("rotation_centidegrees".to_owned(), ParamValue::Integer(900)),
            ]),
            keyframes: BTreeMap::new(),
        };
        let pressed =
            motion_press_keep_fit(&clip, &effect, 9, TimeCode(30), true, "motion_reset_effect");
        let operations = pressed.operations().to_vec();
        assert!(
            operations.iter().all(|operation| !matches!(
                operation,
                Operation::SetEffectParam { name, .. }
                    if STILL_FIT_PARAMETERS.contains(&name.as_str())
            )),
            "the fit triple keeps its baked scale: {operations:?}"
        );
        assert!(
            operations.contains(&Operation::SetEffectParam {
                clip: ClipId(2),
                effect: EffectId(1),
                name: "rotation_centidegrees".to_owned(),
                value: ParamValue::Integer(0),
            }),
            "the rest neutralizes: {operations:?}"
        );
    }

    /// N5 K6 (survivor): `keep_fit` narrows only the transform fit triple — an
    /// opacity card on a still still neutralizes its own static.
    #[test]
    fn motion_reset_keep_fit_leaves_non_transform_cards_alone() {
        let descriptor = kinewright_core::effect_descriptor("opacity").expect("opacity descriptor");
        let operations = motion_reset_operations(ClipId(10), EffectId(2), &descriptor, true);
        assert!(
            operations.iter().any(|operation| matches!(
                operation,
                Operation::SetEffectParam { name, .. } if name == "percent"
            )),
            "opacity still neutralizes: {operations:?}"
        );
    }

    #[test]
    fn gain_slider_boundaries_round_trip_through_tenth_decibels() {
        for value in [-600, 120] {
            assert_eq!(db_to_tenth_db(tenth_db_to_db(value)), value);
        }
    }

    /// CC3 §7 makes both nodes first-class inserts, and CC3 §2.4 makes an
    /// omitted parameter resolve to its neutral: a fresh node therefore carries
    /// no parameters at all rather than 13 or 133 redundant neutrals.
    #[test]
    fn colour_nodes_insert_with_no_parameters_and_legacy_effects_stay_excluded() {
        assert!(is_effect_insertable("color_wheels"));
        assert!(is_effect_insertable("color_curves"));
        assert!(!is_effect_insertable("color_grade"));
        assert!(!is_effect_insertable("cube_lut"));
        for name in ["brightness", "contrast", "saturation"] {
            assert!(!is_effect_insertable(name));
        }

        let clip = media_clip(ClipId(10), kinewright_core::AssetId(1), None);
        for (name, parameter_count) in [
            ("color_wheels", 13 + kinewright_core::MATTE_PARAMETER_COUNT),
            ("color_curves", 133 + kinewright_core::MATTE_PARAMETER_COUNT),
        ] {
            let descriptor = kinewright_core::effect_descriptor(name).expect("CC3 descriptor");
            assert_eq!(descriptor.parameters.len(), parameter_count);
            let Operation::InsertEffect { effect, .. } = add_effect_operation(&clip, &descriptor)
            else {
                panic!("{name} must emit InsertEffect");
            };
            assert_eq!(effect.name, name);
            assert!(
                effect.parameters.is_empty(),
                "{name} must insert at neutral by omission"
            );
            // The raw integers never reach the generic slider loop.
            for parameter in descriptor.parameters {
                assert!(!should_render_effect_parameter(&descriptor, parameter.name));
            }
        }
    }

    /// CC3 §5: a node reset is one `SetEffectParam` per descriptor parameter at
    /// its neutral plus a `ClearEffectKeyframes` for each automated one, in one
    /// batch and therefore one undo entry. `bypass` is an ordinary parameter and
    /// resets to `0` with everything else.
    ///
    /// CC5 §5 widens it: a matte-capable node's reset resets its matte too. The
    /// matte parameters this node never stored already resolve to their
    /// neutrals (CC5 §2.2), so the batch is the 13 CC3 controls and no matte
    /// write at all — resetting a CC4-era node must not grow its JSON by 47
    /// entries.
    #[test]
    fn a_wheels_reset_writes_every_neutral_and_clears_automation() {
        let descriptor = kinewright_core::effect_descriptor("color_wheels").expect("descriptor");
        let effect = keyframed_effect("color_wheels", "gain_red_thousandths", 1_800);
        let reset = color_node_reset_operations(ClipId(3), &effect, &descriptor);

        let sets: Vec<&Operation> = reset
            .iter()
            .filter(|operation| matches!(operation, Operation::SetEffectParam { .. }))
            .collect();
        assert_eq!(sets.len(), 13, "the 13 CC3 controls, and nothing else");
        assert_eq!(reset.len(), 14);
        assert!(
            !sets.iter().any(|operation| matches!(
                operation,
                Operation::SetEffectParam { name, .. } if is_matte_parameter(name)
            )),
            "a node with no stored matte needs no matte write"
        );
        for (operation, parameter) in sets.iter().zip(
            descriptor
                .parameters
                .iter()
                .filter(|parameter| !is_matte_parameter(parameter.name)),
        ) {
            assert_eq!(
                **operation,
                Operation::SetEffectParam {
                    clip: ClipId(3),
                    effect: EffectId(8),
                    name: parameter.name.to_owned(),
                    value: ParamValue::Integer(parameter.neutral),
                }
            );
        }
        assert!(reset.contains(&Operation::SetEffectParam {
            clip: ClipId(3),
            effect: EffectId(8),
            name: COLOR_NODE_BYPASS_PARAMETER.to_owned(),
            value: ParamValue::Integer(0),
        }));
        assert!(reset.contains(&Operation::ClearEffectKeyframes {
            clip: ClipId(3),
            effect: EffectId(8),
            name: "gain_red_thousandths".to_owned(),
        }));
    }

    /// Double-clicking one ball resets only that wheel's four controls.
    #[test]
    fn a_wheel_reset_touches_only_its_own_four_controls() {
        let effect = keyframed_effect("color_wheels", "lift_red_basis_points", 900);
        let reset = wheel_reset_operations(ClipId(3), &effect, ColorWheelControl::Lift);
        assert_eq!(reset.len(), 5);
        for channel in ColorWheelChannel::ALL {
            assert!(reset.contains(&Operation::SetEffectParam {
                clip: ClipId(3),
                effect: EffectId(8),
                name: ColorWheelControl::Lift.parameter_name(channel).to_owned(),
                value: ParamValue::Integer(0),
            }));
        }
        assert!(reset.contains(&Operation::ClearEffectKeyframes {
            clip: ClipId(3),
            effect: EffectId(8),
            name: "lift_red_basis_points".to_owned(),
        }));
        assert!(
            wheel_reset_operations(ClipId(3), &effect, ColorWheelControl::Gain)
                .iter()
                .all(|operation| !format!("{operation:?}").contains("lift_"))
        );
    }

    /// CC3 §5: a curve reset is the node reset restricted to one curve's 33
    /// parameters.
    #[test]
    fn a_curve_reset_covers_exactly_its_thirty_three_parameters() {
        let effect = keyframed_effect("color_curves", "master_y1", 8_000);
        let reset = curve_reset_operations(ClipId(3), &effect, ColorCurveChannel::Master);
        let sets: Vec<&Operation> = reset
            .iter()
            .filter(|operation| matches!(operation, Operation::SetEffectParam { .. }))
            .collect();
        assert_eq!(sets.len(), 33);
        assert_eq!(reset.len(), 34);
        for operation in &reset {
            let name = match operation {
                Operation::SetEffectParam { name, .. }
                | Operation::ClearEffectKeyframes { name, .. } => name.clone(),
                other => panic!("unexpected reset operation {other:?}"),
            };
            assert!(
                name.starts_with("master_"),
                "{name} is not a master control"
            );
        }
        // The neutrals are the structural identity: (0, 0) and (10000, 10000).
        assert!(reset.contains(&Operation::SetEffectParam {
            clip: ClipId(3),
            effect: EffectId(8),
            name: "master_x0".to_owned(),
            value: ParamValue::Integer(0),
        }));
        assert!(reset.contains(&Operation::SetEffectParam {
            clip: ClipId(3),
            effect: EffectId(8),
            name: "master_x1".to_owned(),
            value: ParamValue::Integer(10_000),
        }));
        assert!(reset.contains(&Operation::SetEffectParam {
            clip: ClipId(3),
            effect: EffectId(8),
            name: "master_point_count".to_owned(),
            value: ParamValue::Integer(2),
        }));
    }

    /// CC3 §2.4: an edit writes `{curve}_point_count` and the coordinates of the
    /// active points only. Nothing at index `>= point_count` is touched.
    #[test]
    fn a_curve_edit_writes_point_count_and_only_the_active_points() {
        let operations = curve_edit_operations(
            ClipId(10),
            EffectId(4),
            ColorCurveChannel::Master,
            &[(0, 0), (10_000, 10_000)],
            &[(0, 0), (5_000, 6_000), (10_000, 10_000)],
        );
        let written: Vec<(String, i64)> = operations
            .iter()
            .map(|operation| match operation {
                Operation::SetEffectParam { name, value, .. } => {
                    let ParamValue::Integer(value) = value else {
                        panic!("curves are integer-only");
                    };
                    (name.clone(), *value)
                }
                other => panic!("unexpected curve operation {other:?}"),
            })
            .collect();
        assert_eq!(
            written,
            vec![
                ("master_x0".to_owned(), 0),
                ("master_y0".to_owned(), 0),
                ("master_x1".to_owned(), 5_000),
                ("master_y1".to_owned(), 6_000),
                ("master_x2".to_owned(), 10_000),
                ("master_y2".to_owned(), 10_000),
                ("master_point_count".to_owned(), 3),
            ]
        );
        for index in 3..16 {
            let inactive = format!("master_x{index}");
            assert!(
                written.iter().all(|(name, _)| name != &inactive),
                "{inactive} must stay omitted so its neutral resolves"
            );
        }
    }

    /// Core validates every `SetEffectParam` against the document the change
    /// would produce, so a batch whose *intermediate* state has a non-increasing
    /// `x` is rejected even when its start and end states are legal. Every edit
    /// the widget can produce must therefore apply cleanly.
    #[test]
    fn every_curve_edit_batch_is_accepted_by_core_in_order() {
        let mut document = curves_document();
        let mut points = vec![(0, 0), (10_000, 10_000)];
        for next in [
            // Add a point: later coordinates move left, so writes run ascending.
            vec![(0, 0), (5_000, 6_000), (10_000, 10_000)],
            // Drag it left, then right, inside its neighbours.
            vec![(0, 0), (2_000, 6_000), (10_000, 10_000)],
            vec![(0, 0), (7_000, 6_000), (10_000, 10_000)],
            vec![(0, 0), (7_000, 6_000), (8_000, 9_000), (10_000, 10_000)],
            vec![(0, 0), (8_000, 9_000), (10_000, 10_000)],
            // A mixed edit moves points in both directions at once.
            vec![(0, 0), (3_000, 1_000), (12_000, 12_000)],
            vec![(-2_000, -2_000), (10_000, 10_000)],
        ] {
            let operations = curve_edit_operations(
                ClipId(10),
                EffectId(4),
                ColorCurveChannel::Master,
                &points,
                &next,
            );
            kinewright_core::apply_batch(&mut document, &operations)
                .unwrap_or_else(|error| panic!("core rejected {next:?}: {error}"));
            let effect = &document.tracks[0].clips[0].effects[0];
            assert_eq!(ResolvedCurves::from_effect(effect).master.points, next);
            points = next;
        }
    }

    /// Stored states a user can reach through the curve editor, each legal on
    /// its own but hostile to a descriptor-ordered reset.
    fn adversarial_curve_states() -> Vec<(&'static str, Vec<(i32, i32)>)> {
        let mut sixteen = Vec::new();
        for index in 0..16 {
            let x = -2_000 + index * 500;
            sixteen.push((x, x));
        }
        vec![
            ("negative pair", vec![(-2_000, -1_000), (-1_000, 500)]),
            ("far right", vec![(9_000, 9_000), (11_000, 11_500)]),
            (
                "far right, three points",
                vec![(9_000, 0), (11_000, 5_000), (12_000, 12_000)],
            ),
            ("reversed pair", vec![(-2_000, 4_000), (12_000, 1_000)]),
            ("sixteen points", sixteen),
        ]
    }

    /// Install a stored point list directly, bypassing the editor, so the reset
    /// is exercised against states the widget can reach but the batch builder
    /// has never seen produced.
    fn store_curve(document: &mut Document, curve: ColorCurveChannel, points: &[(i32, i32)]) {
        let effect = &mut document.tracks[0].clips[0].effects[0];
        effect.parameters.insert(
            curve.point_count_parameter().to_owned(),
            ParamValue::Integer(i64::try_from(points.len()).expect("a point count fits in i64")),
        );
        for (index, (x, y)) in points.iter().enumerate() {
            let x_name = curve.x_parameter(index).expect("an active x parameter");
            let y_name = curve.y_parameter(index).expect("an active y parameter");
            effect
                .parameters
                .insert(x_name.to_owned(), ParamValue::Integer(i64::from(*x)));
            effect
                .parameters
                .insert(y_name.to_owned(), ParamValue::Integer(i64::from(*y)));
        }
    }

    /// Core validates the strictly-increasing-`x` rule against every
    /// intermediate document, so descriptor order - `point_count`, `x0`, `y0`,
    /// `x1`, ... - is *not* a legal reset order: from a stored
    /// `x0 = -2000, x1 = -1000` the very first write crosses and `apply_batch`
    /// discards the whole reset without a visible failure.
    #[test]
    fn a_curve_reset_is_accepted_from_every_adversarial_stored_state() {
        for (label, stored) in adversarial_curve_states() {
            let mut document = curves_document();
            store_curve(&mut document, ColorCurveChannel::Master, &stored);
            document
                .validate()
                .unwrap_or_else(|error| panic!("{label} must be a legal stored state: {error}"));

            let effect = document.tracks[0].clips[0].effects[0].clone();
            let reset = curve_reset_operations(ClipId(10), &effect, ColorCurveChannel::Master);
            kinewright_core::apply_batch(&mut document, &reset)
                .unwrap_or_else(|error| panic!("core rejected the {label} reset: {error}"));

            let effect = &document.tracks[0].clips[0].effects[0];
            let resolved = ResolvedCurves::from_effect(effect);
            assert!(
                resolved.master.is_structural_identity(),
                "the {label} reset must restore (0, 0) and (10000, 10000)",
            );
            assert!(!resolved.master.truncated);
            for parameter in ColorCurveChannel::Master.parameters() {
                assert_eq!(
                    effect.parameters.get(parameter.name),
                    Some(&ParamValue::Integer(parameter.neutral)),
                    "{} must end at its neutral after the {label} reset",
                    parameter.name,
                );
            }
        }
    }

    /// The regression the ordering fix exists for: writing the same neutrals in
    /// descriptor order is rejected, so a reset that did so would be silently
    /// discarded by `apply_batch`.
    #[test]
    fn a_descriptor_ordered_curve_reset_would_be_rejected() {
        let mut document = curves_document();
        store_curve(
            &mut document,
            ColorCurveChannel::Master,
            &[(-2_000, -1_000), (-1_000, 500)],
        );
        let descriptor_order: Vec<Operation> = ColorCurveChannel::Master
            .parameters()
            .iter()
            .map(|parameter| {
                effect_param_operation(ClipId(10), EffectId(4), parameter.name, parameter.neutral)
            })
            .collect();
        let error = kinewright_core::apply_batch(&mut document.clone(), &descriptor_order)
            .expect_err("descriptor order must cross x0 over x1");
        assert!(
            format!("{error}").contains("strictly increasing"),
            "unexpected rejection: {error}"
        );
    }

    /// The whole-node reset covers all four curves plus the node-owned
    /// `bypass`, and must be accepted from the same hostile stored states.
    #[test]
    fn a_whole_node_curves_reset_is_accepted_from_every_adversarial_stored_state() {
        let descriptor = kinewright_core::effect_descriptor("color_curves").expect("descriptor");
        for (label, stored) in adversarial_curve_states() {
            let mut document = curves_document();
            for curve in ColorCurveChannel::ALL {
                store_curve(&mut document, curve, &stored);
            }
            document.tracks[0].clips[0].effects[0].parameters.insert(
                COLOR_NODE_BYPASS_PARAMETER.to_owned(),
                ParamValue::Integer(1),
            );
            document
                .validate()
                .unwrap_or_else(|error| panic!("{label} must be a legal stored state: {error}"));

            let effect = document.tracks[0].clips[0].effects[0].clone();
            let reset = color_node_reset_operations(ClipId(10), &effect, &descriptor);
            kinewright_core::apply_batch(&mut document, &reset)
                .unwrap_or_else(|error| panic!("core rejected the {label} node reset: {error}"));

            let effect = &document.tracks[0].clips[0].effects[0];
            let resolved = ResolvedCurves::from_effect(effect);
            assert!(resolved.is_neutral(), "the {label} node reset must be flat");
            assert!(
                !resolved.bypass(),
                "the {label} node reset must clear bypass"
            );
            for parameter in descriptor.parameters {
                assert_eq!(
                    effect
                        .integer_parameter_at(parameter.name, TimeCode::ZERO)
                        .unwrap_or(parameter.neutral),
                    parameter.neutral,
                    "{} must resolve to its neutral after the {label} node reset",
                    parameter.name,
                );
                if is_matte_parameter(parameter.name) {
                    assert!(
                        !effect.parameters.contains_key(parameter.name),
                        "{} was never stored, so the reset must not store it",
                        parameter.name,
                    );
                } else {
                    assert_eq!(
                        effect.parameters.get(parameter.name),
                        Some(&ParamValue::Integer(parameter.neutral)),
                        "{} must end at its neutral after the {label} node reset",
                        parameter.name,
                    );
                }
            }
        }
    }

    /// The descending branch writes `{curve}_point_count` before the points, so
    /// it must never grow the active prefix: growing it would expose the
    /// colliding `(10000, 10000)` neutrals of the points still unwritten. This
    /// edit satisfies the coordinate half of the test - every shared point moves
    /// right - and would be rejected without the length guard.
    #[test]
    fn a_growing_curve_edit_never_takes_the_count_first_branch() {
        let mut document = curves_document();
        let current = [(0, 0), (11_000, 11_000)];
        let next = [(0, 0), (11_500, 11_500), (11_800, 11_800)];
        kinewright_core::apply_batch(
            &mut document,
            &curve_edit_operations(
                ClipId(10),
                EffectId(4),
                ColorCurveChannel::Master,
                &[(0, 0), (10_000, 10_000)],
                &current,
            ),
        )
        .expect("the setup edit must apply");

        let operations = curve_edit_operations(
            ClipId(10),
            EffectId(4),
            ColorCurveChannel::Master,
            &current,
            &next,
        );
        let first_count = operations
            .iter()
            .find_map(|operation| match operation {
                Operation::SetEffectParam { name, value, .. } if name == "master_point_count" => {
                    Some(value.clone())
                }
                _ => None,
            })
            .expect("a curve edit always writes its point count");
        assert_eq!(
            first_count,
            ParamValue::Integer(2),
            "a growing edit must shrink the prefix first, never grow it"
        );
        kinewright_core::apply_batch(&mut document, &operations)
            .expect("core must accept a growing edit past white");
        assert_eq!(
            ResolvedCurves::from_effect(&document.tracks[0].clips[0].effects[0])
                .master
                .points,
            next.to_vec()
        );
    }

    /// CC3 §7 requires an indicator per keyframed control, not per keyframed
    /// control of the selected curve. Automation on the red curve stays visible
    /// while the master curve is on screen.
    #[test]
    fn keyframe_badges_cover_every_curve_and_the_node_bypass() {
        let mut effect = keyframed_effect("color_curves", "master_y1", 8_000);
        for name in ["red_x1", "red_point_count", "blue_y0"] {
            effect.keyframes.insert(
                name.to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value: 2,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            );
        }
        effect.keyframes.insert(
            COLOR_NODE_BYPASS_PARAMETER.to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        assert_eq!(
            color_curve_keyframe_groups(&effect),
            vec![
                ("Master", vec!["master_y1"]),
                ("Red", vec!["red_point_count", "red_x1"]),
                ("Blue", vec!["blue_y0"]),
                ("Node", vec![COLOR_NODE_BYPASS_PARAMETER]),
            ]
        );
        assert!(
            color_curve_keyframe_groups(&Effect {
                keyframes: BTreeMap::new(),
                ..effect
            })
            .is_empty(),
            "a node with no automation shows no badges"
        );
    }

    /// CC3 §7: the card reports `curve_truncated_by_automation` even when the
    /// only automation is the node-owned `bypass`. `bypass` is not curve-owned,
    /// so a scan built from curve keyframes alone would only ever look at frame
    /// zero, where this node is still bypassed.
    #[test]
    fn a_keyframed_bypass_is_part_of_the_truncation_scan() {
        let mut effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(4),
            name: "color_curves".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::from([(
                "master_point_count".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value: 16,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            )]),
        };
        effect.keyframes.insert(
            COLOR_NODE_BYPASS_PARAMETER.to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![
                    Keyframe {
                        at: TimeCode::ZERO,
                        value: 1,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(10),
                        value: 0,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        assert_eq!(
            automation_truncated_curves(&effect),
            vec![ColorCurveChannel::Master],
            "frame 10 releases the bypass and must be scanned"
        );
    }

    /// CC3 §7: a drag applies one batch per frame under a stable gesture key so
    /// the preview stays live and the whole gesture is one undo entry. A
    /// discrete edit never carries a key.
    #[test]
    fn wheel_and_curve_gestures_coalesce_under_their_own_keys() {
        assert_eq!(
            wheels_coalesce_key(ClipId(3), EffectId(8), ColorWheelControl::Lift),
            "wheels:3:8:lift"
        );
        assert_eq!(
            wheels_coalesce_key(ClipId(3), EffectId(8), ColorWheelControl::Gain),
            "wheels:3:8:gain"
        );
        assert_eq!(
            curves_coalesce_key(ClipId(3), EffectId(8), ColorCurveChannel::Red),
            "curves:3:8:red"
        );
        assert_ne!(
            wheels_coalesce_key(ClipId(3), EffectId(8), ColorWheelControl::Lift),
            wheels_coalesce_key(ClipId(3), EffectId(9), ColorWheelControl::Lift),
            "two nodes on one clip must never merge into one undo entry"
        );

        let effect = keyframed_effect("color_wheels", "gain_red_thousandths", 1_800);
        let mut edits = InspectorEdits::default();
        for (frame, value) in [1_100, 1_200, 1_300].into_iter().enumerate() {
            let response = ColorWheelResponse {
                changes: vec![(ColorWheelChannel::Red, value)],
                live: true,
                gesture_started: frame == 0,
                reset: false,
            };
            apply_wheel_response(
                ClipId(3),
                &effect,
                ColorWheelControl::Gain,
                &response,
                &mut edits,
            );
        }
        assert_eq!(edits.operations().len(), 3);
        assert_eq!(edits.coalesce_key(), Some("wheels:3:8:gain"));
        assert!(edits.gesture_started);

        // A double-click reset in the same frame drops the key: it is discrete.
        apply_wheel_response(
            ClipId(3),
            &effect,
            ColorWheelControl::Gain,
            &ColorWheelResponse {
                reset: true,
                ..ColorWheelResponse::default()
            },
            &mut edits,
        );
        assert_eq!(edits.coalesce_key(), None);

        // A click that adds a curve point is discrete; a point drag is live.
        let curves = keyframed_effect("color_curves", "master_y1", 8_000);
        let mut click = InspectorEdits::default();
        apply_curve_response(
            ClipId(3),
            &curves,
            ColorCurveChannel::Master,
            &[(0, 0), (10_000, 10_000)],
            &CurveEditorResponse {
                points: Some(vec![(0, 0), (5_000, 6_000), (10_000, 10_000)]),
                ..CurveEditorResponse::default()
            },
            &mut click,
        );
        assert_eq!(click.operations().len(), 7);
        assert_eq!(click.coalesce_key(), None);
        assert!(!click.gesture_started);

        let mut drag = InspectorEdits::default();
        for (frame, x) in [4_000, 4_500, 5_000].into_iter().enumerate() {
            apply_curve_response(
                ClipId(3),
                &curves,
                ColorCurveChannel::Master,
                &[(0, 0), (3_000, 6_000), (10_000, 10_000)],
                &CurveEditorResponse {
                    points: Some(vec![(0, 0), (x, 6_000), (10_000, 10_000)]),
                    live: true,
                    gesture_started: frame == 0,
                    reset: false,
                },
                &mut drag,
            );
        }
        assert_eq!(drag.coalesce_key(), Some("curves:3:8:master"));
        assert!(drag.gesture_started);
        assert_eq!(drag.operations().len(), 21);
    }

    /// CC3 §5: bypass is an ordinary integer parameter set with one
    /// `SetEffectParam`, never a UI-only flag and never a node removal.
    #[test]
    fn the_bypass_toggle_emits_exactly_one_set_effect_param() {
        let mut edits = InspectorEdits::default();
        edits.push(effect_param_operation(
            ClipId(3),
            EffectId(8),
            COLOR_NODE_BYPASS_PARAMETER,
            1,
        ));
        assert_eq!(edits.operations().len(), 1);
        assert_eq!(edits.coalesce_key(), None);
        assert_eq!(
            edits.operations()[0],
            Operation::SetEffectParam {
                clip: ClipId(3),
                effect: EffectId(8),
                name: "bypass".to_owned(),
                value: ParamValue::Integer(1),
            }
        );

        let mut effect = keyframed_effect("color_wheels", "gain_red_thousandths", 1_800);
        assert_eq!(bypass_token(&effect), 0, "an omitted bypass resolves to 0");
        effect
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        assert_eq!(bypass_token(&effect), 1);
        assert_eq!(
            color_node_inactive_reason(&effect),
            Some(kinewright_core::ColorNodeInactiveReason::Bypassed)
        );
    }

    /// CC3 §7: the card reports `curve_truncated_by_automation` when keyframe
    /// evaluation leaves a curve without strictly increasing `x` (CC3 §3.4).
    #[test]
    fn automation_that_crosses_points_is_reported_as_truncation() {
        let mut effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(4),
            name: "color_curves".to_owned(),
            parameters: BTreeMap::from([
                ("master_point_count".to_owned(), ParamValue::Integer(3)),
                ("master_x1".to_owned(), ParamValue::Integer(5_000)),
                ("master_y1".to_owned(), ParamValue::Integer(6_000)),
                ("master_x2".to_owned(), ParamValue::Integer(10_000)),
                ("master_y2".to_owned(), ParamValue::Integer(10_000)),
            ]),
            keyframes: BTreeMap::new(),
        };
        assert!(automation_truncated_curves(&effect).is_empty());

        effect.keyframes.insert(
            "master_x1".to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![
                    Keyframe {
                        at: TimeCode::ZERO,
                        value: 5_000,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(5),
                        value: 11_000,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        assert_eq!(
            automation_truncated_curves(&effect),
            vec![ColorCurveChannel::Master]
        );

        // A bypassed node is the exact identity, so it reports nothing.
        effect
            .parameters
            .insert("bypass".to_owned(), ParamValue::Integer(1));
        assert!(automation_truncated_curves(&effect).is_empty());
    }

    /// The ball reads the stored integers, not a cached float, and badges the
    /// controls automation drives.
    #[test]
    fn a_wheel_reads_its_stored_integers_and_keyframe_state() {
        let mut effect = keyframed_effect("color_wheels", "gain_red_thousandths", 1_800);
        effect.parameters.insert(
            "gain_master_thousandths".to_owned(),
            ParamValue::Integer(1_400),
        );
        effect
            .parameters
            .insert("gain_red_thousandths".to_owned(), ParamValue::Integer(900));
        let params = ColorWheelsParams::from_effect(&effect);
        let state = wheel_state(&effect, params, ColorWheelControl::Gain);
        assert_eq!(state.values.master, 1_400);
        assert_eq!(state.values.red, 900);
        assert_eq!(state.values.green, 1_000);
        assert_eq!(state.keyframed, [false, true, false, false]);

        let lift = wheel_state(&effect, params, ColorWheelControl::Lift);
        assert_eq!(lift.values.master, 0);
        assert_eq!(lift.keyframed, [false; 4]);
    }

    fn keyframed_effect(name: &str, parameter: &str, value: i64) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(8),
            name: name.to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::from([(
                parameter.to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            )]),
        }
    }

    /// A one-clip document carrying an all-neutral `color_curves` node.
    fn curves_document() -> Document {
        let mut clip = media_clip(ClipId(10), kinewright_core::AssetId(1), None);
        clip.effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(4),
            name: "color_curves".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        }];
        Document {
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from("picture.mov"),
                name: "Picture".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            }],
            color_context: kinewright_core::ColorContext::default(),
            duration: TimeCode(30),
            ..Document::default()
        }
    }

    pub(super) fn media_clip(id: ClipId, asset: AssetId, link: Option<LinkId>) -> Clip {
        Clip {
            enabled: true,
            enabled_curve: None,
            id,
            asset,
            source_range: TimeCode(0)..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        }
    }

    fn colour_effect(id: u64, name: &str) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: name.to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        }
    }

    fn lut_effect(id: u64, name: &str, asset: u64, mix: Option<i64>) -> Effect {
        let mut parameters = BTreeMap::from([(
            LUT_ASSET_ID_PARAMETER.to_owned(),
            ParamValue::Integer(i64::try_from(asset).expect("fixture id")),
        )]);
        if let Some(mix) = mix {
            parameters.insert(LUT_MIX_PARAMETER.to_owned(), ParamValue::Integer(mix));
        }
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: name.to_owned(),
            parameters,
            keyframes: BTreeMap::new(),
        }
    }

    fn look_clip(effects: Vec<Effect>) -> Clip {
        let mut clip = media_clip(ClipId(10), kinewright_core::AssetId(1), None);
        clip.effects = effects;
        clip
    }

    /// A document carrying one clip and one registered built-in asset.
    fn look_document(effects: Vec<Effect>, assets: Vec<LutAsset>) -> Document {
        let mut document = curves_document();
        document.tracks[0].clips[0].effects = effects;
        document.lut_assets = assets;
        document
    }

    #[test]
    fn the_insert_index_puts_a_technical_lut_before_every_correction() {
        let effects = vec![
            colour_effect(1, "crop"),
            colour_effect(2, "primary_correction"),
            colour_effect(3, "mask"),
            colour_effect(4, "color_curves"),
            lut_effect(5, "creative_look", 1, None),
            colour_effect(6, "reframe"),
        ];
        assert_eq!(color_stage_insert_index(&effects, ColorStage::Input), 0);
        assert_eq!(color_stage_insert_index(&effects, ColorStage::Look), 5);
        // A correction lands after the last correction, before the look.
        assert_eq!(
            color_stage_insert_index(&effects, ColorStage::Correction),
            4
        );
    }

    #[test]
    fn the_insert_index_appends_a_second_technical_lut_after_the_first() {
        let effects = vec![
            lut_effect(1, "technical_lut", 1, None),
            colour_effect(2, "crop"),
            colour_effect(3, "primary_correction"),
        ];
        assert_eq!(color_stage_insert_index(&effects, ColorStage::Input), 1);
        assert_eq!(color_stage_insert_index(&effects, ColorStage::Look), 3);
    }

    #[test]
    fn an_empty_stack_inserts_every_stage_at_the_front() {
        assert_eq!(color_stage_insert_index(&[], ColorStage::Input), 0);
        assert_eq!(color_stage_insert_index(&[], ColorStage::Look), 0);
    }

    #[test]
    fn every_computed_insert_index_is_accepted_by_core() {
        let mut document = look_document(
            vec![
                colour_effect(1, "crop"),
                colour_effect(2, "primary_correction"),
                colour_effect(3, "color_curves"),
            ],
            vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(1))],
        );
        for stage in [ColorStage::Look, ColorStage::Input] {
            let clip = document.clip(ClipId(10)).expect("fixture clip").clone();
            let operation = insert_lut_node_operation(&clip, stage, LutAssetId(1));
            kinewright_core::apply_batch(&mut document, std::slice::from_ref(&operation))
                .unwrap_or_else(|error| panic!("{stage:?} insert rejected: {error}"));
        }
        let effects = &document.clip(ClipId(10)).expect("clip").effects;
        assert_eq!(effects[0].name, "technical_lut");
        assert_eq!(effects.last().expect("look").name, "creative_look");
        document.validate().expect("the stage order holds");
    }

    #[test]
    fn an_inserted_look_writes_only_the_binding() {
        let clip = look_clip(vec![colour_effect(1, "primary_correction")]);
        let Operation::InsertEffect {
            clip: target,
            index,
            effect,
        } = insert_lut_node_operation(&clip, ColorStage::Look, LutAssetId(7))
        else {
            panic!("insert_lut_node_operation must emit InsertEffect");
        };
        assert_eq!(target, ClipId(10));
        assert_eq!(index, 1);
        assert_eq!(effect.id, EffectId(2));
        assert_eq!(effect.name, "creative_look");
        assert_eq!(
            effect.parameters,
            BTreeMap::from([(LUT_ASSET_ID_PARAMETER.to_owned(), ParamValue::Integer(7))])
        );
        assert!(effect.keyframes.is_empty());
    }

    #[test]
    fn the_mix_slider_writes_percent_times_one_hundred_under_its_own_key() {
        let mut pending = InspectorEdits::default();
        pending.push_live(
            effect_param_operation(ClipId(10), EffectId(2), LUT_MIX_PARAMETER, 65 * 100),
            look_mix_coalesce_key(ClipId(10), EffectId(2)),
        );
        assert_eq!(pending.coalesce_key(), Some("look:10:2:mix"));
        assert_eq!(
            pending.operations(),
            [effect_param_operation(
                ClipId(10),
                EffectId(2),
                LUT_MIX_PARAMETER,
                6_500
            )]
        );
        assert_eq!(mix_percent(6_500, LUT_MIX_BASIS_POINTS_MAX), 65);
        assert_eq!(mix_percent(10_000, LUT_MIX_BASIS_POINTS_MAX), 100);
        assert_eq!(mix_percent(0, LUT_MIX_BASIS_POINTS_MAX), 0);
    }

    #[test]
    fn the_release_frame_of_a_mix_drag_stays_in_the_gesture() {
        let mut pending = InspectorEdits::default();
        for value in [10, 40, 55] {
            pending.push_live(
                effect_param_operation(ClipId(10), EffectId(2), LUT_MIX_PARAMETER, value * 100),
                look_mix_coalesce_key(ClipId(10), EffectId(2)),
            );
        }
        assert_eq!(pending.operations().len(), 3);
        assert_eq!(pending.coalesce_key(), Some("look:10:2:mix"));
    }

    #[test]
    fn a_mix_drag_and_a_discrete_edit_in_one_frame_stop_coalescing() {
        let mut pending = InspectorEdits::default();
        pending.push_live(
            effect_param_operation(ClipId(10), EffectId(2), LUT_MIX_PARAMETER, 5_000),
            look_mix_coalesce_key(ClipId(10), EffectId(2)),
        );
        pending.push(effect_param_operation(
            ClipId(10),
            EffectId(2),
            COLOR_NODE_BYPASS_PARAMETER,
            1,
        ));
        assert_eq!(pending.coalesce_key(), None);
    }

    #[test]
    fn the_ab_hold_emits_bypass_one_then_zero_through_the_coalesced_path() {
        let mut pending = InspectorEdits::default();
        let mut state = AbHoldState::default();

        // Press: capture the stored value and write the real bypass.
        let press = ab_hold_step(ClipId(10), EffectId(2), state, true, 0);
        assert!(press.gesture_started);
        state = press.state;
        assert_eq!(
            state,
            AbHoldState {
                held: true,
                restore: 0
            }
        );
        let press_operation = press.operation.expect("a press writes bypass = 1");
        assert_eq!(
            press_operation,
            effect_param_operation(ClipId(10), EffectId(2), COLOR_NODE_BYPASS_PARAMETER, 1)
        );
        pending.begin_gesture();
        pending.push_live(
            press_operation,
            look_ab_coalesce_key(ClipId(10), EffectId(2)),
        );

        // Held frames emit nothing at all, so a hold is not one entry per frame.
        let held = ab_hold_step(ClipId(10), EffectId(2), state, true, 1);
        assert!(held.operation.is_none());
        assert!(!held.gesture_started);
        state = held.state;

        // Release: restore the value captured on the press, not the live `1`.
        let release = ab_hold_step(ClipId(10), EffectId(2), state, false, 1);
        let release_operation = release.operation.expect("a release restores bypass");
        assert_eq!(
            release_operation,
            effect_param_operation(ClipId(10), EffectId(2), COLOR_NODE_BYPASS_PARAMETER, 0)
        );
        assert_eq!(release.state, AbHoldState::default());
        pending.push_live(
            release_operation,
            look_ab_coalesce_key(ClipId(10), EffectId(2)),
        );

        // One hold is one undo entry.
        assert_eq!(pending.coalesce_key(), Some("look:10:2:ab"));
        assert_eq!(pending.operations().len(), 2);
    }

    #[test]
    fn an_ab_hold_over_an_already_bypassed_node_restores_the_bypass() {
        let press = ab_hold_step(ClipId(10), EffectId(2), AbHoldState::default(), true, 1);
        let release = ab_hold_step(ClipId(10), EffectId(2), press.state, false, 1);
        assert_eq!(
            release.operation.expect("release"),
            effect_param_operation(ClipId(10), EffectId(2), COLOR_NODE_BYPASS_PARAMETER, 1)
        );
    }

    #[test]
    fn a_look_reset_excludes_the_binding_and_its_keyframe_clear() {
        let descriptor =
            kinewright_core::effect_descriptor("creative_look").expect("the CC4 descriptor exists");
        let mut effect = lut_effect(2, "creative_look", 9, Some(4_000));
        effect.keyframes.insert(
            LUT_ASSET_ID_PARAMETER.to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 9,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        effect.keyframes.insert(
            LUT_MIX_PARAMETER.to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 4_000,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );

        let operations = color_node_reset_operations(ClipId(10), &effect, &descriptor);

        assert!(
            !operations.iter().any(|operation| matches!(
                operation,
                Operation::SetEffectParam { name, .. } | Operation::ClearEffectKeyframes { name, .. }
                    if name == LUT_ASSET_ID_PARAMETER
            )),
            "resetting the binding would unbind the node, which Core rejects (CC4 §6): {operations:?}"
        );
        assert!(operations.contains(&effect_param_operation(
            ClipId(10),
            EffectId(2),
            LUT_MIX_PARAMETER,
            LUT_MIX_BASIS_POINTS_MAX
        )));
        assert!(operations.contains(&clear_keyframes_operation(
            ClipId(10),
            EffectId(2),
            LUT_MIX_PARAMETER
        )));
        assert!(operations.contains(&effect_param_operation(
            ClipId(10),
            EffectId(2),
            COLOR_NODE_BYPASS_PARAMETER,
            0
        )));
    }

    #[test]
    fn a_look_reset_is_accepted_by_core_and_keeps_the_binding() {
        let mut document = look_document(
            vec![lut_effect(2, "creative_look", 1, Some(2_500))],
            vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(1))],
        );
        let descriptor = kinewright_core::effect_descriptor("creative_look").expect("descriptor");
        let effect = document.clip(ClipId(10)).expect("clip").effects[0].clone();
        for operation in color_node_reset_operations(ClipId(10), &effect, &descriptor) {
            kinewright_core::apply_batch(&mut document, std::slice::from_ref(&operation))
                .unwrap_or_else(|error| panic!("reset rejected: {error}"));
        }
        let reset = &document.clip(ClipId(10)).expect("clip").effects[0];
        assert_eq!(
            LutNodeParams::from_effect(reset).lut_asset_id,
            LutAssetId(1)
        );
        assert_eq!(
            LutNodeParams::from_effect(reset).mix_basis_points,
            LUT_MIX_BASIS_POINTS_MAX
        );
        document.validate().expect("the reset document is valid");
    }

    #[test]
    fn a_technical_lut_reset_also_keeps_its_binding() {
        let descriptor = kinewright_core::effect_descriptor("technical_lut").expect("descriptor");
        let effect = lut_effect(3, "technical_lut", 4, None);
        let operations = color_node_reset_operations(ClipId(10), &effect, &descriptor);
        assert!(!operations.iter().any(|operation| matches!(
            operation,
            Operation::SetEffectParam { name, .. } if name == LUT_ASSET_ID_PARAMETER
        )));
        // The pinned mix resets to its own neutral, which is full strength.
        assert!(operations.contains(&effect_param_operation(
            ClipId(10),
            EffectId(3),
            LUT_MIX_PARAMETER,
            LUT_MIX_BASIS_POINTS_MAX
        )));
    }

    #[test]
    fn every_preset_token_converts_to_its_built_in_with_the_mapped_intensity() {
        for token in 0..=4 {
            let mut legacy = colour_effect(3, "look_lut");
            legacy
                .parameters
                .insert("preset_token".to_owned(), ParamValue::Integer(token));
            legacy
                .parameters
                .insert("intensity_percent".to_owned(), ParamValue::Integer(60));
            let document = look_document(vec![legacy.clone()], Vec::new());

            let operations = convert_builtin_look_operations(&document, ClipId(10), &legacy)
                .unwrap_or_else(|error| panic!("token {token} did not convert: {error}"));

            // CC4 §9: the visible batch is exactly `[AddLutAsset, ConvertLegacyLook]`.
            assert_eq!(operations.len(), 2, "token {token}: {operations:?}");
            let expected =
                BuiltinLook::from_preset_token(token).expect("token 0..=4 is a built-in");
            let Operation::AddLutAsset { asset } = &operations[0] else {
                panic!("token {token}: the batch must lead with AddLutAsset");
            };
            assert_eq!(asset.id, LutAssetId(1));
            assert_eq!(asset.sha256, expected.sha256());
            assert_eq!(asset.title, expected.title());
            assert_eq!(
                asset.source,
                LutAssetSource::Builtin {
                    name: expected.name().to_owned()
                }
            );
            assert_eq!(
                operations[1],
                Operation::ConvertLegacyLook {
                    clip: ClipId(10),
                    effect: EffectId(3),
                    lut_asset: LutAssetId(1),
                    // intensity_percent 60 -> 6000 basis points.
                    mix_basis_points: 6_000,
                }
            );
        }
    }

    #[test]
    fn converting_a_registered_built_in_emits_only_the_conversion() {
        let mut legacy = colour_effect(3, "look_lut");
        legacy
            .parameters
            .insert("preset_token".to_owned(), ParamValue::Integer(1));
        let document = look_document(
            vec![legacy.clone()],
            vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(4))],
        );
        let operations =
            convert_builtin_look_operations(&document, ClipId(10), &legacy).expect("converts");
        assert_eq!(
            operations,
            vec![Operation::ConvertLegacyLook {
                clip: ClipId(10),
                effect: EffectId(3),
                lut_asset: LutAssetId(4),
                // An omitted intensity_percent resolves to its neutral, 100 %.
                mix_basis_points: 10_000,
            }]
        );
    }

    #[test]
    fn a_conversion_batch_is_accepted_by_core_in_order() {
        let mut legacy = colour_effect(3, "look_lut");
        legacy
            .parameters
            .insert("preset_token".to_owned(), ParamValue::Integer(2));
        legacy
            .parameters
            .insert("intensity_percent".to_owned(), ParamValue::Integer(75));
        let mut document = look_document(
            vec![colour_effect(1, "primary_correction"), legacy.clone()],
            Vec::new(),
        );
        for operation in convert_builtin_look_operations(&document, ClipId(10), &legacy)
            .expect("the batch builds")
        {
            kinewright_core::apply_batch(&mut document, std::slice::from_ref(&operation))
                .unwrap_or_else(|error| panic!("conversion rejected: {error}"));
        }
        let effects = &document.clip(ClipId(10)).expect("clip").effects;
        // The managed node replaces the legacy stage at its exact position.
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[1].name, "creative_look");
        assert_eq!(effects[1].id, EffectId(3));
        let params = LutNodeParams::from_effect(&effects[1]);
        assert_eq!(params.lut_asset_id, LutAssetId(1));
        assert_eq!(params.mix_basis_points, 7_500);
        document
            .validate()
            .expect("the converted document is valid");
    }

    /// CC4 §3.2, §7: the stage headings' insert controls emit an
    /// `InsertEffect` at the first index the stage allows. Appending a
    /// correction onto a stack that already carries a creative look would be
    /// rejected with `ColorStageOrderViolation`, which is a dead end for the
    /// operator: the node they asked for simply never appears.
    #[test]
    fn adding_a_correction_under_an_existing_look_inserts_before_it() {
        let mut document = look_document(
            vec![
                colour_effect(1, "primary_correction"),
                lut_effect(2, "creative_look", 1, None),
            ],
            vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(1))],
        );
        let clip = document.clip(ClipId(10)).expect("fixture clip").clone();
        let descriptor = kinewright_core::effect_descriptor("color_curves").expect("CC3 curves");

        let operation = add_effect_operation(&clip, &descriptor);

        let Operation::InsertEffect {
            clip: target,
            index,
            effect,
        } = operation.clone()
        else {
            panic!("a managed correction must insert, never append: {operation:?}");
        };
        assert_eq!(target, ClipId(10));
        assert_eq!(index, 1, "the curves node belongs before the creative look");
        assert_eq!(effect.name, "color_curves");
        assert_eq!(effect.id, EffectId(3));

        // The same operation the `+ Correction` menu emits, accepted by Core.
        kinewright_core::apply_batch(&mut document, std::slice::from_ref(&operation))
            .expect("Core accepts the computed correction index");
        let names: Vec<&str> = document
            .clip(ClipId(10))
            .expect("clip")
            .effects
            .iter()
            .map(|effect| effect.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["primary_correction", "color_curves", "creative_look"]
        );
        document.validate().expect("the stage order holds");
    }

    /// The same clip, appended instead of inserted: the rejection this fix
    /// removes, pinned so the insert cannot quietly regress to an append.
    #[test]
    fn appending_the_same_correction_is_rejected_by_core() {
        let mut document = look_document(
            vec![
                colour_effect(1, "primary_correction"),
                lut_effect(2, "creative_look", 1, None),
            ],
            vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(1))],
        );
        let appended = Operation::AddEffect {
            clip: ClipId(10),
            effect: colour_effect(3, "color_curves"),
        };
        let error = kinewright_core::apply_batch(&mut document, std::slice::from_ref(&appended))
            .expect_err("appending a correction after a look violates the stage order");
        assert!(
            error.to_string().contains("non-decreasing stage rank"),
            "{error}"
        );
    }

    /// Every insertable effect the two menus offer, applied to a stack that
    /// already carries a look: none of them may be rejected.
    #[test]
    fn every_menu_insert_is_accepted_over_an_existing_creative_look() {
        for name in ["primary_correction", "color_wheels", "color_curves"] {
            let mut document = look_document(
                vec![lut_effect(1, "creative_look", 1, None)],
                vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(1))],
            );
            let clip = document.clip(ClipId(10)).expect("clip").clone();
            let descriptor = kinewright_core::effect_descriptor(name).expect("descriptor");
            let operation = add_effect_operation(&clip, &descriptor);
            kinewright_core::apply_batch(&mut document, std::slice::from_ref(&operation))
                .unwrap_or_else(|error| panic!("{name} rejected: {error}"));
            assert_eq!(
                document.clip(ClipId(10)).expect("clip").effects[0].name,
                name
            );
            document.validate().expect("the stage order holds");
        }
    }

    /// CC4 §3.2, §9: a legacy `look_lut` authored *before* a managed
    /// correction cannot become a creative look where it stands, so the
    /// conversion moves it instead of being rejected with no explanation.
    #[test]
    fn converting_a_legacy_look_that_precedes_a_correction_reorders_it() {
        let mut legacy = colour_effect(3, "look_lut");
        legacy
            .parameters
            .insert("preset_token".to_owned(), ParamValue::Integer(2));
        legacy
            .parameters
            .insert("intensity_percent".to_owned(), ParamValue::Integer(75));
        let mut document = look_document(
            vec![legacy.clone(), colour_effect(1, "primary_correction")],
            Vec::new(),
        );
        assert!(!legacy_conversion_keeps_stage_order(
            &document.clip(ClipId(10)).expect("clip").effects,
            EffectId(3)
        ));

        let operations =
            convert_builtin_look_operations(&document, ClipId(10), &legacy).expect("batch builds");
        // `[AddLutAsset, RemoveEffect, InsertEffect]`, applied atomically.
        assert_eq!(operations.len(), 3);
        assert!(matches!(operations[0], Operation::AddLutAsset { .. }));
        assert!(matches!(
            operations[1],
            Operation::RemoveEffect {
                effect: EffectId(3),
                ..
            }
        ));
        let Operation::InsertEffect { index, effect, .. } = &operations[2] else {
            panic!("the reordering conversion must insert the managed look");
        };
        assert_eq!(*index, 1, "after the correction it used to precede");
        // The node keeps its identity across the move.
        assert_eq!(effect.id, EffectId(3));

        kinewright_core::apply_batch(&mut document, &operations)
            .expect("Core accepts the reordering conversion");
        let effects = &document.clip(ClipId(10)).expect("clip").effects;
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].name, "primary_correction");
        assert_eq!(effects[1].name, "creative_look");
        assert_eq!(effects[1].id, EffectId(3));
        let params = LutNodeParams::from_effect(&effects[1]);
        assert_eq!(params.lut_asset_id, LutAssetId(1));
        assert_eq!(params.mix_basis_points, 7_500);
        document
            .validate()
            .expect("the converted document is valid");
    }

    /// The other position converts in place, as a single `ConvertLegacyLook`.
    #[test]
    fn converting_a_legacy_look_that_follows_a_correction_stays_in_place() {
        let mut legacy = colour_effect(3, "look_lut");
        legacy
            .parameters
            .insert("preset_token".to_owned(), ParamValue::Integer(2));
        let document = look_document(
            vec![colour_effect(1, "primary_correction"), legacy.clone()],
            Vec::new(),
        );
        assert!(legacy_conversion_keeps_stage_order(
            &document.clip(ClipId(10)).expect("clip").effects,
            EffectId(3)
        ));
        let operations =
            convert_builtin_look_operations(&document, ClipId(10), &legacy).expect("batch builds");
        assert_eq!(operations.len(), 2);
        assert!(matches!(
            operations[1],
            Operation::ConvertLegacyLook {
                effect: EffectId(3),
                ..
            }
        ));
    }

    /// CC4 §7: a hold that loses its card — the panel collapsed, the material
    /// tab switched, the clip deselected — must still be released, or the
    /// document keeps `bypass = 1` with no control left to clear it.
    #[test]
    fn a_hold_whose_card_stops_rendering_is_restored_by_the_frame_loop() {
        let press = ab_hold_step(ClipId(10), EffectId(2), AbHoldState::default(), true, 0);
        let record = AbHoldRecord {
            clip: ClipId(10),
            effect: EffectId(2),
            restore: press.state.restore,
        };

        // Rendering with the pointer still down is the ordinary held frame.
        assert!(!ab_hold_needs_recovery(true, true));
        // Either half failing strands the hold.
        assert!(ab_hold_needs_recovery(false, true));
        assert!(ab_hold_needs_recovery(true, false));
        assert!(ab_hold_needs_recovery(false, false));

        // The recovery writes exactly what the card's release would have.
        let release = ab_hold_step(ClipId(10), EffectId(2), press.state, false, 1);
        assert_eq!(
            ab_hold_restore_operation(record),
            release.operation.expect("a release restores bypass")
        );

        let mut pending = InspectorEdits::default();
        pending.record_ab_hold(record);
        assert_eq!(pending.ab_hold(), Some(record));

        let mirrored = MirroredAbHold { session: 3, record };
        assert_ne!(mirrored, MirroredAbHold { session: 4, record });

        // The hold state is addressable without the card that wrote it.
        assert_eq!(
            ab_hold_id(ClipId(10), EffectId(2)),
            ab_hold_id(ClipId(10), EffectId(2))
        );
        assert_ne!(
            ab_hold_id(ClipId(10), EffectId(2)),
            ab_hold_id(ClipId(10), EffectId(3))
        );
    }

    /// CC4 §7: `LutNodeParams::from_effect` reads the *static* `bypass`, so a
    /// node whose `bypass` is keyframed would have the hold write a value its
    /// curve overrides — an undo entry for no visible change.
    #[test]
    fn the_ab_control_is_withheld_from_a_node_whose_bypass_is_keyframed() {
        let plain = lut_effect(2, "creative_look", 1, None);
        assert!(ab_hold_is_available(&plain));

        let mut keyframed = plain.clone();
        keyframed.keyframes.insert(
            COLOR_NODE_BYPASS_PARAMETER.to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        assert!(!ab_hold_is_available(&keyframed));
        assert!(parameter_is_keyframed(
            &keyframed,
            COLOR_NODE_BYPASS_PARAMETER
        ));
        // A withheld control never presses, so no operation is produced.
        let step = ab_hold_step(ClipId(10), EffectId(2), AbHoldState::default(), false, 0);
        assert!(step.operation.is_none());
        assert!(!step.state.held);
    }

    #[test]
    fn a_non_legacy_effect_and_an_out_of_range_token_are_refused() {
        let document = look_document(Vec::new(), Vec::new());
        let not_legacy = colour_effect(3, "primary_correction");
        assert!(
            convert_builtin_look_operations(&document, ClipId(10), &not_legacy)
                .expect_err("only look_lut converts from a token")
                .contains("primary_correction")
        );
        let mut bad_token = colour_effect(3, "look_lut");
        bad_token
            .parameters
            .insert("preset_token".to_owned(), ParamValue::Integer(9));
        let error = convert_builtin_look_operations(&document, ClipId(10), &bad_token)
            .expect_err("token 9 names no built-in");
        assert!(error.contains('9') && error.contains("0..=4"), "{error}");
    }

    /// CC4 §9: a conversion the card cannot build is reported through the
    /// app's error log, not as a `colored_label` drawn for the single frame
    /// the pointer came up on.
    #[test]
    fn a_refused_legacy_conversion_leaves_the_frame_as_an_error_not_a_one_frame_label() {
        let document = look_document(Vec::new(), Vec::new());
        let mut bad_token = colour_effect(3, "look_lut");
        bad_token
            .parameters
            .insert("preset_token".to_owned(), ParamValue::Integer(9));

        let mut pending = InspectorEdits::default();
        request_legacy_conversion(&document, ClipId(10), &bad_token, &mut pending);
        assert!(
            pending.operations().is_empty(),
            "a refused conversion produces no operation"
        );
        assert!(pending.look_requests().is_empty());
        assert_eq!(pending.errors().len(), 1);
        assert!(
            pending.errors()[0].contains('9') && pending.errors()[0].contains("0..=4"),
            "{:?}",
            pending.errors()
        );

        let mut pending = InspectorEdits::default();
        request_legacy_conversion(
            &document,
            ClipId(10),
            &colour_effect(4, "cube_lut"),
            &mut pending,
        );
        assert!(pending.look_requests().is_empty());
        assert_eq!(pending.errors().len(), 1);
        assert!(
            pending.errors()[0].contains("no path"),
            "{:?}",
            pending.errors()
        );

        let mut cube = colour_effect(4, "cube_lut");
        cube.parameters.insert(
            "path".to_owned(),
            ParamValue::Text("/looks/legacy.cube".to_owned()),
        );
        let mut pending = InspectorEdits::default();
        request_legacy_conversion(&document, ClipId(10), &cube, &mut pending);
        assert!(pending.errors().is_empty());
        assert_eq!(
            pending.look_requests(),
            [LookRequest::ConvertLegacyCube {
                clip: ClipId(10),
                effect: EffectId(4),
                path: std::path::PathBuf::from("/looks/legacy.cube"),
            }]
        );
    }

    #[test]
    fn a_look_request_is_collected_without_disturbing_a_live_gesture() {
        let mut pending = InspectorEdits::default();
        pending.push_live(
            effect_param_operation(ClipId(10), EffectId(2), LUT_MIX_PARAMETER, 3_000),
            look_mix_coalesce_key(ClipId(10), EffectId(2)),
        );
        pending.push_look(LookRequest::Locate {
            lut_asset: LutAssetId(1),
        });
        pending.push_look(LookRequest::Import {
            clip: ClipId(10),
            stage: ColorStage::Look,
            authored_space: WorkingSpace::Sdr709,
        });
        assert_eq!(pending.coalesce_key(), Some("look:10:2:mix"));
        assert_eq!(pending.operations().len(), 1);
        assert_eq!(
            pending.look_requests(),
            [
                LookRequest::Locate {
                    lut_asset: LutAssetId(1)
                },
                LookRequest::Import {
                    clip: ClipId(10),
                    stage: ColorStage::Look,
                    authored_space: WorkingSpace::Sdr709,
                },
            ]
        );
    }

    #[test]
    fn the_effect_menu_excludes_legacy_looks_and_offers_the_managed_kinds() {
        assert!(!is_effect_insertable("look_lut"));
        assert!(!is_effect_insertable("cube_lut"));
        assert!(!is_effect_insertable("color_grade"));
        assert!(is_effect_insertable("technical_lut"));
        assert!(is_effect_insertable("creative_look"));
        assert!(is_effect_insertable("primary_correction"));
        assert!(is_effect_insertable("crop"));
    }

    #[test]
    fn the_generic_loop_hides_the_binding_the_encoding_and_the_pinned_mix() {
        let creative =
            kinewright_core::effect_descriptor("creative_look").expect("the descriptor exists");
        let technical =
            kinewright_core::effect_descriptor("technical_lut").expect("the descriptor exists");
        for descriptor in [&creative, &technical] {
            assert!(!should_render_effect_parameter(
                descriptor,
                LUT_ASSET_ID_PARAMETER
            ));
            assert!(!should_render_effect_parameter(
                descriptor,
                LUT_INPUT_ENCODING_PARAMETER
            ));
        }
        assert!(!should_render_effect_parameter(
            &technical,
            LUT_MIX_PARAMETER
        ));
        assert!(should_render_effect_parameter(&creative, LUT_MIX_PARAMETER));
    }

    #[test]
    fn a_retarget_is_one_set_effect_param_on_the_binding() {
        assert_eq!(
            lut_asset_param_operation(ClipId(10), EffectId(2), LutAssetId(5)),
            Operation::SetEffectParam {
                clip: ClipId(10),
                effect: EffectId(2),
                name: LUT_ASSET_ID_PARAMETER.to_owned(),
                value: ParamValue::Integer(5),
            }
        );
    }

    #[test]
    fn the_availability_chip_names_every_state() {
        assert_eq!(
            availability_chip(Some(LutAvailabilityKind::Verified)).0,
            "verified"
        );
        assert_eq!(
            availability_chip(Some(LutAvailabilityKind::Missing)).0,
            "missing"
        );
        assert_eq!(
            availability_chip(Some(LutAvailabilityKind::Changed)).0,
            "changed"
        );
        assert_eq!(
            availability_chip(Some(LutAvailabilityKind::Unreadable)).0,
            "unreadable"
        );
        assert_eq!(availability_chip(None).0, "unchecked");
    }

    #[test]
    fn the_encoding_readout_uses_the_contract_names() {
        assert_eq!(input_encoding_label(0), "display709");
        assert_eq!(input_encoding_label(1), "linear");
        assert_eq!(input_encoding_label(2), "grade709");
    }

    /// The four matte-capable kinds (CC5 §2.1). `technical_lut` is not one.
    const MATTE_CAPABLE_KINDS: [&str; 4] = [
        "primary_correction",
        "color_wheels",
        "color_curves",
        "creative_look",
    ];

    /// A one-clip document carrying exactly one matte-capable node with
    /// effect id 1 and nothing stored on it.
    ///
    /// `creative_look` is the exception: it must be bound to a registered LUT
    /// asset or `validate_document` rejects it (CC4 §2), so it gets one — the
    /// binding is the only stored parameter, and it is not a matte parameter.
    fn matte_document(name: &str) -> Document {
        let effect = if name == "creative_look" {
            lut_effect(1, name, 4, None)
        } else {
            colour_effect(1, name)
        };
        let document = look_document(
            vec![effect],
            vec![BuiltinLook::Warm.to_lut_asset(LutAssetId(4))],
        );
        document
            .validate()
            .expect("a bare matte-capable node is legal");
        document
    }

    fn stored_matte(document: &Document) -> MatteParams {
        MatteParams::from_effect(&document.tracks[0].clips[0].effects[0])
    }

    fn apply(document: &mut Document, operations: &[Operation], what: &str) {
        kinewright_core::apply_batch(document, operations)
            .unwrap_or_else(|error| panic!("core rejected {what}: {error}"));
        document
            .validate()
            .unwrap_or_else(|error| panic!("{what} left an invalid document: {error}"));
    }

    /// CC5 §2.2: every matte control is bounded by *its own* descriptor entry,
    /// so one control's range can never be applied to another's.
    ///
    /// The expected bounds are hand-transcribed from the §2.2 tables rather
    /// than read back from the descriptor, and they deliberately disagree with
    /// each other: a single literal range applied across the section — the
    /// shape the transcribed bounds used to have — cannot satisfy all of them.
    #[test]
    fn every_matte_control_is_bounded_by_its_own_descriptor_entry() {
        // (parameter, min, max), CC5 §2.2.
        let expected: [(&str, i64, i64); 8] = [
            ("matte_window_count", 0, 4),
            ("matte_mix_basis_points", 0, 10_000),
            ("matte_hue_center_centidegrees", 0, 35_999),
            ("matte_hue_width_centidegrees", 0, 18_000),
            ("matte_saturation_low_basis_points", 0, 10_000),
            ("matte_window0_center_x_basis_points", -10_000, 20_000),
            ("matte_window0_half_width_basis_points", 1, 10_000),
            ("matte_window3_rotation_centidegrees", -18_000, 18_000),
        ];
        for kind in MATTE_CAPABLE_KINDS {
            let effect = colour_effect(1, kind);
            for (parameter, min, max) in expected {
                assert_eq!(
                    matte_parameter_range(&effect, parameter, 0),
                    min..=max,
                    "{kind}.{parameter} must be bounded by its descriptor"
                );
            }
        }

        // A name the node does not register yields an inert control rather than an invented range that would offer a value core rejects.
        assert_eq!(
            matte_parameter_range(&colour_effect(1, "technical_lut"), "matte_invert", 7),
            7..=7,
            "a node with no matte registers none of its names"
        );
    }

    /// A control pointed at a name its own node does not register would draw as
    /// a `DragValue` that cannot move — silently, in release. The test lane
    /// fails loudly instead, so a rename or a typo is caught here.
    #[test]
    #[should_panic(expected = "unregistered matte control")]
    #[cfg(debug_assertions)]
    fn a_matte_control_on_an_unregistered_name_fails_loudly_in_the_test_lane() {
        let _ = matte_parameter_range(
            &colour_effect(1, "color_wheels"),
            "matte_window0_feather_bp",
            42,
        );
    }

    /// The slider's range and the value it shows come from the same bound. A
    /// hard-coded `0..=100` beside a `mix_percent(bp, MAX)` conversion reads as
    /// correct only while both contracts happen to stop at 10000 bp: raise one
    /// and the widget would clamp away the value the card just resolved.
    #[test]
    fn a_mix_slider_offers_exactly_the_percent_its_own_bound_allows() {
        assert_eq!(mix_percent_range(LUT_MIX_BASIS_POINTS_MAX), 0..=100);
        assert_eq!(mix_percent_range(MATTE_MIX_BASIS_POINTS_MAX), 0..=100);
        // The range reaches whatever the conversion can produce, at any bound.
        for max in [0_i64, 5_000, 10_000, 12_345, 20_000] {
            assert_eq!(*mix_percent_range(max).end(), mix_percent(max, max));
        }

        let ctx = egui::Context::default();
        let mut inside = 150;
        let mut beyond = 250;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add(mix_slider(&mut inside, 20_000, "Mix", ""));
            ui.add(mix_slider(&mut beyond, 20_000, "Mix", ""));
        });
        assert_eq!(
            inside, 150,
            "the range comes from the parameter's own max, not from 100 %"
        );
        assert_eq!(beyond, 200, "and it still clamps at that max");
    }

    /// CC5 §2.2 and CC4 §7 are separate mix contracts. `mix_percent` takes the
    /// bound of the control it is showing, so the two can never clamp each
    /// other, and the matte slider is handed the matte descriptor's bound.
    #[test]
    fn the_matte_mix_and_the_look_mix_are_bounded_separately() {
        // The bound is a parameter, not a constant baked into the conversion.
        assert_eq!(mix_percent(12_000, 10_000), 100, "clamped at its own max");
        assert_eq!(mix_percent(12_000, 20_000), 120, "not at somebody else's");
        assert_eq!(mix_percent(-500, 10_000), 0);

        for kind in MATTE_CAPABLE_KINDS {
            let descriptor = kinewright_core::effect_descriptor(kind).expect("descriptor");
            assert_eq!(
                descriptor
                    .parameter(MATTE_MIX_PARAMETER)
                    .expect("the matte mix control")
                    .max,
                MATTE_MIX_BASIS_POINTS_MAX,
                "{kind}: the matte slider's bound must be the matte contract's"
            );
        }
    }

    /// CC5 §6: the 48 matte integers never reach the generic slider loop, on
    /// any of the four kinds that carry them.
    #[test]
    fn the_generic_loop_hides_every_matte_parameter() {
        for name in MATTE_CAPABLE_KINDS {
            let descriptor = kinewright_core::effect_descriptor(name).expect("CC5 descriptor");
            let mut hidden = 0;
            for parameter in descriptor.parameters {
                if is_matte_parameter(parameter.name) {
                    assert!(
                        !should_render_effect_parameter(&descriptor, parameter.name),
                        "{name}.{} must be owned by the matte section",
                        parameter.name
                    );
                    hidden += 1;
                }
            }
            assert_eq!(
                hidden,
                kinewright_core::MATTE_PARAMETER_COUNT,
                "{name} must carry all 48 matte parameters"
            );
        }
        // The node's own controls are untouched by the matte rule.
        let primary = kinewright_core::effect_descriptor("primary_correction").expect("descriptor");
        assert!(should_render_effect_parameter(
            &primary,
            "exposure_milli_stops"
        ));
        // `technical_lut` carries no matte parameter to hide.
        let technical = kinewright_core::effect_descriptor("technical_lut").expect("descriptor");
        assert!(
            !technical
                .parameters
                .iter()
                .any(|parameter| is_matte_parameter(parameter.name)),
            "a technical input transform carries no matte (CC5 §2.1)"
        );
    }

    /// CC5 §5: resetting a matte-capable node resets its matte too — every
    /// parameter it stores off-neutral returned to its neutral, plus a keyframe
    /// clear for each that carries automation — and core accepts the batch.
    #[test]
    fn a_matte_capable_reset_neutralizes_the_whole_matte_and_clears_it() {
        for name in MATTE_CAPABLE_KINDS {
            let descriptor = kinewright_core::effect_descriptor(name).expect("descriptor");
            let mut document = matte_document(name);
            let mut effect = document.tracks[0].clips[0].effects[0].clone();
            effect.keyframes.insert(
                "matte_window0_center_x_basis_points".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value: 8_000,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            );
            effect
                .parameters
                .insert("matte_enabled".to_owned(), ParamValue::Integer(1));
            effect
                .parameters
                .insert("matte_window_count".to_owned(), ParamValue::Integer(2));
            effect.parameters.insert(
                "matte_mix_basis_points".to_owned(),
                ParamValue::Integer(3_000),
            );
            document.tracks[0].clips[0].effects[0] = effect.clone();
            document
                .validate()
                .expect("a stored, keyframed matte is a legal project");
            let reset = color_node_reset_operations(ClipId(10), &effect, &descriptor);

            for stored in [
                "matte_enabled",
                "matte_window_count",
                "matte_mix_basis_points",
            ] {
                let neutral = descriptor
                    .parameter(stored)
                    .expect("a matte control on a matte-capable node")
                    .neutral;
                assert!(
                    reset.contains(&Operation::SetEffectParam {
                        clip: ClipId(10),
                        effect: effect.id,
                        name: stored.to_owned(),
                        value: ParamValue::Integer(neutral),
                    }),
                    "{name}.{stored} must be reset to its neutral"
                );
            }
            for untouched in descriptor.parameters {
                if !is_matte_parameter(untouched.name)
                    || effect.parameters.contains_key(untouched.name)
                {
                    continue;
                }
                assert!(
                    !reset.iter().any(|operation| matches!(
                        operation,
                        Operation::SetEffectParam { name, .. } if name == untouched.name
                    )),
                    "{name}.{} already resolves to its neutral: resetting must not \
                     store it",
                    untouched.name
                );
            }
            assert!(
                reset.contains(&Operation::ClearEffectKeyframes {
                    clip: ClipId(10),
                    effect: effect.id,
                    name: "matte_window0_center_x_basis_points".to_owned(),
                }),
                "{name} must clear the matte's automation with it, whatever its \
                 static value resolves to"
            );

            apply(&mut document, &reset, "the matte reset");
            let matte = stored_matte(&document);
            assert!(!matte.is_enabled());
            assert_eq!(matte.window_count, 0);
            assert_eq!(matte.mix_bp, kinewright_core::MATTE_MIX_BASIS_POINTS_MAX);
        }
    }

    /// CC5 §2.2: an omitted matte parameter already resolves to its neutral, so
    /// resetting a node that never carried a matte must not write 48 entries
    /// into a CC4-era project's JSON. The bound the reviewer cared about is the
    /// stored size, so that is what this measures.
    #[test]
    fn resetting_a_matteless_node_stores_no_matte_entries() {
        for name in MATTE_CAPABLE_KINDS {
            let descriptor = kinewright_core::effect_descriptor(name).expect("descriptor");
            let mut document = matte_document(name);
            let effect = document.tracks[0].clips[0].effects[0].clone();
            assert!(
                effect.parameters.keys().all(|key| !is_matte_parameter(key)),
                "the fixture node starts with no matte parameter stored"
            );

            let reset = color_node_reset_operations(ClipId(10), &effect, &descriptor);
            assert!(
                !reset.iter().any(|operation| matches!(
                    operation,
                    Operation::SetEffectParam { name, .. } if is_matte_parameter(name)
                )),
                "{name}: a node with no stored matte needs no matte writes"
            );
            apply(&mut document, &reset, "resetting a matteless node");
            let stored = &document.tracks[0].clips[0].effects[0].parameters;
            assert!(
                stored.keys().all(|key| !is_matte_parameter(key)),
                "{name}: the reset grew the stored node by {:?}",
                stored
                    .keys()
                    .filter(|key| is_matte_parameter(key))
                    .collect::<Vec<_>>()
            );
        }
    }

    /// CC5 §6 and §5.1: a slot rewrite moves the automation with the values.
    /// Without that, the shifted window renders the removed window's curve —
    /// and a keyframed parameter resolves from its curve, so the shifted
    /// statics would never be seen at all.
    #[test]
    fn removing_a_window_moves_the_keyframe_tracks_down_with_the_values() {
        let mut document = matte_document("color_wheels");

        // Two windows, each with its own keyframed centre.
        for step in 0..2 {
            let effect = document.tracks[0].clips[0].effects[0].clone();
            let add = matte_add_window_operations(ClipId(10), &effect);
            apply(&mut document, &add, "Add window");
            let _ = step;
        }
        assert_eq!(stored_matte(&document).window_count, 2);

        let curve = |value: i64| AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode::ZERO,
                value,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            }],
        };
        apply(
            &mut document,
            &[
                Operation::SetEffectKeyframes {
                    clip: ClipId(10),
                    effect: EffectId(1),
                    name: "matte_window0_center_x_basis_points".to_owned(),
                    curve: curve(1_000),
                },
                Operation::SetEffectKeyframes {
                    clip: ClipId(10),
                    effect: EffectId(1),
                    name: "matte_window1_center_x_basis_points".to_owned(),
                    curve: curve(9_000),
                },
            ],
            "two keyframed centres",
        );

        let effect = document.tracks[0].clips[0].effects[0].clone();
        let removal = matte_remove_window_operations(ClipId(10), &effect, 0);
        apply(&mut document, &removal, "Remove window 0");

        let effect = &document.tracks[0].clips[0].effects[0];
        assert_eq!(
            effect
                .keyframes
                .get("matte_window0_center_x_basis_points")
                .map(|curve| curve.keyframes[0].value),
            Some(9_000),
            "window 1's curve moved down into window 0"
        );
        assert!(
            !effect
                .keyframes
                .contains_key("matte_window1_center_x_basis_points"),
            "the vacated slot keeps no automation"
        );
        assert_eq!(
            effect.integer_parameter_at("matte_window0_center_x_basis_points", TimeCode::ZERO),
            Some(9_000),
            "and the window renders the curve it was given, not the removed one's"
        );
    }

    /// CC5 §5.1: a window's `shape_token` and `invert` are `Hold`-keyframable
    /// too, and they travel with the values on a removal exactly as the
    /// geometry does. They are the easiest pair to leave behind — the shift
    /// writes eight statics and only the six continuous controls have obvious
    /// curves — and a stranded `Hold` token would resolve the *removed*
    /// window's shape under the shifted window's card.
    #[test]
    fn removing_a_window_moves_the_hold_only_token_curves_too() {
        let mut document = matte_document("color_wheels");
        for _ in 0..2 {
            let effect = document.tracks[0].clips[0].effects[0].clone();
            let add = matte_add_window_operations(ClipId(10), &effect);
            apply(&mut document, &add, "Add window");
        }
        assert_eq!(stored_matte(&document).window_count, 2);

        let hold = |value: i64| AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode::ZERO,
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        };
        let curve = |name: &str, value: i64| Operation::SetEffectKeyframes {
            clip: ClipId(10),
            effect: EffectId(1),
            name: name.to_owned(),
            curve: hold(value),
        };
        apply(
            &mut document,
            &[
                // W0 is a held rect, uninverted; W1 a held ellipse, inverted.
                curve("matte_window0_shape_token", 1),
                curve("matte_window0_invert", 0),
                curve("matte_window1_shape_token", 2),
                curve("matte_window1_invert", 1),
            ],
            "held tokens on both windows",
        );

        let effect = document.tracks[0].clips[0].effects[0].clone();
        apply(
            &mut document,
            &matte_remove_window_operations(ClipId(10), &effect, 0),
            "Remove window 0",
        );

        let effect = &document.tracks[0].clips[0].effects[0];
        for (name, expected) in [
            ("matte_window0_shape_token", 2),
            ("matte_window0_invert", 1),
        ] {
            let moved = effect.keyframes.get(name).expect("the curve moved down");
            assert_eq!(
                moved.keyframes[0].value, expected,
                "{name} must carry W1's held value"
            );
            assert_eq!(
                moved.keyframes[0].interpolation,
                KeyframeInterpolation::Hold,
                "{name} stays Hold-only, which is what core accepts"
            );
        }
        for name in ["matte_window1_shape_token", "matte_window1_invert"] {
            assert!(
                !effect.keyframes.contains_key(name),
                "{name}: the vacated slot keeps no automation"
            );
        }

        let resolved = MatteParams::from_effect(&effect.evaluated_at(TimeCode::ZERO)).windows[0];
        assert!(
            resolved.is_ellipse() && resolved.is_inverted(),
            "the shifted window resolves W1's held tokens: {resolved:?}"
        );
    }

    /// A recycled slot must not resurrect the removed window's motion under a
    /// card that reads as neutral (CC5 §5.1).
    #[test]
    fn an_added_window_carries_no_inherited_automation() {
        let mut document = matte_document("color_wheels");
        let effect = document.tracks[0].clips[0].effects[0].clone();
        apply(
            &mut document,
            &matte_add_window_operations(ClipId(10), &effect),
            "Add window",
        );
        apply(
            &mut document,
            &[Operation::SetEffectKeyframes {
                clip: ClipId(10),
                effect: EffectId(1),
                name: "matte_window0_feather_basis_points".to_owned(),
                curve: AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value: 4_000,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            }],
            "a keyframed feather",
        );

        // Remove it, then add a window back into the slot it vacated.
        let effect = document.tracks[0].clips[0].effects[0].clone();
        apply(
            &mut document,
            &matte_remove_window_operations(ClipId(10), &effect, 0),
            "Remove window 0",
        );
        let effect = document.tracks[0].clips[0].effects[0].clone();
        let add = matte_add_window_operations(ClipId(10), &effect);
        apply(&mut document, &add, "Add window into the recycled slot");

        let effect = &document.tracks[0].clips[0].effects[0];
        assert!(
            !effect
                .keyframes
                .contains_key("matte_window0_feather_basis_points"),
            "a fresh window is at its neutral, not on the last window's curve"
        );
        assert_eq!(
            MatteParams::from_effect(&effect.evaluated_at(TimeCode::ZERO)).windows[0],
            MatteWindowParams::NEUTRAL,
            "and it resolves to the descriptor neutral at every frame"
        );
    }

    /// An unkeyframed matte's Add and Remove batches are untouched by the
    /// automation handling: no `SetEffectKeyframes`, no `ClearEffectKeyframes`.
    #[test]
    fn window_batches_stay_keyframe_free_when_the_matte_is() {
        let mut document = matte_document("color_curves");
        let effect = document.tracks[0].clips[0].effects[0].clone();
        let add = matte_add_window_operations(ClipId(10), &effect);
        assert!(
            add.iter()
                .all(|operation| matches!(operation, Operation::SetEffectParam { .. }))
        );
        apply(&mut document, &add, "Add window");
        let effect = document.tracks[0].clips[0].effects[0].clone();
        assert!(
            matte_remove_window_operations(ClipId(10), &effect, 0)
                .iter()
                .all(|operation| matches!(operation, Operation::SetEffectParam { .. })),
        );
    }

    /// Adding and removing windows keeps every intermediate document valid, and
    /// a removal shifts the later windows down rather than leaving a hole
    /// (CC5 §6).
    #[test]
    fn window_add_and_remove_batches_are_accepted_in_order_by_core() {
        let mut document = matte_document("color_wheels");
        let effect = document.tracks[0].clips[0].effects[0].clone();
        let first = matte_add_window_operations(ClipId(10), &effect);
        assert!(
            first.contains(&effect_param_operation(
                ClipId(10),
                EffectId(1),
                "matte_enabled",
                1
            )),
            "the first window enables the matte"
        );
        apply(&mut document, &first, "the first Add window");
        assert_eq!(stored_matte(&document).window_count, 1);
        assert!(stored_matte(&document).is_enabled());

        let effect = document.tracks[0].clips[0].effects[0].clone();
        let second = matte_add_window_operations(ClipId(10), &effect);
        assert!(
            !second.contains(&effect_param_operation(
                ClipId(10),
                EffectId(1),
                "matte_enabled",
                1
            )),
            "an already-enabled matte is not re-enabled"
        );
        apply(&mut document, &second, "the second Add window");
        assert_eq!(stored_matte(&document).window_count, 2);

        // Give the second window an identity so the shift is observable.
        apply(
            &mut document,
            &[
                effect_param_operation(
                    ClipId(10),
                    EffectId(1),
                    "matte_window1_center_x_basis_points",
                    8_000,
                ),
                effect_param_operation(ClipId(10), EffectId(1), "matte_window1_shape_token", 2),
            ],
            "the second window's own values",
        );

        let effect = document.tracks[0].clips[0].effects[0].clone();
        let removal = matte_remove_window_operations(ClipId(10), &effect, 0);
        assert_eq!(
            removal.last(),
            Some(&effect_param_operation(
                ClipId(10),
                EffectId(1),
                "matte_window_count",
                1
            )),
            "the count is decremented last so no document names an unwritten window"
        );
        apply(&mut document, &removal, "Remove window 0");
        let matte = stored_matte(&document);
        assert_eq!(matte.window_count, 1);
        assert_eq!(
            (matte.windows[0].center_x_bp, matte.windows[0].shape_token),
            (8_000, 2),
            "the second window shifts down to index 0"
        );

        let effect = document.tracks[0].clips[0].effects[0].clone();
        let removal = matte_remove_window_operations(ClipId(10), &effect, 0);
        apply(&mut document, &removal, "Remove the last window");
        assert_eq!(stored_matte(&document).window_count, 0);
        let effect = document.tracks[0].clips[0].effects[0].clone();
        assert!(matte_remove_window_operations(ClipId(10), &effect, 0).is_empty());

        for index in 0..MATTE_WINDOW_LIMIT {
            let effect = document.tracks[0].clips[0].effects[0].clone();
            let batch = matte_add_window_operations(ClipId(10), &effect);
            assert!(!batch.is_empty(), "window {index} must be addable");
            apply(&mut document, &batch, "an Add window up to the limit");
        }
        let effect = document.tracks[0].clips[0].effects[0].clone();
        assert!(
            matte_add_window_operations(ClipId(10), &effect).is_empty(),
            "a fifth window is not offered"
        );
        assert_eq!(stored_matte(&document).window_count, MATTE_WINDOW_LIMIT);
    }

    /// An added window resets a slot an earlier removal left behind, so a new
    /// window is never the ghost of a deleted one.
    #[test]
    fn an_added_window_never_inherits_a_removed_window_s_values() {
        let mut document = matte_document("primary_correction");
        let effect = document.tracks[0].clips[0].effects[0].clone();
        apply(
            &mut document,
            &matte_add_window_operations(ClipId(10), &effect),
            "Add window",
        );
        apply(
            &mut document,
            &[
                effect_param_operation(
                    ClipId(10),
                    EffectId(1),
                    "matte_window0_center_x_basis_points",
                    -4_000,
                ),
                effect_param_operation(
                    ClipId(10),
                    EffectId(1),
                    "matte_window0_feather_basis_points",
                    6_000,
                ),
            ],
            "a hand-placed window",
        );
        let effect = document.tracks[0].clips[0].effects[0].clone();
        apply(
            &mut document,
            &matte_remove_window_operations(ClipId(10), &effect, 0),
            "Remove window 0",
        );
        let effect = document.tracks[0].clips[0].effects[0].clone();
        apply(
            &mut document,
            &matte_add_window_operations(ClipId(10), &effect),
            "Add window again",
        );
        let window = stored_matte(&document).windows[0];
        assert_eq!(
            window,
            MatteWindowParams::NEUTRAL,
            "the re-added window is the descriptor neutral, not the removed one"
        );
    }

    /// The qualifier writer covers the whole leg and core accepts it.
    #[test]
    fn the_qualifier_writer_covers_every_qualifier_parameter() {
        for name in MATTE_QUALIFIER_PARAMETERS {
            assert!(
                is_matte_parameter(name),
                "{name} must be a real CC5 matte parameter"
            );
        }
        let mut document = matte_document("color_curves");
        let tuned = MatteQualifierParams {
            enabled: 1,
            hue_center_cd: 3_000,
            hue_width_cd: 1_500,
            hue_softness_cd: 1_000,
            sat_low_bp: 2_000,
            sat_high_bp: 9_000,
            sat_softness_bp: 1_000,
            luma_low_bp: 1_000,
            luma_high_bp: 8_000,
            luma_softness_bp: 500,
        };
        let operations = matte_qualifier_operations(ClipId(10), EffectId(1), &tuned);
        assert_eq!(operations.len(), MATTE_QUALIFIER_PARAMETERS.len());
        apply(&mut document, &operations, "a tuned qualifier");
        assert_eq!(stored_matte(&document).qualifier, tuned);

        let effect = document.tracks[0].clips[0].effects[0].clone();
        let reset =
            matte_qualifier_operations(ClipId(10), effect.id, &MatteQualifierParams::NEUTRAL);
        apply(&mut document, &reset, "Reset qualifier");
        assert_eq!(
            stored_matte(&document).qualifier,
            MatteQualifierParams::NEUTRAL
        );
    }

    /// CC5 §6's coalesce keys, verbatim, and the parameters each gesture owns.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn overlay_gestures_use_the_contract_keys_and_write_only_their_own_parameters() {
        assert_eq!(
            matte_window_move_coalesce_key(ClipId(3), EffectId(8), 2),
            "matte_window_move:3:8:2"
        );
        assert_eq!(
            matte_window_resize_coalesce_key(ClipId(3), EffectId(8), 2),
            "matte_window_resize:3:8:2"
        );
        assert_eq!(
            matte_window_rotate_coalesce_key(ClipId(3), EffectId(8), 2),
            "matte_window_rotate:3:8:2"
        );
        assert_eq!(
            matte_mix_coalesce_key(ClipId(3), EffectId(8)),
            "matte_mix:3:8"
        );
        assert_eq!(
            matte_gesture_coalesce_key(MatteHit::Move, ClipId(3), EffectId(8), 0),
            "matte_window_move:3:8:0"
        );
        assert_eq!(
            matte_gesture_coalesce_key(
                MatteHit::Resize(crate::matte_overlay_ui::MatteHandle::TopLeft),
                ClipId(3),
                EffectId(8),
                1
            ),
            "matte_window_resize:3:8:1"
        );
        assert_eq!(
            matte_gesture_coalesce_key(MatteHit::Rotate, ClipId(3), EffectId(8), 3),
            "matte_window_rotate:3:8:3"
        );
        assert_ne!(
            matte_window_move_coalesce_key(ClipId(3), EffectId(8), 0),
            matte_window_move_coalesce_key(ClipId(3), EffectId(8), 1),
            "two windows of one node must never merge into one undo entry"
        );

        let window = MatteWindowParams {
            center_x_bp: 6_000,
            center_y_bp: 4_000,
            half_width_bp: 1_000,
            half_height_bp: 900,
            rotation_cd: 1_234,
            ..MatteWindowParams::NEUTRAL
        };
        let moved =
            matte_window_drag_operations(ClipId(3), EffectId(8), 0, MatteHit::Move, &window);
        assert_eq!(
            moved,
            vec![
                effect_param_operation(
                    ClipId(3),
                    EffectId(8),
                    "matte_window0_center_x_basis_points",
                    6_000
                ),
                effect_param_operation(
                    ClipId(3),
                    EffectId(8),
                    "matte_window0_center_y_basis_points",
                    4_000
                ),
            ],
            "a move writes exactly two parameters (CC5 §6)"
        );
        assert_eq!(
            matte_window_drag_operations(
                ClipId(3),
                EffectId(8),
                0,
                MatteHit::Resize(crate::matte_overlay_ui::MatteHandle::Right),
                &window
            ),
            vec![effect_param_operation(
                ClipId(3),
                EffectId(8),
                "matte_window0_half_width_basis_points",
                1_000
            )],
            "an edge handle writes one axis"
        );
        assert_eq!(
            matte_window_drag_operations(
                ClipId(3),
                EffectId(8),
                0,
                MatteHit::Resize(crate::matte_overlay_ui::MatteHandle::BottomRight),
                &window
            )
            .len(),
            2,
            "a corner handle writes both axes"
        );
        assert_eq!(
            matte_window_drag_operations(ClipId(3), EffectId(8), 0, MatteHit::Rotate, &window),
            vec![effect_param_operation(
                ClipId(3),
                EffectId(8),
                "matte_window0_rotation_centidegrees",
                1_234
            )]
        );
    }

    /// One gesture is one undo entry: the release frame stays inside it, and a
    /// discrete edit in the same frame drops the key.
    #[test]
    fn a_matte_gesture_is_one_undo_entry_including_its_release_frame() {
        let window = MatteWindowParams::NEUTRAL;
        let key = matte_window_move_coalesce_key(ClipId(3), EffectId(8), 0);
        let mut edits = InspectorEdits::default();
        edits.begin_gesture();
        for centre in [5_100, 5_200, 5_300] {
            let moved = MatteWindowParams {
                center_x_bp: centre,
                ..window
            };
            edits.extend_live(
                matte_window_drag_operations(ClipId(3), EffectId(8), 0, MatteHit::Move, &moved),
                key.clone(),
            );
        }
        assert_eq!(edits.operations().len(), 6, "two parameters per frame");
        assert_eq!(
            edits.coalesce_key(),
            Some(key.as_str()),
            "the release frame must not open a second undo entry"
        );
        assert!(edits.gesture_started);

        let mut mix = InspectorEdits::default();
        mix.push_live(
            effect_param_operation(ClipId(3), EffectId(8), "matte_mix_basis_points", 6_000),
            matte_mix_coalesce_key(ClipId(3), EffectId(8)),
        );
        assert_eq!(mix.coalesce_key(), Some("matte_mix:3:8"));

        // A discrete edit in the same frame is not part of the gesture.
        mix.push(effect_param_operation(
            ClipId(3),
            EffectId(8),
            "matte_invert",
            1,
        ));
        assert_eq!(mix.coalesce_key(), None);
    }

    #[test]
    fn track_window_selects_the_clicked_window_without_writing_keys() {
        use crate::ix1_tests::{click_text, layout_text_position};

        let mut document = matte_document("primary_correction");
        for _ in 0..2 {
            let clip = &document.tracks[0].clips[0];
            let add = matte_add_window_operations(clip.id, &clip.effects[0]);
            apply(&mut document, &add, "add a window");
        }
        let clip = &document.tracks[0].clips[0];
        let effect = &clip.effects[0];
        let params = MatteParams::from_effect(effect);
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut edits = InspectorEdits::default();
        let mut draw = |ui: &mut egui::Ui| {
            matte_window_row(ui, clip, effect, 1, &params, false, &mut edits);
        };
        let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
        let at = layout_text_position(&output, |label| label == MATTE_TRACK_BUTTON_LABEL);
        let _ = click_text(&ctx, at, egui::PointerButton::Primary, draw);
        assert_eq!(edits.matte_selected_window(), Some((1, 2)));
        assert_eq!(
            edits.track_window,
            Some((MatteTarget::new(clip.id, effect.id), 1))
        );
        assert!(edits.operations().is_empty());

        let node = MatteTarget::new(clip.id, effect.id);
        let (mut app, _engine) = crate::app::in1_tests::in1_harness(document.clone());
        app.focused_mut().selected_clip = Some(node.clip);
        app.submit_inspector_edits(edits);
        app.assert_tracking_setup(node, 1);
        assert_eq!(*app.focused().document, document);
        crate::app::in1_tests::in1_shutdown(&mut app);
    }

    #[test]
    fn the_chosen_node_stays_active_until_its_card_closes_or_another_is_selected() {
        let first = MatteTarget::new(ClipId(1), EffectId(7));
        let second = MatteTarget::new(ClipId(1), EffectId(8));
        let mut edits = InspectorEdits::default();
        edits.record_matte_expanded(first);
        edits.record_matte_expanded(second);
        assert_eq!(edits.active_matte(Some(first)), Some(first));
        edits.matte_choice = Some(second);
        assert_eq!(edits.active_matte(Some(first)), Some(second));
        let mut collapsed = InspectorEdits::default();
        collapsed.record_matte_expanded(first);
        assert_eq!(collapsed.active_matte(Some(second)), Some(first));
    }

    /// The window writer and the parameter table agree on order, so a shift
    /// cannot silently write a centre into a half-extent.
    #[test]
    fn the_window_writer_matches_the_descriptor_order() {
        let window = MatteWindowParams {
            shape_token: 2,
            center_x_bp: 1,
            center_y_bp: 2,
            half_width_bp: 3,
            half_height_bp: 4,
            rotation_cd: 5,
            feather_bp: 6,
            invert: 1,
        };
        let names = kinewright_core::matte_window_parameter_names(1).expect("window 1");
        let operations = matte_window_edit_operations(
            ClipId(10),
            EffectId(1),
            1,
            &window,
            &MatteWindowParams::NEUTRAL,
        );
        assert_eq!(operations.len(), names.len());
        for (operation, (name, value)) in operations
            .iter()
            .zip(names.iter().zip(matte_window_values(&window)))
        {
            assert_eq!(
                operation,
                &effect_param_operation(ClipId(10), EffectId(1), name, value)
            );
        }
        for (name, suffix) in names.iter().zip([
            "_shape_token",
            "_center_x_basis_points",
            "_center_y_basis_points",
            "_half_width_basis_points",
            "_half_height_basis_points",
            "_rotation_centidegrees",
            "_feather_basis_points",
            "_invert",
        ]) {
            assert!(name.ends_with(suffix), "{name} must end with {suffix}");
        }
        assert!(
            matte_window_edit_operations(
                ClipId(10),
                EffectId(1),
                MATTE_WINDOW_LIMIT,
                &window,
                &MatteWindowParams::NEUTRAL,
            )
            .is_empty()
        );

        assert!(
            matte_window_edit_operations(ClipId(10), EffectId(1), 1, &window, &window).is_empty(),
            "an unchanged slot is not rewritten"
        );
        let moved = MatteWindowParams {
            center_x_bp: window.center_x_bp + 100,
            ..window
        };
        assert_eq!(
            matte_window_edit_operations(ClipId(10), EffectId(1), 1, &moved, &window),
            [effect_param_operation(
                ClipId(10),
                EffectId(1),
                names[1],
                moved.center_x_bp
            )],
            "only the control that moved is written"
        );
    }

    /// CC5 §6: the section is collapsed by default, so a CC4 project's
    /// inspector is unchanged and the viewer keeps today's behaviour; an
    /// expanded section reports itself, which is the only thing that gives the
    /// viewer pointer input.
    #[test]
    fn the_matte_section_is_collapsed_by_default_and_reports_its_expansion() {
        let ctx = egui::Context::default();
        let clip = look_clip(vec![colour_effect(1, "color_wheels")]);
        let effect = clip.effects[0].clone();
        let mut header_id = None;

        let mut edits = InspectorEdits::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            header_id = Some(matte_section_id(clip.id, effect.id));
            matte_section(ui, &Document::default(), &clip, &effect, &mut edits);
        });
        assert_eq!(
            edits.active_matte(None),
            None,
            "a collapsed section leaves the viewer alone"
        );
        assert_eq!(edits.matte_selected_window(), None);
        assert!(
            edits.operations().is_empty(),
            "drawing the card writes nothing to the document"
        );

        let header_id = header_id.expect("the section drew a header");
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
            &ctx, header_id, false,
        );
        state.set_open(true);
        state.store(&ctx);

        // The header animates open, so the report lands within a few frames.
        let mut reported = None;
        for _ in 0..20 {
            let mut edits = InspectorEdits::default();
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                matte_section(ui, &Document::default(), &clip, &effect, &mut edits);
            });
            if let Some(target) = edits.active_matte(None) {
                assert!(
                    edits.operations().is_empty(),
                    "an expanded section still writes nothing on its own"
                );
                reported = Some(target);
                break;
            }
        }
        assert_eq!(
            reported,
            Some(MatteTarget::new(clip.id, effect.id)),
            "an expanded section names the node it belongs to"
        );
    }

    /// Draw one colour node's card exactly as `color_stage_section` dispatches
    /// it, with its matte section — if it has one — forced open, and report
    /// what the card told the viewer.
    ///
    /// The section is opened by storing the `CollapsingState` under the id the
    /// card will build, then re-running until the header's open animation has
    /// settled, which is how `the_matte_section_is_collapsed_by_default...`
    /// already drives it.
    fn matte_expansion_reported_by_card(name: &str) -> Option<MatteTarget> {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let effect = colour_effect(1, name);
        let clip = look_clip(vec![effect.clone()]);
        let kind = ColorNodeKind::from_effect_name(name).expect("a registered colour node");
        let document = look_document(vec![effect.clone()], Vec::new());
        let availability = BTreeMap::new();
        let qc_clipping = crate::color_qc_ui::ColorQcNodeClipping::default();

        let draw = |ui: &mut egui::Ui, edits: &mut InspectorEdits| {
            let looks = LookInspectorContext {
                at: TimeCode::ZERO,
                document: &document,
                availability: &availability,
                qc_clipping: &qc_clipping,
                store_unavailable: None,
            };
            match kind {
                ColorNodeKind::Primary => {
                    primary_correction_section(ui, &clip, &effect, &looks, edits);
                }
                ColorNodeKind::Wheels => {
                    color_wheels_section(ui, &clip, &effect, 0, &looks, edits);
                }
                ColorNodeKind::Curves => {
                    color_curves_section(ui, &clip, &effect, 0, &looks, edits);
                }
                ColorNodeKind::TechnicalLut | ColorNodeKind::CreativeLook => {
                    lut_node_section(ui, &clip, &effect, kind, 0, &looks, edits);
                }
            }
        };

        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
            &ctx,
            matte_section_id(clip.id, effect.id),
            false,
        );
        state.set_open(true);
        state.store(&ctx);

        // The header animates open, so the report lands within a few frames.
        for _ in 0..20 {
            let mut edits = InspectorEdits::default();
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| draw(ui, &mut edits));
            if let Some(target) = edits.active_matte(None) {
                return Some(target);
            }
        }
        None
    }

    /// Every string one colour node's card paints, with the QC clipping
    /// snapshot it was given.
    fn painted_colour_node_card(
        name: &str,
        qc_clipping: &crate::color_qc_ui::ColorQcNodeClipping,
    ) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let effect = colour_effect(1, name);
        let clip = look_clip(vec![effect.clone()]);
        let kind = ColorNodeKind::from_effect_name(name).expect("a registered colour node");
        let document = look_document(vec![effect.clone()], Vec::new());
        let availability = BTreeMap::new();
        let mut edits = InspectorEdits::default();

        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let looks = LookInspectorContext {
                at: TimeCode::ZERO,
                document: &document,
                availability: &availability,
                qc_clipping,
                store_unavailable: None,
            };
            match kind {
                ColorNodeKind::Primary => {
                    primary_correction_section(ui, &clip, &effect, &looks, &mut edits);
                }
                ColorNodeKind::Wheels => {
                    color_wheels_section(ui, &clip, &effect, 0, &looks, &mut edits);
                }
                ColorNodeKind::Curves => {
                    color_curves_section(ui, &clip, &effect, 0, &looks, &mut edits);
                }
                ColorNodeKind::TechnicalLut | ColorNodeKind::CreativeLook => {
                    lut_node_section(ui, &clip, &effect, kind, 0, &looks, &mut edits);
                }
            }
        });
        assert!(
            edits.operations().is_empty(),
            "drawing a card writes nothing to the document"
        );
        crate::theme::painted_text(&output)
    }

    /// CC6 §8.3: the clipping contribution reaches the colour node's own card,
    /// with the frame it was measured at, and only when there is one.
    ///
    /// Rendered headless rather than asserted through `line_for` alone: the
    /// line has to be *drawn* by the card the operator is looking at, and a
    /// card that never calls it would pass every test of the string.
    #[test]
    fn a_colour_node_card_draws_its_clipping_contribution_line() {
        let clipping = crate::color_qc_ui::ColorQcNodeClipping::from_entries(
            12,
            vec![
                (ClipId(10), EffectId(1), 903, 41),
                // A node whose removal changed nothing, on the same report.
                (ClipId(10), EffectId(2), 0, 0),
            ],
        );
        let expected = "Clipping contribution: +903 bp range · +41 bp gamut (frame 12)";

        for name in ["primary_correction", "color_wheels", "color_curves"] {
            let painted = painted_colour_node_card(name, &clipping);
            assert!(
                painted.iter().any(|line| line == expected),
                "{name}'s card does not draw the clipping line:\n{painted:#?}"
            );

            let quiet =
                painted_colour_node_card(name, &crate::color_qc_ui::ColorQcNodeClipping::default());
            assert!(
                !quiet
                    .iter()
                    .any(|line| line.starts_with("Clipping contribution")),
                "{name}'s card invents a line with no report behind it:\n{quiet:#?}"
            );
        }
    }

    /// Every matte-capable card draws the section, and `technical_lut` does
    /// not: a partially applied source normalization is not a meaningful state
    /// (CC5 §2.1).
    ///
    /// Driven through the real cards rather than asserted against the core
    /// predicate: what matters is that the four kinds actually *render* a
    /// section the viewer can act on, and that the fifth renders none however
    /// hard the open state is forced.
    #[test]
    fn only_the_matte_capable_cards_render_a_section() {
        for name in MATTE_CAPABLE_KINDS {
            assert_eq!(
                matte_expansion_reported_by_card(name),
                Some(MatteTarget::new(ClipId(10), EffectId(1))),
                "{name}'s card must draw a matte section and report its expansion"
            );
        }
        assert_eq!(
            matte_expansion_reported_by_card("technical_lut"),
            None,
            "a technical input transform has no matte section to expand, so \
             forcing the id open reports nothing and the viewer stays inert"
        );
    }

    use kinewright_core::cc7_scenarios::{
        CC7_A_OPERATIONS, CC7_B1_OPERATIONS, CC7_B2_OPERATIONS, CC7_D_OPERATIONS,
        CC7_D2_OPERATIONS, CC7_LOG_CUBE_BYTES_REPORTED, CC7_LOG_CUBE_SIZE, CC7_LOG_CUBE_TITLE,
        CC7_LUT_ASSET_ID, CC7_MATCH_PROPOSAL_B, CC7_MATCH_PROPOSAL_C1, CC7_MATCH_PROPOSAL_C2,
        CC7_SECONDARY_SATURATION_PERCENT, CC7_SOURCE_FPS, CC7_SOURCE_FRAMES, CC7_SOURCE_HEIGHT,
        CC7_SOURCE_WIDTH, Cc7Operation, Cc7Scenario, cc7_b1_canonical_operations,
        cc7_canonical_operations, cc7_d2_canonical_operations, cc7_log_lut_asset,
        cc7_lut_backed_canonical_operations, cc7_spec, cc7_target_clip,
    };

    /// The CC7 §2.3.4 / §2.3.5 document a scenario's canonical batch applies
    /// to: its clips in timeline order, each 60 frames, carrying no effects.
    ///
    /// Every number here comes from `cc7_scenarios`; CC7 §2.1 forbids
    /// restating one as a literal, which is why the raster, the rate, and the
    /// clip ids are all read off the spec.
    fn cc7_base_document(scenario: Cc7Scenario) -> Document {
        let spec = cc7_spec(scenario);
        let fps = Rational::new(CC7_SOURCE_FPS, 1).expect("the CC7 rate is valid");
        let length = TimeCode(i64::from(CC7_SOURCE_FRAMES));
        let mut media_pool = Vec::with_capacity(spec.clips.len());
        let mut clips = Vec::with_capacity(spec.clips.len());
        for (index, clip) in spec.clips.iter().enumerate() {
            let asset = AssetId(u64::try_from(index).expect("a CC7 clip index fits") + 1);
            media_pool.push(MediaAsset {
                remote_locator: None,
                id: asset,
                path: PathBuf::from(format!("cc7-{}-{index}.mkv", spec.id)),
                name: format!("{} {index}", spec.title),
                duration: length,
                fps,
                kind: MediaKind::Video,
                resolution: Some((CC7_SOURCE_WIDTH, CC7_SOURCE_HEIGHT)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            });
            clips.push(Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(clip.clip_id),
                asset,
                source_range: TimeCode::ZERO..length,
                content: ClipContent::Media,
                timeline_start: TimeCode(
                    i64::try_from(index).expect("a CC7 clip index fits") * length.0,
                ),
                effects: Vec::new(),
                transition_in: None,
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            });
        }
        Document {
            media_pool,
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips,
            }],
            color_context: kinewright_core::ColorContext::default(),
            fps,
            resolution: (CC7_SOURCE_WIDTH, CC7_SOURCE_HEIGHT),
            duration: TimeCode(
                i64::try_from(spec.clips.len()).expect("a CC7 clip count fits") * length.0,
            ),
            ..Document::default()
        }
    }

    /// Feed a batch through core one operation at a time, so every
    /// intermediate document is a legal project — the CC7 §6 rule, and the
    /// shape `every_curve_edit_batch_is_accepted_by_core_in_order` uses.
    fn cc7_apply_in_order(document: &mut Document, operations: &[Operation]) {
        for operation in operations {
            kinewright_core::apply_batch(document, std::slice::from_ref(operation))
                .unwrap_or_else(|error| panic!("core rejected {operation:?}: {error}"));
        }
        document
            .validate()
            .expect("the document a person authored is valid");
    }

    /// The canonical document: the scenario's clips plus its canonical batch.
    fn cc7_canonical_document(scenario: Cc7Scenario, canonical: &[Operation]) -> Document {
        let mut document = cc7_base_document(scenario);
        cc7_apply_in_order(&mut document, canonical);
        document
    }

    /// The same batch with every inserted node stripped of its values.
    ///
    /// This is the document a person is looking at before they touch a
    /// control: the node exists, at the index and under the id the canonical
    /// batch gives it, and stores nothing. Deriving it from the canonical
    /// batch rather than writing a second literal is what keeps the seed
    /// honest — a person who then writes exactly the canonical values must
    /// land exactly the canonical document.
    fn cc7_unvalued(operations: &[Operation]) -> Vec<Operation> {
        operations
            .iter()
            .map(|operation| match operation {
                Operation::InsertEffect {
                    clip,
                    index,
                    effect,
                } => Operation::InsertEffect {
                    clip: *clip,
                    index: *index,
                    effect: Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: effect.id,
                        name: effect.name.clone(),
                        parameters: BTreeMap::new(),
                        keyframes: BTreeMap::new(),
                    },
                },
                other => other.clone(),
            })
            .collect()
    }

    /// The document a person starts from, and the clip and node their card is
    /// drawn against.
    fn cc7_seeded(scenario: Cc7Scenario, canonical: &[Operation]) -> (Document, Clip, Effect) {
        let mut document = cc7_base_document(scenario);
        cc7_apply_in_order(&mut document, &cc7_unvalued(canonical));
        let clip = document
            .clip(cc7_target_clip(scenario))
            .expect("the scenario's target clip")
            .clone();
        let effect = clip
            .effects
            .first()
            .expect("the seeded canonical node")
            .clone();
        (document, clip, effect)
    }

    /// The `(name, value)` pairs one batch of `SetEffectParam`s writes.
    ///
    /// A map rather than a list: independent parameter writes commute, so CC7
    /// §6 compares them order-insensitively, while the names and the values
    /// stay exact.
    fn cc7_written(operations: &[Operation]) -> BTreeMap<String, i64> {
        operations
            .iter()
            .map(|operation| match operation {
                Operation::SetEffectParam {
                    name,
                    value: ParamValue::Integer(value),
                    ..
                } => (name.clone(), *value),
                other => panic!("a person's control writes SetEffectParam, not {other:?}"),
            })
            .collect()
    }

    /// The parameters one canonical node carries, in the same shape.
    fn cc7_expected(node: &Cc7Operation) -> BTreeMap<String, i64> {
        node.parameters
            .iter()
            .map(|(name, value)| ((*name).to_owned(), *value))
            .collect()
    }

    /// One frame of a live slider gesture, exactly as
    /// `primary_correction_section` records it: the operation the control
    /// builds, under the parameter's own coalesce key so the whole drag is one
    /// undo entry.
    fn cc7_primary_drag(clip: &Clip, effect: &Effect, name: &str, value: i64) -> Vec<Operation> {
        let key = primary_coalesce_key(clip.id, effect.id, name);
        let mut gesture = InspectorEdits::default();
        gesture.begin_gesture();
        gesture.push_live(
            effect_param_operation(clip.id, effect.id, name, value),
            key.clone(),
        );
        assert_eq!(
            gesture.coalesce_key(),
            Some(key.as_str()),
            "{name}'s drag must land as one undo entry"
        );
        gesture.operations().to_vec()
    }

    /// One frame of a discrete matte edit — a checkbox, or a `DragValue` typed
    /// rather than dragged — as `matte_section_body` and
    /// `matte_integer_control` record it.
    fn cc7_matte_edit(clip: &Clip, effect: &Effect, name: &str, value: i64) -> Vec<Operation> {
        let mut edits = InspectorEdits::default();
        edits.push(effect_param_operation(clip.id, effect.id, name, value));
        assert_eq!(
            edits.coalesce_key(),
            None,
            "{name} is a discrete edit and is never coalesced"
        );
        edits.operations().to_vec()
    }

    /// Draw one primary-correction card headlessly and return every string it
    /// painted, asserting that merely drawing it writes nothing.
    fn cc7_painted_primary_card(document: &Document, clip: &Clip, effect: &Effect) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let availability = BTreeMap::new();
        let qc_clipping = crate::color_qc_ui::ColorQcNodeClipping::default();
        let mut edits = InspectorEdits::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let looks = LookInspectorContext {
                at: TimeCode::ZERO,
                document,
                availability: &availability,
                qc_clipping: &qc_clipping,
                store_unavailable: None,
            };
            primary_correction_section(ui, clip, effect, &looks, &mut edits);
        });
        assert!(
            edits.operations().is_empty(),
            "drawing the card writes nothing to the document"
        );
        crate::theme::painted_text(&output)
    }

    /// Draw the **real** primary-correction card and return what it painted
    /// together with what it wrote (CC7 §6 (b), R2-MAJ-4).
    ///
    /// `egui::Slider` defaults to `SliderClamping::Always`, so
    /// `Slider::new(&mut value, parameter.min..=parameter.max)` at
    /// `inspector_ui.rs:2159` clamps the card's local `value` into the
    /// descriptor's range in place before it paints (`egui-0.35.0`
    /// `slider.rs:597-604`, `:950-955`). The card's own readout at `:2168` is
    /// then formatted from that clamped local, so drawing the section over an
    /// out-of-range stored value measures **the range the section passes**
    /// rather than a replica of the expression that builds it.
    ///
    /// The clamp does **not** reach `slider.changed()`: `get_value` clamps on
    /// the way in as well, so `old_value == value` and `mark_changed` is never
    /// called (`slider.rs:951-966`). The card therefore shows the bound and
    /// writes nothing, which is why the operations are returned and asserted
    /// empty rather than compared to a batch.
    fn cc7_painted_card_and_edits(
        document: &Document,
        clip: &Clip,
        effect: &Effect,
    ) -> (Vec<String>, Vec<Operation>) {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let availability = BTreeMap::new();
        let qc_clipping = crate::color_qc_ui::ColorQcNodeClipping::default();
        let mut edits = InspectorEdits::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let looks = LookInspectorContext {
                at: TimeCode::ZERO,
                document,
                availability: &availability,
                qc_clipping: &qc_clipping,
                store_unavailable: None,
            };
            primary_correction_section(ui, clip, effect, &looks, &mut edits);
        });
        (
            crate::theme::painted_text(&output),
            edits.operations().to_vec(),
        )
    }

    /// The bound one matte control offers, asserted to be a **registered**
    /// descriptor range rather than `matte_parameter_range`'s inert
    /// `value..=value` fallback for a name the node does not register, which
    /// `contains` would satisfy trivially (R2 minor 17).
    fn cc7_matte_range(effect: &Effect, name: &str, value: i64) -> std::ops::RangeInclusive<i64> {
        let parameter = kinewright_core::effect_descriptor(&effect.name)
            .and_then(|descriptor| descriptor.parameter(name))
            .unwrap_or_else(|| panic!("{name} must be a registered {} control", effect.name));
        let range = matte_parameter_range(effect, name, value);
        assert_eq!(
            (*range.start(), *range.end()),
            (parameter.min, parameter.max),
            "{name}'s control must offer the descriptor's own bound, not the inert fallback"
        );
        range
    }

    /// A value one code away from `value`, kept inside `range` so the failing
    /// direction is a wrong number rather than a rejected one.
    fn cc7_off_by_one(range: &std::ops::RangeInclusive<i64>, value: i64) -> i64 {
        if value < *range.end() {
            value + 1
        } else {
            value - 1
        }
    }

    /// Draw one node's matte section body headlessly — the section CC7 §6
    /// names for (d), (d2) and (f) — and return every string it painted.
    fn cc7_painted_matte_body(clip: &Clip, effect: &Effect) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let params = MatteParams::from_effect(effect);
        let mut edits = InspectorEdits::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            matte_section_body(ui, clip, effect, &params, &Document::default(), &mut edits);
        });
        assert!(
            edits.operations().is_empty(),
            "drawing the matte section writes nothing to the document"
        );
        crate::theme::painted_text(&output)
    }

    fn cc7_assert_painted(painted: &[String], needles: &[&str], what: &str) {
        for needle in needles {
            assert!(
                painted.iter().any(|line| line == needle),
                "{what} does not draw {needle:?}:\n{painted:#?}"
            );
        }
    }

    /// Every primary-correction value is inside the bound the person's own
    /// slider offers, which is the descriptor's (CC7 §6, scenario (b)).
    fn cc7_primary_parameter(name: &str) -> &'static EffectParameterDescriptor {
        let descriptor = EFFECT_DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.name == "primary_correction")
            .expect("the CC1 primary_correction descriptor");
        assert!(
            should_render_effect_parameter(descriptor, name),
            "{name} must be one of the card's own sliders"
        );
        descriptor
            .parameter(name)
            .unwrap_or_else(|| panic!("{name} is a primary_correction control"))
    }

    /// CC7 §6 (a): a person balances the second interview camera by moving
    /// three primary sliders, and lands exactly the document the planner's
    /// proposal commits.
    ///
    /// Both directions: the same three controls set one code away from the
    /// proposal build a batch that is **not** the canonical one, so the
    /// comparison is a measurement rather than a tautology.
    #[test]
    fn cc7_a_a_person_can_author_the_matched_primary_by_hand() {
        let scenario = Cc7Scenario::MixedCamera;
        let canonical = cc7_canonical_operations(scenario);
        let (mut document, clip, effect) = cc7_seeded(scenario, &canonical);

        let painted = cc7_painted_primary_card(&document, &clip, &effect);
        cc7_assert_painted(
            &painted,
            &["Primary correction", "Exposure", "Temperature", "Tint"],
            "the primary correction card",
        );

        assert_eq!(
            cc7_expected(&CC7_A_OPERATIONS[0]),
            BTreeMap::from([
                (
                    "exposure_milli_stops".to_owned(),
                    CC7_MATCH_PROPOSAL_B.exposure_milli_stops
                ),
                (
                    "temperature_percent".to_owned(),
                    CC7_MATCH_PROPOSAL_B.temperature_percent
                ),
                ("tint_percent".to_owned(), CC7_MATCH_PROPOSAL_B.tint_percent),
            ])
        );

        let mut batch = Vec::new();
        for (name, value) in CC7_A_OPERATIONS[0].parameters {
            let parameter = cc7_primary_parameter(name);
            assert!(
                (parameter.min..=parameter.max).contains(value),
                "{name} = {value} is outside the slider's own bound"
            );
            batch.extend(cc7_primary_drag(&clip, &effect, name, *value));
        }
        assert_eq!(cc7_written(&batch), cc7_expected(&CC7_A_OPERATIONS[0]));

        cc7_apply_in_order(&mut document, &batch);
        assert_eq!(
            document,
            cc7_canonical_document(scenario, &canonical),
            "the person's three drags land the canonical (a) document"
        );

        // The failing direction: one code off on the temperature slider.
        let (mut wrong_document, wrong_clip, wrong_effect) = cc7_seeded(scenario, &canonical);
        let mut wrong = Vec::new();
        for (name, value) in CC7_A_OPERATIONS[0].parameters {
            let authored = if *name == "temperature_percent" {
                value + 1
            } else {
                *value
            };
            wrong.extend(cc7_primary_drag(&wrong_clip, &wrong_effect, name, authored));
        }
        assert_ne!(
            cc7_written(&wrong),
            cc7_expected(&CC7_A_OPERATIONS[0]),
            "a wrong slider value must not build the canonical batch"
        );
        cc7_apply_in_order(&mut wrong_document, &wrong);
        assert_ne!(
            wrong_document,
            cc7_canonical_document(scenario, &canonical),
            "and it must not land the canonical document either"
        );
    }

    /// CC7 §6 (b): the person meets the same clamp the planner published.
    ///
    /// `temperature_percent` is bounded `-100..=100` by its descriptor
    /// (`effect.rs:571-585`), and the card builds its slider from that bound,
    /// so C2's raw `+248` cannot be authored by hand any more than it can be
    /// proposed. Both (b1), which needs no clamp, and (b2), whose stored value
    /// **is** the clamp, are authored and applied.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc7_b_the_temperature_slider_stops_where_the_planner_clamps() {
        let scenario = Cc7Scenario::WhiteBalance;
        let parameter = cc7_primary_parameter("temperature_percent");

        let raw = CC7_MATCH_PROPOSAL_C2
            .temperature_unrounded_delta
            .expect("C2's proposal clamped");
        let mut typed = raw;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add(
                egui::Slider::new(&mut typed, parameter.min..=parameter.max)
                    .text(primary_parameter_label("temperature_percent"))
                    .integer(),
            );
        });
        assert!(
            raw > parameter.max,
            "C2's raw delta must be outside the control the person has"
        );
        assert_eq!(
            typed, CC7_MATCH_PROPOSAL_C2.temperature_percent,
            "the slider stops exactly where the planner clamped"
        );
        let clamped: Vec<bool> = [
            CC7_MATCH_PROPOSAL_B,
            CC7_MATCH_PROPOSAL_C1,
            CC7_MATCH_PROPOSAL_C2,
        ]
        .iter()
        .map(|proposal| proposal.temperature_clamped)
        .collect();
        assert_eq!(
            clamped,
            vec![false, false, true],
            "only C2 asks for more temperature than the control has"
        );
        assert!(
            (parameter.min..=parameter.max).contains(&CC7_MATCH_PROPOSAL_C1.temperature_percent),
            "C1 is recoverable inside the same control"
        );

        // (b2): the committed document, whose temperature value is the clamp.
        let canonical = cc7_canonical_operations(scenario);
        let (mut document, clip, effect) = cc7_seeded(scenario, &canonical);

        {
            let (raw_document, raw_clip, mut raw_effect) = cc7_seeded(scenario, &canonical);
            raw_effect
                .parameters
                .insert("temperature_percent".to_owned(), ParamValue::Integer(raw));
            let (painted_raw, written_raw) =
                cc7_painted_card_and_edits(&raw_document, &raw_clip, &raw_effect);
            let clamped_readout = primary_parameter_readout(
                "temperature_percent",
                CC7_MATCH_PROPOSAL_C2.temperature_percent,
            );
            let raw_readout = primary_parameter_readout("temperature_percent", raw);
            assert!(
                painted_raw.contains(&clamped_readout),
                "the card must read out the planner's clamp {clamped_readout}:\n{painted_raw:#?}"
            );
            assert!(
                !painted_raw.contains(&raw_readout),
                "the card must not offer C2's raw {raw_readout}:\n{painted_raw:#?}"
            );
            assert!(
                written_raw.is_empty(),
                "the clamp is what the person is shown, not an edit the card makes: \
                 {written_raw:?}"
            );
            let (painted_neutral, written_neutral) =
                cc7_painted_card_and_edits(&document, &clip, &effect);
            assert!(
                painted_neutral
                    .iter()
                    .any(|line| *line == primary_parameter_readout("temperature_percent", 0)),
                "the untouched card reads out the descriptor neutral:\n{painted_neutral:#?}"
            );
            assert!(
                !painted_neutral.contains(&clamped_readout),
                "the untouched card must not already read out the clamp:\n{painted_neutral:#?}"
            );
            assert!(
                written_neutral.is_empty(),
                "drawing the card writes nothing"
            );
        }

        let painted = cc7_painted_primary_card(&document, &clip, &effect);
        cc7_assert_painted(
            &painted,
            &["Exposure", "Temperature", "Tint"],
            "the primary correction card",
        );
        let mut batch = Vec::new();
        for (name, value) in CC7_B2_OPERATIONS[0].parameters {
            let bound = cc7_primary_parameter(name);
            assert!((bound.min..=bound.max).contains(value));
            batch.extend(cc7_primary_drag(&clip, &effect, name, *value));
        }
        assert_eq!(cc7_written(&batch), cc7_expected(&CC7_B2_OPERATIONS[0]));
        cc7_apply_in_order(&mut document, &batch);
        assert_eq!(document, cc7_canonical_document(scenario, &canonical));

        // (b1): the recoverable candidate, a second (b) document (A-E2).
        let b1 = cc7_b1_canonical_operations();
        let (mut b1_document, b1_clip, b1_effect) = cc7_seeded(scenario, &b1);
        let mut b1_batch = Vec::new();
        for (name, value) in CC7_B1_OPERATIONS[0].parameters {
            let bound = cc7_primary_parameter(name);
            assert!((bound.min..=bound.max).contains(value));
            b1_batch.extend(cc7_primary_drag(&b1_clip, &b1_effect, name, *value));
        }
        assert_eq!(cc7_written(&b1_batch), cc7_expected(&CC7_B1_OPERATIONS[0]));
        cc7_apply_in_order(&mut b1_document, &b1_batch);
        assert_eq!(b1_document, cc7_canonical_document(scenario, &b1));
        assert_ne!(
            b1_document,
            cc7_canonical_document(scenario, &canonical),
            "(b1) and (b2) are two documents, not one"
        );

        let (mut wrong_document, wrong_clip, wrong_effect) = cc7_seeded(scenario, &canonical);
        let mut wrong = Vec::new();
        for (name, value) in CC7_B2_OPERATIONS[0].parameters {
            let bound = cc7_primary_parameter(name);
            let authored = if *name == "temperature_percent" {
                cc7_off_by_one(&(bound.min..=bound.max), *value)
            } else {
                *value
            };
            wrong.extend(cc7_primary_drag(&wrong_clip, &wrong_effect, name, authored));
        }
        assert_ne!(
            cc7_written(&wrong),
            cc7_expected(&CC7_B2_OPERATIONS[0]),
            "a temperature one code off the clamp is not the canonical batch"
        );
        cc7_apply_in_order(&mut wrong_document, &wrong);
        assert_ne!(
            wrong_document,
            cc7_canonical_document(scenario, &canonical),
            "and it must not land the canonical (b2) document either"
        );
    }

    /// CC7 §6 (c): `Look → Import LUT…` on a selected clip registers the asset
    /// and binds one `technical_lut` at the input stage, carrying **only**
    /// `lut_asset_id` — `input_encoding_token = 0` is the descriptor neutral
    /// and is not stored.
    ///
    /// The `.cube`'s digest is a property of the generated file, which the app
    /// crate never reads; the same digest is handed to both sides, so what is
    /// measured here is that the app's `into_lut_asset` mapping and
    /// `cc7_log_lut_asset` produce the same record, and that the batch shape
    /// is the canonical one.
    #[test]
    fn cc7_c_a_person_can_import_and_bind_the_technical_lut() {
        let scenario = Cc7Scenario::LogLike;
        let sha256 = "c7".repeat(32);
        let source_path = "/cc7/log-inverse.cube";
        let byte_len = u64::try_from(CC7_LOG_CUBE_BYTES_REPORTED).expect("a byte count fits");
        let import = kinewright_media::LutAssetImport {
            sha256: sha256.clone(),
            title: CC7_LOG_CUBE_TITLE.to_owned(),
            kind: kinewright_core::LutAssetKind::Cube3d,
            size: CC7_LOG_CUBE_SIZE,
            byte_len,
            domain_min_millionths: [0, 0, 0],
            domain_max_millionths: [1_000_000, 1_000_000, 1_000_000],
            source_path: source_path.to_owned(),
        };
        let asset = cc7_log_lut_asset(&sha256, byte_len, source_path);
        let canonical = cc7_lut_backed_canonical_operations(scenario, asset.clone());

        let mut document = cc7_base_document(scenario);
        let clip = document
            .clip(cc7_target_clip(scenario))
            .expect("the log clip")
            .id;
        let batch = crate::media_workflow::lut_import_operations(
            &document,
            import,
            WorkingSpace::Sdr709,
            &crate::media_workflow::LutImportIntent::Apply {
                clip: Some(clip),
                stage: ColorStage::Input,
            },
        )
        .expect("the import batch builds");
        assert_eq!(batch.target_lost, None);
        assert_eq!(batch.asset, asset);
        assert_eq!(
            batch.operations, canonical,
            "the person's import batch is the canonical (c) batch"
        );
        assert_eq!(batch.asset.id, CC7_LUT_ASSET_ID);

        cc7_apply_in_order(&mut document, &batch.operations);
        assert_eq!(document, cc7_canonical_document(scenario, &canonical));

        let node = document
            .clip(clip)
            .expect("the log clip")
            .effects
            .first()
            .expect("the technical_lut the import bound")
            .clone();
        assert_eq!(
            node.parameters.keys().collect::<Vec<_>>(),
            vec![LUT_ASSET_ID_PARAMETER],
        );
        assert_eq!(LutNodeParams::from_effect(&node).input_encoding_token, 0);
    }

    /// CC7 §6 (d): a person types the same nine qualifier bands the agent's
    /// `derive_qualifier_from_sample` produced, turns the matte and the
    /// qualifier on, and pulls saturation down — the app has no eyedropper and
    /// CC7 adds none.
    ///
    /// The node stores **ten** matte parameters, not nine (A-E5): the nine
    /// derived bands plus `matte_qualifier_enabled`, whose neutral is `0`.
    #[test]
    fn cc7_d_a_person_can_author_the_product_qualifier_by_hand() {
        let scenario = Cc7Scenario::ProductAndSkin;
        let canonical = cc7_canonical_operations(scenario);
        let (mut document, clip, effect) = cc7_seeded(scenario, &canonical);

        let painted = cc7_painted_matte_body(&clip, &effect);
        let mut needles = vec!["Enable matte", "Qualifier (HSL)", "Reset qualifier"];
        needles.extend(MATTE_QUALIFIER_LABELS);
        cc7_assert_painted(&painted, &needles, "the matte section");

        let expected = cc7_expected(&CC7_D_OPERATIONS[0]);
        let matte_names: Vec<&str> = expected
            .keys()
            .filter(|name| is_matte_parameter(name))
            .map(String::as_str)
            .collect();
        let mut owned = vec![MATTE_ENABLED_PARAMETER];
        owned.extend(MATTE_QUALIFIER_PARAMETERS);
        owned.sort_unstable();
        assert_eq!(
            matte_names, owned,
            "(d) is the qualifier leg, and no window"
        );

        let mut batch = Vec::new();
        batch.extend(cc7_matte_edit(
            &clip,
            &effect,
            MATTE_ENABLED_PARAMETER,
            expected[MATTE_ENABLED_PARAMETER],
        ));
        batch.extend(cc7_matte_edit(
            &clip,
            &effect,
            MATTE_QUALIFIER_PARAMETERS[0],
            expected[MATTE_QUALIFIER_PARAMETERS[0]],
        ));
        for name in MATTE_QUALIFIER_PARAMETERS.iter().skip(1) {
            let value = expected[*name];
            assert!(
                cc7_matte_range(&effect, name, value).contains(&value),
                "{name} = {value} is outside the control the person has"
            );
            batch.extend(cc7_matte_edit(&clip, &effect, name, value));
        }
        let saturation = cc7_primary_parameter("saturation_percent");
        assert_eq!(
            expected["saturation_percent"],
            CC7_SECONDARY_SATURATION_PERCENT
        );
        assert!(
            (saturation.min..=saturation.max).contains(&CC7_SECONDARY_SATURATION_PERCENT),
            "the secondary's saturation is inside the card's own slider"
        );
        batch.extend(cc7_primary_drag(
            &clip,
            &effect,
            "saturation_percent",
            CC7_SECONDARY_SATURATION_PERCENT,
        ));

        assert_eq!(cc7_written(&batch), expected);
        cc7_apply_in_order(&mut document, &batch);
        assert_eq!(
            document,
            cc7_canonical_document(scenario, &canonical),
            "the typed qualifier lands the canonical (d) document"
        );

        let mistyped = MATTE_QUALIFIER_PARAMETERS[1];
        let (mut wrong_document, wrong_clip, wrong_effect) = cc7_seeded(scenario, &canonical);
        let mut wrong = Vec::new();
        for (name, value) in &expected {
            let authored = if name == mistyped {
                cc7_off_by_one(&cc7_matte_range(&wrong_effect, name, *value), *value)
            } else {
                *value
            };
            if is_matte_parameter(name) {
                wrong.extend(cc7_matte_edit(&wrong_clip, &wrong_effect, name, authored));
            } else {
                wrong.extend(cc7_primary_drag(&wrong_clip, &wrong_effect, name, authored));
            }
        }
        assert_ne!(
            cc7_written(&wrong),
            expected,
            "a qualifier band one code off is not the canonical batch"
        );
        cc7_apply_in_order(&mut wrong_document, &wrong);
        assert_ne!(
            wrong_document,
            cc7_canonical_document(scenario, &canonical),
            "and it must not land the canonical (d) document either"
        );
    }

    /// CC7 §6 (d2): the window-only node is a separate document (R-B4), and a
    /// person authors it with `Add window` plus five typed values.
    ///
    /// `matte_window0_shape_token = 1` is the rect's descriptor neutral, so
    /// the card never writes it and the canonical node never stores it
    /// (A-E3) — asserted here, so a merge of (d) and (d2) fails on the
    /// document rather than silently measuring the wrong coverage.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc7_d2_a_person_can_author_the_window_only_matte_by_hand() {
        let scenario = Cc7Scenario::ProductAndSkin;
        let canonical = cc7_d2_canonical_operations();
        let (mut document, clip, effect) = cc7_seeded(scenario, &canonical);
        let names = kinewright_core::matte_window_parameter_names(0).expect("window 0's names");

        // The row's nine controls and its two actions are all drawn.
        let painted = cc7_painted_matte_body(&clip, &effect);
        cc7_assert_painted(
            &painted,
            &["Enable matte", "Add window"],
            "the matte section",
        );
        let row = {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut edits = InspectorEdits::default();
            let params = MatteParams {
                window_count: 1,
                ..MatteParams::NEUTRAL
            };
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                matte_window_row(ui, &clip, &effect, 0, &params, false, &mut edits);
            });
            assert!(
                edits.operations().is_empty(),
                "drawing the window row writes nothing"
            );
            crate::theme::painted_text(&output)
        };
        cc7_assert_painted(
            &row,
            &[
                "W0",
                "Rect",
                "Ellipse",
                "Centre X",
                "Centre Y",
                "Half width",
                "Half height",
                "Rotation (cd)",
                "Feather",
                "Invert",
                "Select in viewer",
                MATTE_TRACK_BUTTON_LABEL,
                "Remove",
            ],
            "the window row",
        );

        let mut batch = matte_add_window_operations(clip.id, &effect);
        assert_eq!(
            cc7_written(&batch),
            BTreeMap::from([
                (MATTE_ENABLED_PARAMETER.to_owned(), 1),
                (MATTE_WINDOW_COUNT_PARAMETER.to_owned(), 1),
            ])
        );

        let expected = cc7_expected(&CC7_D2_OPERATIONS[0]);
        for index in [0_usize, 5, 7] {
            assert!(
                !expected.contains_key(names[index]),
                "{} is at its descriptor neutral and must not be stored",
                names[index]
            );
        }
        for index in [1_usize, 2, 3, 4, 6] {
            let name = names[index];
            let value = expected[name];
            assert!(
                cc7_matte_range(&effect, name, value).contains(&value),
                "{name} = {value} is outside the control the person has"
            );
            batch.extend(cc7_matte_edit(&clip, &effect, name, value));
        }
        batch.extend(cc7_primary_drag(
            &clip,
            &effect,
            "saturation_percent",
            expected["saturation_percent"],
        ));

        assert_eq!(cc7_written(&batch), expected);
        cc7_apply_in_order(&mut document, &batch);
        assert_eq!(
            document,
            cc7_canonical_document(scenario, &canonical),
            "`Add window` plus five typed values lands the canonical (d2) document"
        );

        // And it is a different document from (d)'s qualifier-only node.
        let d = cc7_canonical_operations(scenario);
        assert_ne!(
            document,
            cc7_canonical_document(scenario, &d),
            "(d) and (d2) are two nodes and two documents (R-B4)"
        );

        let node = document
            .clip(cc7_target_clip(scenario))
            .expect("the target clip")
            .effects
            .first()
            .expect("the window-only node");
        let resolved = MatteParams::from_effect(node);
        assert_eq!(resolved.window_count, 1);
        assert_eq!(
            resolved.windows[0].shape_token,
            MatteWindowParams::NEUTRAL.shape_token
        );
        assert_eq!(
            resolved.windows[0].feather_bp,
            expected["matte_window0_feather_basis_points"]
        );
        assert_eq!(resolved.qualifier, MatteQualifierParams::NEUTRAL);
    }

    #[test]
    fn cc7_f_a_person_can_track_a_colour_window() {
        use kinewright_agent::{matte_tracking, tracked_graphics::TrackingProgress};
        use kinewright_core::{
            Analysis,
            cc7_scenarios::{
                CC7_NODE_EFFECT_ID, CC7_TRACK_STEP_FRAMES, CC7_TRACK_SURVIVING_SAMPLE_FRAMES,
            },
        };
        use kinewright_media::{
            FfmpegMediaEngine, cc7_sources::cc7_tracked_source, test_support::single_clip_document,
        };

        let source = cc7_tracked_source();
        let media = FfmpegMediaEngine::legacy_fixture().unwrap();
        let mut document = single_clip_document(media.probe(source.path()).unwrap());
        let scenario = Cc7Scenario::TrackedSecondary;
        let expected = cc7_canonical_operations(scenario);
        apply(&mut document, &expected[..1], "seed the correction");
        let clip = &document.tracks[0].clips[0];
        let painted = cc7_painted_matte_body(clip, &clip.effects[0]);
        cc7_assert_painted(&painted, &[MATTE_TRACK_BUTTON_LABEL], "tracked window");
        // Stop at the final visible sample, before the square disappears.
        let range = matte_tracking::Range {
            first: CC7_TRACK_SURVIVING_SAMPLE_FRAMES[0],
            last: *CC7_TRACK_SURVIVING_SAMPLE_FRAMES.last().unwrap(),
            step: CC7_TRACK_STEP_FRAMES,
        };
        let plan = matte_tracking::plan(
            &document,
            &media,
            cc7_target_clip(scenario),
            CC7_NODE_EFFECT_ID,
            0,
            range,
            &TrackingProgress::default(),
        )
        .unwrap();
        assert_eq!(plan.operations, expected[1..]);
    }

    fn envelope_fixture() -> AutomationCurve {
        AutomationCurve {
            motion: None,
            keyframes: vec![
                Keyframe {
                    at: TimeCode::ZERO,
                    value: -120,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
                Keyframe {
                    at: TimeCode(15),
                    value: -60,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                },
                Keyframe {
                    at: TimeCode(29),
                    value: 0,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            ],
        }
    }

    /// Run one frame of the `ENVELOPE` block and return what it painted, what
    /// it wrote, and where it laid its two buttons out.
    fn envelope_frame(
        ctx: &egui::Context,
        curve: Option<&AutomationCurve>,
        events: Vec<egui::Event>,
        rects: &mut Vec<(String, egui::Rect)>,
        time: f64,
    ) -> (Vec<String>, InspectorEdits) {
        let mut pending = InspectorEdits::default();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                let _ = crate::mixer_ui::take_strip_rects();
                envelope_block(ui, ClipId(2), curve, 30, 15, -30, &mut pending);
            },
        );
        *rects = crate::mixer_ui::take_strip_rects();
        (crate::theme::painted_text(&output), pending)
    }

    /// AU4 §7 B10: the block paints the key list in tenth-dB and a frame of
    /// painting writes nothing.
    #[test]
    fn the_envelope_block_paints_its_keys_in_tenth_db_and_writes_nothing() {
        let curve = envelope_fixture();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut rects = Vec::new();
        let (painted, pending) = envelope_frame(&ctx, Some(&curve), Vec::new(), &mut rects, 0.02);
        assert!(
            pending.operations().is_empty(),
            "painting the ENVELOPE block writes no operation: {:?}",
            pending.operations()
        );
        for expected in [
            ENVELOPE_SECTION_LABEL,
            ENVELOPE_ADD_KEY,
            ENVELOPE_CLEAR,
            "15",
            "29",
            " f",
            "-120",
            "-60",
            "Hold",
            "Linear",
        ] {
            assert!(
                painted.iter().any(|text| text == expected),
                "the ENVELOPE block paints {expected:?}; it painted {painted:?}"
            );
        }

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let (empty, pending) = envelope_frame(&ctx, None, Vec::new(), &mut rects, 0.02);
        assert!(pending.operations().is_empty());
        assert!(
            empty.iter().any(|text| text == ENVELOPE_EMPTY_NOTE),
            "a clip with no curve says so: {empty:?}"
        );
    }

    /// AU4 §7 B10: `Clear` sends `SetClipGainEnvelope { curve: None }`, and
    /// `+ Key at playhead` seeds the curve from the parked gain.
    #[test]
    fn the_envelope_block_clears_with_a_null_curve_and_seeds_at_the_playhead() {
        fn press(curve: Option<&AutomationCurve>, button: &str) -> Vec<Operation> {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut rects = Vec::new();
            let _ = envelope_frame(&ctx, curve, Vec::new(), &mut rects, 0.02);
            let point = rects
                .iter()
                .find(|(name, _)| name == button)
                .unwrap_or_else(|| panic!("the block lays out `{button}`: {rects:?}"))
                .1
                .center();
            let _ = envelope_frame(
                &ctx,
                curve,
                vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                &mut rects,
                0.04,
            );
            let (_, pending) = envelope_frame(
                &ctx,
                curve,
                vec![egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                &mut rects,
                0.06,
            );
            pending.operations().to_vec()
        }

        let curve = envelope_fixture();
        assert_eq!(
            press(Some(&curve), "envelope_clear"),
            [Operation::SetClipGainEnvelope {
                clip: ClipId(2),
                curve: None,
            }],
            "`Clear` sends the null curve, which is what clears the owner"
        );
        let seeded = press(None, "envelope_add_key");
        assert_eq!(
            seeded,
            [Operation::SetClipGainEnvelope {
                clip: ClipId(2),
                curve: Some(AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode(15),
                        value: -30,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                }),
            }],
            "`+ Key at playhead` seeds one key at the playhead, holding the parked gain"
        );
    }

    /// AU4 §7 B10 and rule 120: a value drag on an existing key coalesces
    /// under `envelope:{clip}`, and every other edit here is discrete.
    #[test]
    fn an_envelope_value_drag_coalesces_under_the_rubber_bands_key() {
        assert_eq!(envelope_coalesce_key(ClipId(2)), "envelope:2");
        let curve = envelope_fixture();

        // The pure fold the row and the band share.
        let dragged = KeyframeRowAction {
            edited: Some(Keyframe {
                at: TimeCode(15),
                value: -90,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }),
            removed: false,
            live: true,
            gesture_started: false,
        };
        let CurveWrite::Set(next) = apply_keyframe_row_action(&curve, 1, &dragged, -600..=120, 0)
            .expect("the row asked for a change")
        else {
            panic!("a value drag is not a clear");
        };
        assert_eq!(next.keyframes[1].value, -90);
        let mut pending = InspectorEdits::default();
        pending.push_live(
            Operation::SetClipGainEnvelope {
                clip: ClipId(2),
                curve: Some(next),
            },
            envelope_coalesce_key(ClipId(2)),
        );
        assert_eq!(
            pending.coalesce_key(),
            Some("envelope:2"),
            "so the list's drag shares one undo entry with the band's"
        );
    }

    /// AU4 §7 B10 and rule 119: the slider shows and edits the parked gain.
    #[test]
    fn the_clip_gain_slider_stays_editable_while_the_envelope_rides() {
        use crate::ix1_tests::{click_text, layout_text_position};

        let mut clip = media_clip(ClipId(2), AssetId(1), None);
        clip.audio_gain_tenth_db = -30;
        clip.audio_gain_curve = Some(Box::new(envelope_fixture()));
        clip.audio_fade_in_frames = TimeCode(3);
        clip.audio_fade_out_frames = TimeCode(7);
        let mut document = super::mo2_parity::mo2_document(clip.clone());
        document.media_pool[0].kind = MediaKind::AudioVideo;

        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut pending = InspectorEdits::default();
        let mut draw =
            |ui: &mut egui::Ui| clip_audio_controls(ui, &document, &clip, 15, &mut pending);
        let output = ctx.run_ui(egui::RawInput::default(), &mut draw);
        let painted = theme::painted_text(&output);
        for label in ["KEYFRAMED", ENVELOPE_KEYFRAMED_NOTE] {
            assert!(painted.iter().any(|text| text == label), "missing {label}");
        }
        let gain = layout_text_position(&output, |text| text == "-3.0 dB");
        let _ = click_text(&ctx, gain, egui::PointerButton::Primary, &mut draw);
        let _ = ctx.run_ui(
            egui::RawInput {
                events: vec![
                    egui::Event::Text("-4.5".into()),
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            draw,
        );

        assert_eq!(
            pending.operations(),
            [Operation::SetClipAudio {
                clip: clip.id,
                gain_tenth_db: -45,
                fade_in_frames: clip.audio_fade_in_frames,
                fade_out_frames: clip.audio_fade_out_frames,
            }]
        );
        apply(&mut document, pending.operations(), "edit parked gain");
        let edited = document.clip(clip.id).unwrap();
        assert_eq!(edited.audio_gain_tenth_db, -45);
        assert_eq!(edited.audio_gain_curve, clip.audio_gain_curve);
    }

    /// AU4 §5.4 rule 114 and §5.5: the shared pure fold, provable with no
    /// window.
    #[test]
    fn the_keyframe_row_fold_keeps_the_curve_ordered_and_clears_on_the_last_key() {
        let curve = envelope_fixture();
        // A frame dragged past its neighbour stops one frame short of it.
        let past = KeyframeRowAction {
            edited: Some(Keyframe {
                at: TimeCode(99),
                value: -60,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }),
            ..KeyframeRowAction::default()
        };
        let CurveWrite::Set(next) =
            apply_keyframe_row_action(&curve, 1, &past, -600..=120, 0).unwrap()
        else {
            panic!("this row asks for a value, not a clear");
        };
        assert_eq!(next.keyframes[1].at, TimeCode(28));
        // And a value past the owner's range clamps to it.
        let loud = KeyframeRowAction {
            edited: Some(Keyframe {
                at: TimeCode(15),
                value: 9_999,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }),
            ..KeyframeRowAction::default()
        };
        let CurveWrite::Set(next) =
            apply_keyframe_row_action(&curve, 1, &loud, -600..=120, 0).unwrap()
        else {
            panic!("this row asks for a value, not a clear");
        };
        assert_eq!(next.keyframes[1].value, 120);
        // A committed typed return is still intent. The queue owns equality.
        let same = KeyframeRowAction {
            edited: Some(curve.keyframes[1]),
            ..KeyframeRowAction::default()
        };
        let Some(CurveWrite::Set(requested)) =
            apply_keyframe_row_action(&curve, 1, &same, -600..=120, 0)
        else {
            panic!("committed typed return");
        };
        assert_eq!(requested, curve);
        // Removing one of three drops one key.
        let remove = KeyframeRowAction {
            removed: true,
            ..KeyframeRowAction::default()
        };
        let CurveWrite::Set(next) =
            apply_keyframe_row_action(&curve, 1, &remove, -600..=120, 0).unwrap()
        else {
            panic!("this row asks for a value, not a clear");
        };
        assert_eq!(next.keyframes.len(), 2);
        // Removing the last one clears the owner: an empty curve is invalid.
        let single = AutomationCurve {
            motion: None,
            keyframes: vec![curve.keyframes[0]],
        };
        assert_eq!(
            apply_keyframe_row_action(&single, 0, &remove, -600..=120, 0),
            Some(CurveWrite::Clear)
        );

        // `upsert_keyframe` adds or replaces, keeping the list sorted.
        let seeded = upsert_keyframe(None, TimeCode(9), -40);
        assert_eq!(seeded.keyframes.len(), 1);
        let inserted = upsert_keyframe(Some(&curve), TimeCode(9), -40);
        assert_eq!(inserted.keyframes.len(), 4);
        assert_eq!(inserted.keyframes[1].at, TimeCode(9));
        let replaced = upsert_keyframe(Some(&curve), TimeCode(15), 55);
        assert_eq!(replaced.keyframes.len(), 3);
        assert_eq!(replaced.keyframes[1].value, 55);
    }

    /// MO1 R22: one `opacity` effect with a `percent` curve riding keys at
    /// −20 (kept outside a head trim), 0 and 15, plus static 80.
    pub(super) fn motion_opacity_effect() -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(5),
            name: "opacity".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(80))]),
            keyframes: BTreeMap::from([(
                "percent".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode(-20),
                            value: 0,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode::ZERO,
                            value: 50,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(15),
                            value: 100,
                            interpolation: KeyframeInterpolation::EaseInOut,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            )]),
        }
    }

    /// MO1 R22: the motion names are cards; colour, audio and unknown
    /// names stay where they are.
    #[test]
    fn motion_effects_table_names_the_motion_cards() {
        for name in MOTION_EFFECT_NAMES {
            assert!(is_motion_effect(name), "{name}");
            assert_eq!(
                is_effect_insertable(name),
                name != kinewright_core::MODEL_EFFECT,
                "{name}"
            );
        }
        for (name, shown) in [
            ("gaussian_blur", "Gaussian blur"),
            ("glow", "Glow"),
            ("drop_shadow", "Drop shadow"),
        ] {
            assert!(is_motion_effect(name), "{name}");
            assert_eq!(effect_display_name(name), shown);
        }
        for name in [
            "saturation",
            "primary_correction",
            "audio_gain",
            "no_such_effect",
        ] {
            assert!(!is_motion_effect(name), "{name}");
        }
    }

    /// MO1 R22: narrow ranges ride sliders, the wide transform rows numeric
    /// drags, with the cut at a span of 500.
    #[test]
    fn motion_slider_rule_splits_on_span() {
        assert!(motion_param_is_slider(0, 100));
        assert!(motion_param_is_slider(-100, 100));
        assert!(motion_param_is_slider(0, 500));
        assert!(!motion_param_is_slider(0, 501));
        assert!(!motion_param_is_slider(-36_000, 36_000));
        assert!(!motion_param_is_slider(0, 10_000));
        assert!(!motion_param_is_slider(100, 40_000));
    }

    /// MO1 R22: auto-keying — an edit on a keyframed param upserts the
    /// dragged value at the playhead (keeping an existing key's
    /// interpolation there); a curve-free param writes its static.
    #[test]
    fn auto_key_upserts_the_dragged_value_and_statics_write_through() {
        let effect = motion_opacity_effect();
        let curve = effect.keyframes.get("percent");
        // A fresh frame rides Linear.
        let keyed = motion_static_operation(
            ClipId(2),
            EffectId(5),
            "percent",
            90,
            curve,
            TimeCode(9),
            0..=100,
        );
        let Operation::UpsertEffectKeyframe { key, name, .. } = keyed else {
            panic!("a keyframed edit auto-keys: {keyed:?}");
        };
        assert_eq!(name, "percent");
        assert_eq!((key.at, key.value), (TimeCode(9), 90));
        assert_eq!(key.interpolation, KeyframeInterpolation::Linear);
        // An existing key keeps its interpolation but takes the new value.
        let rekeyed = motion_static_operation(
            ClipId(2),
            EffectId(5),
            "percent",
            10,
            curve,
            TimeCode(15),
            0..=100,
        );
        let Operation::UpsertEffectKeyframe { key, .. } = rekeyed else {
            panic!("a keyframed edit auto-keys: {rekeyed:?}");
        };
        assert_eq!((key.at, key.value), (TimeCode(15), 10));
        assert_eq!(key.interpolation, KeyframeInterpolation::EaseInOut);
        // Past-range drags clamp to the descriptor.
        let clamped = motion_static_operation(
            ClipId(2),
            EffectId(5),
            "percent",
            9_999,
            curve,
            TimeCode(9),
            0..=100,
        );
        let Operation::UpsertEffectKeyframe { key, .. } = clamped else {
            panic!("a keyframed edit auto-keys: {clamped:?}");
        };
        assert_eq!(key.value, 100);
        // And a curve-free param writes its static, untouched.
        assert_eq!(
            motion_static_operation(
                ClipId(2),
                EffectId(5),
                "percent",
                70,
                None,
                TimeCode(9),
                0..=100
            ),
            Operation::SetEffectParam {
                clip: ClipId(2),
                effect: EffectId(5),
                name: "percent".to_owned(),
                value: ParamValue::Integer(70),
            }
        );
    }

    /// MO1 R22: `+ Key at playhead` holds the playhead value — evaluated
    /// with a curve, the parked fallback without — clamped to range.
    #[test]
    fn plus_key_holds_the_playhead_value_or_the_fallback() {
        let effect = motion_opacity_effect();
        let curve = effect.keyframes.get("percent");
        // Between 0 (50) and 15 (100), linear: 50 + 50/15 × 9 = 80.
        let held = motion_plus_key(curve, TimeCode(9), 80, 0..=100);
        assert_eq!((held.at, held.value), (TimeCode(9), 80));
        assert_eq!(held.interpolation, KeyframeInterpolation::Linear);
        // On an existing key: its interpolation, the evaluated value.
        let on_key = motion_plus_key(curve, TimeCode(15), 80, 0..=100);
        assert_eq!(on_key.interpolation, KeyframeInterpolation::EaseInOut);
        assert_eq!(on_key.value, 100);
        // Curve-free: the parked fallback, clamped.
        let seeded = motion_plus_key(None, TimeCode(9), 9_999, 0..=100);
        assert_eq!((seeded.at, seeded.value), (TimeCode(9), 100));
    }

    /// N5 K4: auto-keying onto an existing key keeps its tangents — the
    /// replacement key is the same key with a new value.
    #[test]
    fn auto_key_onto_an_existing_key_keeps_its_tangents() {
        let curve = AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(9),
                value: 50,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: -3,
                tangent_out: 7,
            }],
        };
        let Operation::UpsertEffectKeyframe { key, .. } = motion_static_operation(
            ClipId(1),
            EffectId(1),
            "percent",
            60,
            Some(&curve),
            TimeCode(9),
            0..=100,
        ) else {
            panic!("a curved param auto-keys");
        };
        assert_eq!((key.value, key.tangent_in, key.tangent_out), (60, -3, 7));
        let plus = motion_plus_key(Some(&curve), TimeCode(9), 80, 0..=100);
        assert_eq!((plus.tangent_in, plus.tangent_out), (-3, 7));
    }

    /// N5 K4: keying needs the playhead over the clip — frame 0 counts,
    /// the frame past the end does not.
    #[test]
    fn keying_needs_the_playhead_over_the_clip() {
        assert!(frame_in_clip(TimeCode(0), TimeCode(30)));
        assert!(frame_in_clip(TimeCode(29), TimeCode(30)));
        assert!(!frame_in_clip(TimeCode(-1), TimeCode(30)));
        assert!(!frame_in_clip(TimeCode(30), TimeCode(30)));
        assert!(!frame_in_clip(TimeCode(9), TimeCode::ZERO));
    }

    /// MO1 R22 + N5 K4: nav neighbours skip the current frame, vanish at
    /// the ends, and never leave the clip — kept-outside keys are skipped.
    #[test]
    fn neighbor_frames_skip_current_and_vanish_at_the_ends() {
        let frames = [-20, 0, 15, 29, 45];
        assert_eq!(motion_neighbor_frames(&frames, 9, 30), (Some(0), Some(15)));
        assert_eq!(motion_neighbor_frames(&frames, 15, 30), (Some(0), Some(29)));
        assert_eq!(motion_neighbor_frames(&frames, 5, 30), (Some(0), Some(15)));
        assert_eq!(motion_neighbor_frames(&frames, 0, 30), (None, Some(15)));
        assert_eq!(motion_neighbor_frames(&frames, 29, 30), (Some(15), None));
        assert_eq!(motion_neighbor_frames(&frames, -30, 30), (None, Some(0)));
        assert_eq!(motion_neighbor_frames(&[], 9, 30), (None, None));
    }

    /// MO1 R22: one card's frames union its params with the `enabled`
    /// sibling, sorted and deduplicated.
    #[test]
    fn card_frames_union_params_with_the_enabled_sibling() {
        let mut effect = motion_opacity_effect();
        effect.enabled_curve = Some(AutomationCurve {
            motion: None,
            keyframes: vec![
                Keyframe {
                    at: TimeCode(15),
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                },
                Keyframe {
                    at: TimeCode(29),
                    value: 0,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            ],
        });
        assert_eq!(motion_card_frames(&effect), [-20, 0, 15, 29]);
    }

    /// MO1 R22/R17: the clip-enable toggle follows links — a solo clip
    /// writes one toggle, a linked pair an atomic batch of two.
    #[test]
    fn clip_enable_toggle_follows_links() {
        let mut solo = curves_document();
        solo.tracks[0].clips[0].id = ClipId(2);
        assert_eq!(
            clip_enable_toggle_operations(&solo, ClipId(2), false, TimeCode(9)),
            [Operation::SetClipEnabled {
                clip: ClipId(2),
                enabled: false,
            }]
        );
        let mut linked = curves_document();
        linked.tracks[0].clips[0].id = ClipId(2);
        linked.tracks[0].clips[0].link = Some(LinkId(1));
        let mut partner = media_clip(ClipId(3), AssetId(1), Some(LinkId(1)));
        partner.timeline_start = TimeCode::ZERO;
        linked.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![partner],
        });
        assert_eq!(
            clip_enable_toggle_operations(&linked, ClipId(2), false, TimeCode(9)),
            [
                Operation::SetClipEnabled {
                    clip: ClipId(2),
                    enabled: false,
                },
                Operation::SetClipEnabled {
                    clip: ClipId(3),
                    enabled: false,
                },
            ]
        );
    }

    /// MO1 R22: the generalised fold keeps negative frames under the
    /// keep-outside floor, clamps them under the audio floor, and carries
    /// the stored tangents through untouched.
    #[test]
    fn the_generalised_fold_keeps_negatives_and_tangents() {
        let curve = AutomationCurve {
            motion: None,
            keyframes: vec![
                Keyframe {
                    at: TimeCode(-20),
                    value: 0,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 7,
                    tangent_out: 9,
                },
                Keyframe {
                    at: TimeCode::ZERO,
                    value: 50,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            ],
        };
        // A negative key edited under the motion floor stays negative.
        let nudge = KeyframeRowAction {
            edited: Some(Keyframe {
                at: TimeCode(-18),
                value: 10,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }),
            ..KeyframeRowAction::default()
        };
        let CurveWrite::Set(next) =
            apply_keyframe_row_action(&curve, 0, &nudge, 0..=100, -MAX_KEY_FRAME_OFFSET).unwrap()
        else {
            panic!("a value edit is not a clear");
        };
        assert_eq!(next.keyframes[0].at, TimeCode(-18));
        assert_eq!(next.keyframes[0].value, 10);
        assert_eq!(
            (next.keyframes[0].tangent_in, next.keyframes[0].tangent_out),
            (7, 9),
            "the stored tangents ride the edit"
        );
        // Under the audio floor the same edit clamps to zero.
        let CurveWrite::Set(clamped) =
            apply_keyframe_row_action(&curve, 0, &nudge, 0..=100, 0).unwrap()
        else {
            panic!("a value edit is not a clear");
        };
        assert_eq!(clamped.keyframes[0].at, TimeCode::ZERO);
        // A frame dragged past its neighbour stops one short, below zero too.
        let past = KeyframeRowAction {
            edited: Some(Keyframe {
                at: TimeCode(99),
                value: 0,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }),
            ..KeyframeRowAction::default()
        };
        let CurveWrite::Set(next) =
            apply_keyframe_row_action(&curve, 0, &past, 0..=100, -MAX_KEY_FRAME_OFFSET).unwrap()
        else {
            panic!("a value edit is not a clear");
        };
        assert_eq!(next.keyframes[0].at, TimeCode(-1));
    }

    /// MO1 R22: motion drags coalesce per control on their own keys, and a
    /// Reset-effect batch carries no key — one frame, one undo entry.
    #[test]
    fn motion_drags_coalesce_per_control_and_resets_batch_as_one() {
        let key = motion_coalesce_key(ClipId(2), EffectId(5), "percent");
        assert_eq!(key, "motion:2:5:percent");
        assert_ne!(
            key,
            motion_coalesce_key(ClipId(2), EffectId(5), "scale_percent"),
            "two params on one card must not merge into one undo entry"
        );
        assert_ne!(
            key,
            envelope_coalesce_key(ClipId(2)),
            "a motion drag must not merge with the envelope band's"
        );
        let mut drag = InspectorEdits::default();
        drag.begin_gesture();
        for value in [81, 82, 83] {
            drag.push_live(
                motion_static_operation(
                    ClipId(2),
                    EffectId(5),
                    "percent",
                    value,
                    None,
                    TimeCode(9),
                    0..=100,
                ),
                key.clone(),
            );
        }
        assert_eq!(drag.operations().len(), 3);
        assert_eq!(drag.coalesce_key(), Some(key.as_str()));
        assert!(drag.gesture_started);

        let mut reset = InspectorEdits::default();
        reset.push(effect_param_operation(
            ClipId(2),
            EffectId(5),
            "percent",
            100,
        ));
        reset.push(Operation::SetEffectEnabled {
            clip: ClipId(2),
            effect: EffectId(5),
            enabled: true,
        });
        assert_eq!(reset.operations().len(), 2);
        assert_eq!(
            reset.coalesce_key(),
            None,
            "a discrete batch is one undo entry without a gesture key"
        );
    }

    /// Run one frame of a MOTION card and return what it painted, what it
    /// wrote, and where it laid its controls out.
    #[allow(clippy::too_many_arguments)]
    fn motion_frame(
        ctx: &egui::Context,
        clip: &Clip,
        effect: &Effect,
        playhead_local: i64,
        clip_duration: TimeCode,
        keep_fit: bool,
        events: Vec<egui::Event>,
        rects: &mut Vec<(String, egui::Rect)>,
        time: f64,
    ) -> (Vec<String>, InspectorEdits) {
        let mut pending = InspectorEdits::default();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 900.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                let _ = crate::mixer_ui::take_strip_rects();
                let descriptor = EFFECT_DESCRIPTORS
                    .iter()
                    .find(|descriptor| descriptor.name == effect.name)
                    .expect("a registered motion effect");
                motion_effect_card(
                    ui,
                    clip,
                    effect,
                    descriptor,
                    playhead_local,
                    TimeCode(30),
                    clip_duration,
                    keep_fit,
                    &mut pending,
                );
            },
        );
        *rects = crate::mixer_ui::take_strip_rects();
        (crate::theme::painted_text(&output), pending)
    }

    /// Paint one MOTION frame's controls through down/up frames on `button`
    /// and return the release frame's edits. The `paint` closure owns its
    /// surface; rects travel by return so nothing is borrowed across frames.
    fn press_recorded(
        button: &str,
        mut paint: impl FnMut(Vec<egui::Event>, f64) -> (Vec<(String, egui::Rect)>, InspectorEdits),
    ) -> InspectorEdits {
        let (rects, _) = paint(Vec::new(), 0.02);
        let target = rects
            .iter()
            .find(|(name, _)| name == button)
            .unwrap_or_else(|| panic!("the surface lays out `{button}`: {rects:?}"))
            .1
            .center();
        let _ = paint(
            vec![
                egui::Event::PointerMoved(target),
                egui::Event::PointerButton {
                    pos: target,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            0.04,
        );
        let (_, pending) = paint(
            vec![egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            0.06,
        );
        pending
    }

    /// Press one recorded MOTION card control and return the frame's edits.
    pub(super) fn motion_press(
        clip: &Clip,
        effect: &Effect,
        playhead_local: i64,
        clip_duration: TimeCode,
        button: &str,
    ) -> InspectorEdits {
        motion_press_keep_fit(clip, effect, playhead_local, clip_duration, false, button)
    }

    /// Press one recorded MOTION card control on a (possibly fitted) still.
    fn motion_press_keep_fit(
        clip: &Clip,
        effect: &Effect,
        playhead_local: i64,
        clip_duration: TimeCode,
        keep_fit: bool,
        button: &str,
    ) -> InspectorEdits {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        press_recorded(button, |events, time| {
            let mut rects = Vec::new();
            let (_, pending) = motion_frame(
                &ctx,
                clip,
                effect,
                playhead_local,
                clip_duration,
                keep_fit,
                events,
                &mut rects,
                time,
            );
            (rects, pending)
        })
    }

    /// Press one recorded opacity percent-row control and return its ops.
    fn press_opacity_row_button(
        effect: &Effect,
        button: &str,
        playhead_local: i64,
    ) -> Vec<Operation> {
        let clip = media_clip(ClipId(2), AssetId(1), None);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        press_recorded(button, |events, time| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    let descriptor = EFFECT_DESCRIPTORS
                        .iter()
                        .find(|descriptor| descriptor.name == "opacity")
                        .expect("the opacity descriptor");
                    let parameter = descriptor
                        .parameters
                        .iter()
                        .find(|parameter| parameter.name == "percent")
                        .expect("the percent row");
                    motion_param_row(
                        ui,
                        clip.id,
                        effect,
                        parameter,
                        TimeCode(playhead_local),
                        TimeCode(30),
                        false,
                        &mut pending,
                    );
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        })
        .operations()
        .to_vec()
    }

    /// N5 K4: a focused keyframe row paints the selection wash behind it;
    /// an unfocused row paints none.
    #[test]
    fn focused_keyframe_row_paints_the_selection_wash() {
        fn washes(output: &egui::FullOutput) -> Vec<egui::Color32> {
            fn collect(shape: &egui::Shape, found: &mut Vec<egui::Color32>) {
                match shape {
                    egui::Shape::Rect(rect) => found.push(rect.fill),
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, found);
                        }
                    }
                    _ => {}
                }
            }
            let mut found = Vec::new();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut found);
            }
            found
        }

        let curve = AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(15),
                value: 100,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 0,
                tangent_out: 0,
            }],
        };
        for (focused, expected) in [(false, 0), (true, 1)] {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 200.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    keyframe_row(ui, "percent", &curve, 0, -MAX_KEY_FRAME_OFFSET, focused);
                },
            );
            let fills = washes(&output);
            assert_eq!(
                fills
                    .iter()
                    .filter(|fill| **fill == color::ACCENT_WASH)
                    .count(),
                expected,
                "focused={focused}: {fills:?}"
            );
        }
    }

    /// N5 K4: a lane diamond click's focus washes that key's row in the
    /// keyframe list — and only that clip's rows.
    #[test]
    fn lane_focus_washes_the_focused_key_row() {
        fn card_washes(ctx: &egui::Context, clip: &Clip, effect: &Effect) -> usize {
            fn collect(shape: &egui::Shape, found: &mut Vec<egui::Color32>) {
                match shape {
                    egui::Shape::Rect(rect) => found.push(rect.fill),
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, found);
                        }
                    }
                    _ => {}
                }
            }
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let descriptor = EFFECT_DESCRIPTORS
                        .iter()
                        .find(|descriptor| descriptor.name == effect.name)
                        .expect("the opacity descriptor");
                    let mut pending = InspectorEdits::default();
                    motion_effect_card(
                        ui,
                        clip,
                        effect,
                        descriptor,
                        9,
                        TimeCode(30),
                        TimeCode(30),
                        false,
                        &mut pending,
                    );
                },
            );
            let mut found = Vec::new();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut found);
            }
            found
                .iter()
                .filter(|fill| **fill == color::ACCENT_WASH)
                .count()
        }

        let effect = motion_opacity_effect();
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        // Differential pin: the slider's own trailing fill also paints a
        // wash, so focus must add exactly one more — and only for its clip.
        let baseline = card_washes(&ctx, &clip, &effect);
        ctx.data_mut(|data| {
            data.insert_temp(
                egui::Id::new(crate::timeline_ui::KEYFRAME_FOCUS_MEMORY_ID),
                (ClipId(2), TimeCode(15)),
            );
        });
        assert_eq!(card_washes(&ctx, &clip, &effect), baseline + 1);
        ctx.data_mut(|data| {
            data.insert_temp(
                egui::Id::new(crate::timeline_ui::KEYFRAME_FOCUS_MEMORY_ID),
                (ClipId(9), TimeCode(15)),
            );
        });
        assert_eq!(card_washes(&ctx, &clip, &effect), baseline);
    }

    /// N5 K4: a keyed control shows the value at the playhead — at local 5
    /// the 50→100 ramp reads 67, not the parked 80.
    #[test]
    fn keyed_control_shows_the_value_at_the_playhead() {
        let effect = motion_opacity_effect();
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut rects = Vec::new();
        let (painted, _) = motion_frame(
            &ctx,
            &clip,
            &effect,
            5,
            TimeCode(30),
            false,
            Vec::new(),
            &mut rects,
            0.02,
        );
        assert!(
            painted.iter().any(|text| text == "67"),
            "the control reads the ramp at local 5: {painted:?}"
        );
        assert!(
            painted.iter().all(|text| text != "80"),
            "the parked static is nowhere on the card: {painted:?}"
        );
    }

    /// N5 K4: "+ Key" with the playhead outside the clip writes nothing —
    /// the button is disabled there.
    #[test]
    fn plus_key_outside_the_clip_writes_nothing() {
        let effect = motion_opacity_effect();
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let pressed = motion_press(&clip, &effect, 45, TimeCode(30), "motion_add_key");
        assert!(pressed.operations().is_empty());
        let pressed = motion_press(&clip, &effect, -5, TimeCode(30), "motion_add_key");
        assert!(pressed.operations().is_empty());
    }

    /// N5 K4: a keyed toggle with the playhead outside the clip writes no
    /// key — but the same press over the clip does.
    #[test]
    fn keyed_toggle_outside_the_clip_writes_no_key() {
        let mut effect = motion_opacity_effect();
        effect.enabled_curve = Some(AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode::ZERO,
                value: 1,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        });
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let inside = motion_press(&clip, &effect, 9, TimeCode(30), "motion_toggle");
        assert!(
            inside.operations().iter().any(|operation| {
                matches!(
                    operation,
                    Operation::UpsertEffectKeyframe { name, .. } if name == "enabled"
                )
            }),
            "the press aims at the live toggle"
        );
        let outside = motion_press(&clip, &effect, 45, TimeCode(30), "motion_toggle");
        assert!(outside.operations().is_empty());
    }

    /// N5 K4: dragging a keyed control with the playhead outside the clip
    /// writes nothing — auto-key is disabled there.
    #[test]
    fn keyed_drag_outside_the_clip_writes_nothing() {
        use super::review_c2_inspector::{drag_frames, param_row_frame, texts};

        let effect = motion_opacity_effect();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        // Aim at the slider bar, left of its value box (N5 K4: the box shows
        // the value at the playhead — 80 at local 9 on this ramp).
        let (output, _) = param_row_frame(&ctx, ClipId(2), &effect, "percent", 9, Vec::new(), 0.0);
        let value_box = texts(&output)
            .into_iter()
            .find(|(text, _)| text == "80")
            .unwrap_or_else(|| panic!("the slider shows 80 at local 9"))
            .1;
        let press = egui::pos2(value_box.left() - 60.0, value_box.center().y);
        // Positive control: the same drag over the clip writes.
        let inside = drag_frames(
            |events, time| param_row_frame(&ctx, ClipId(2), &effect, "percent", 9, events, time).1,
            press,
            &[10.0, 20.0, 30.0],
        );
        assert!(
            inside.iter().any(|edits| !edits.operations().is_empty()),
            "the drag aims at the live control"
        );
        let frames = drag_frames(
            |events, time| param_row_frame(&ctx, ClipId(2), &effect, "percent", 45, events, time).1,
            press,
            &[10.0, 20.0, 30.0],
        );
        let wrote: Vec<_> = frames
            .iter()
            .flat_map(|edits| edits.operations().iter())
            .collect();
        assert!(
            wrote.is_empty(),
            "no drag frame outside the clip writes: {wrote:?}"
        );
    }

    #[test]
    fn fitted_reframe_focus_can_be_detached() {
        let mut effect = motion_opacity_effect();
        effect.name = "reframe".into();
        effect.parameters.clear();
        let mut curve = effect.keyframes.remove("percent").unwrap();
        let duration = TimeCode(60);
        curve
            .fit_motion(
                kinewright_core::ProtectedFrames::default(),
                duration,
                duration,
            )
            .unwrap();
        effect
            .keyframes
            .insert("focus_x_basis_points".into(), curve.clone());
        let clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        let pending = motion_press(&clip, &effect, 0, duration, "motion_detach");
        curve.motion = None;
        assert_eq!(
            pending.operations(),
            &[Operation::SetEffectKeyframes {
                clip: clip.id,
                effect: effect.id,
                name: "focus_x_basis_points".into(),
                curve
            }]
        );
    }

    /// MO1 R22: the card paints its rows — including the kept-outside key —
    /// and a frame of painting writes nothing and seeks nowhere.
    #[test]
    fn the_motion_card_paints_its_rows_and_a_paint_frame_writes_nothing() {
        let effect = motion_opacity_effect();
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut rects = Vec::new();
        let (painted, pending) = motion_frame(
            &ctx,
            &clip,
            &effect,
            9,
            TimeCode(30),
            false,
            Vec::new(),
            &mut rects,
            0.02,
        );
        assert!(
            pending.operations().is_empty(),
            "painting a MOTION card writes no operation: {:?}",
            pending.operations()
        );
        assert_eq!(pending.playhead_request(), None);
        for expected in [
            "opacity",
            "enabled",
            "percent",
            "KEYFRAMED",
            MOTION_KEYFRAMED_NOTE,
            "-20",
            " f",
            "Hold",
            "Ease in-out",
            MOTION_ADD_KEY,
            MOTION_CLEAR,
            "|◀",
            "▶|",
            "Reset",
            "Reset effect",
            "Remove",
        ] {
            assert!(
                painted.iter().any(|text| text == expected),
                "the card paints {expected:?}; it painted {painted:?}"
            );
        }
    }

    /// MO1 R22: `+ Key at playhead` on a param row upserts the single key;
    /// `Clear` clears the whole curve.
    #[test]
    fn motion_add_key_upserts_and_clear_clears_the_row() {
        let effect = motion_opacity_effect();
        // Playhead 9 sits between 0 (50) and 15 (100): 50 + 50/15 × 9 = 80.
        assert_eq!(
            press_opacity_row_button(&effect, "motion_add_key", 9),
            [Operation::UpsertEffectKeyframe {
                clip: ClipId(2),
                effect: EffectId(5),
                name: "percent".to_owned(),
                key: Keyframe {
                    at: TimeCode(9),
                    value: 80,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            }]
        );
        assert_eq!(
            press_opacity_row_button(&effect, "motion_clear", 9),
            [Operation::ClearEffectKeyframes {
                clip: ClipId(2),
                effect: EffectId(5),
                name: "percent".to_owned(),
            }]
        );
        // The row's remove button sends the single-key remove at the key's
        // own frame — the first row rides the kept-outside key at −20.
        assert_eq!(
            press_opacity_row_button(&effect, "keyframe_row_remove", 9),
            [Operation::RemoveEffectKeyframe {
                clip: ClipId(2),
                effect: EffectId(5),
                name: "percent".to_owned(),
                at: TimeCode(-20),
            }]
        );
    }

    /// MO1 R22: prev/next jump the playhead across the card's keyed params,
    /// and the toggle writes the static flag on a curve-free card.
    #[test]
    fn motion_nav_seeks_and_the_toggle_writes_the_static() {
        let effect = motion_opacity_effect();
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.timeline_start = TimeCode(10);
        clip.effects = vec![effect.clone()];
        // Keys at −20/0/15, playhead local 9: prev 0 → project 10, next
        // 15 → project 25.
        let back = motion_press(&clip, &effect, 9, TimeCode(30), "motion_prev");
        assert_eq!(back.playhead_request(), Some(TimeCode(10)));
        assert!(back.operations().is_empty());
        let forward = motion_press(&clip, &effect, 9, TimeCode(30), "motion_next");
        assert_eq!(forward.playhead_request(), Some(TimeCode(25)));
        // Past the last key the next button is dead: no request, no write.
        let past = motion_press(&clip, &effect, 29, TimeCode(30), "motion_next");
        assert_eq!(past.playhead_request(), None);
        assert!(past.operations().is_empty());

        let toggled = motion_press(&clip, &effect, 9, TimeCode(30), "motion_toggle");
        assert_eq!(
            toggled.operations(),
            [Operation::SetEffectEnabled {
                clip: ClipId(2),
                effect: EffectId(5),
                enabled: false,
            }]
        );
    }

    /// MO1 R22: Reset restores statics to neutral and enables the effect —
    /// keys kept — as one discrete batch; Remove removes the node.
    #[test]
    fn motion_reset_restores_neutral_and_remove_removes() {
        let mut effect = motion_opacity_effect();
        effect.enabled = false;
        let mut clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let reset = motion_press(&clip, &effect, 9, TimeCode(30), "motion_reset_effect");
        assert_eq!(
            reset.operations(),
            [
                Operation::SetEffectParam {
                    clip: ClipId(2),
                    effect: EffectId(5),
                    name: "percent".to_owned(),
                    value: ParamValue::Integer(100),
                },
                Operation::SetEffectEnabled {
                    clip: ClipId(2),
                    effect: EffectId(5),
                    enabled: true,
                },
            ]
        );
        assert_eq!(
            reset.coalesce_key(),
            None,
            "one discrete batch is one undo entry"
        );
        let removed = motion_press(&clip, &effect, 9, TimeCode(30), "motion_remove");
        assert_eq!(
            removed.operations(),
            [Operation::RemoveEffect {
                clip: ClipId(2),
                effect: EffectId(5),
            }]
        );
    }

    /// MO1 R22: the add-row offers the missing motion effects and adds the
    /// pressed one neutral.
    #[test]
    fn the_motion_add_row_adds_the_pressed_effect_neutral() {
        let clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut painting = InspectorEdits::default();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 400.0),
                )),
                ..Default::default()
            },
            |ui| {
                motion_section(
                    ui,
                    &clip,
                    9,
                    TimeCode(30),
                    TimeCode(30),
                    false,
                    &mut painting,
                );
            },
        );
        assert!(painting.operations().is_empty());
        let added = press_recorded("motion_add_effect", |events, time| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    motion_section(
                        ui,
                        &clip,
                        9,
                        TimeCode(30),
                        TimeCode(30),
                        false,
                        &mut pending,
                    );
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        });
        // The first offered effect is `transform`, added neutral.
        let Operation::AddEffect { clip, effect } = &added.operations()[0] else {
            panic!("the add-row adds an effect: {:?}", added.operations());
        };
        assert_eq!(*clip, ClipId(2));
        assert_eq!(effect.name, "transform");
        assert_eq!(effect.id, EffectId(1));
        assert!(effect.enabled);
        assert_eq!(effect.parameters.len(), 11);
    }

    /// MO1 R25: pressing "Plan move…" requests the Apply-confirmation dialog
    /// for this clip, and sends no operations itself.
    #[test]
    fn the_plan_move_button_requests_the_dialog() {
        let clip = media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let pressed = press_recorded("motion_plan_move", |events, time| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    motion_section(
                        ui,
                        &clip,
                        9,
                        TimeCode(30),
                        TimeCode(30),
                        false,
                        &mut pending,
                    );
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        });
        assert_eq!(pressed.motion_plan_request, Some(ClipId(2)));
        assert!(pressed.operations().is_empty());
    }

    /// N5 K6: the rebuilt parity test — MO1's §4 motion operations, enumerated
    /// from the single [`MOTION_OPERATIONS`] list, each resolve in the agent's
    /// operation registry (real variants, not a hand list compared with
    /// itself) and each maps to a non-empty GUI sender list; `plan_motion`
    /// resolves as a registry capability with its own sender. Gesture names
    /// are pinned exactly where the reviews corrected them.
    #[test]
    fn motion_parity_checklist_is_complete() {
        let registry = kinewright_agent::operation_tools().expect("the registry builds");
        let variants: Vec<&str> = registry
            .iter()
            .map(|definition| definition.variant.as_str())
            .collect();
        assert_eq!(
            MOTION_OPERATIONS.len(),
            13,
            "the §4 motion set, pinned so a quiet add/remove fails here"
        );
        for operation in MOTION_OPERATIONS {
            assert!(
                variants.contains(&operation),
                "{operation} is a real Operation variant in the registry"
            );
            let senders = motion_gui_senders(operation);
            assert!(
                senders.is_some_and(|senders| !senders.is_empty()),
                "{operation} maps to a GUI sender"
            );
        }
        let capabilities =
            kinewright_agent::capability_tool_names().expect("capabilities enumerate");
        assert!(
            capabilities.iter().any(|name| name == "plan_motion"),
            "plan_motion is a registry capability"
        );
        assert_eq!(
            motion_gui_senders("plan_motion"),
            Some(&["plan 'Apply' confirmation"][..])
        );
        // The corrected gesture names, pinned exactly.
        assert_eq!(
            motion_gui_senders("RemoveEffectKeyframe"),
            Some(
                &[
                    "keyframe editor (per-key delete)",
                    "timeline key lane (hover + Delete)",
                ][..]
            )
        );
        assert_eq!(
            motion_gui_senders("SetClipEnabledCurve"),
            Some(&["clip header (toggle auto-key, '+ Key at playhead')"][..])
        );
        assert_eq!(motion_gui_senders("AddAsset"), None);
        assert_eq!(motion_gui_senders("NoSuchOp"), None);
    }

    /// Press one recorded clip-enable header control and return the frame.
    fn press_clip_enable_button(
        document: &Document,
        clip: &Clip,
        playhead_local: i64,
        button: &str,
    ) -> InspectorEdits {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        press_recorded(button, |events, time| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    clip_enable_header(ui, document, clip, playhead_local, &mut pending);
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        })
    }

    fn press_title_button(title: &Title, playhead_local: i64, button: &str) -> InspectorEdits {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        press_recorded(button, |events, time| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    title_alignment(ui, ClipId(2), title.alignment, &mut pending);
                    word_reveal_section(
                        ui,
                        ClipId(2),
                        title,
                        playhead_local,
                        TimeCode(30),
                        &mut pending,
                    );
                    crate::title_moves_ui::section(
                        ui,
                        ClipId(2),
                        title,
                        Rational::new(30, 1).unwrap(),
                        playhead_local,
                        TimeCode(30),
                        &mut pending,
                    );
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        })
    }

    #[test]
    fn title_alignment_buttons_move_the_edge_without_changing_vertical_placement() {
        let mut title = Title {
            position: TitlePosition::LowerThird,
            ..Title::default()
        };
        assert!(
            press_title_button(&title, 0, "title_align_center")
                .operations()
                .is_empty()
        );
        for (button, alignment, name) in [
            ("title_align_right", TitleAlignment::Right, "right"),
            ("title_align_left", TitleAlignment::Left, "left"),
            ("title_align_center", TitleAlignment::Center, "center"),
        ] {
            assert_eq!(
                press_title_button(&title, 0, button).operations(),
                [Operation::SetTitleParam {
                    clip: ClipId(2),
                    name: "alignment".into(),
                    value: ParamValue::Text(name.into())
                }]
            );
            title.alignment = alignment;
        }
    }

    #[test]
    fn title_word_keys_are_added_at_the_playhead_and_cleared() {
        let reveal = |keys: &[(i64, i64)]| Operation::SetTitleRevealCurve {
            clip: ClipId(2),
            curve: (!keys.is_empty()).then(|| AutomationCurve {
                motion: None,
                keyframes: keys
                    .iter()
                    .map(|(at, value)| sender_key(*at, *value))
                    .collect(),
            }),
        };
        let mut title = Title {
            text: "One two three four".into(),
            ..Title::default()
        };
        // The first key holds what the title already shows: every word.
        assert_eq!(
            press_title_button(&title, 9, "title_reveal_add_key").operations(),
            [reveal(&[(9, 4)])]
        );
        title.words_revealed_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: vec![sender_key(0, 0), sender_key(20, 4)],
        }));
        assert_eq!(
            press_title_button(&title, 10, "title_reveal_add_key").operations(),
            [reveal(&[(0, 0), (10, 2), (20, 4)])]
        );
        assert_eq!(
            press_title_button(&title, 10, "title_reveal_clear").operations(),
            [reveal(&[])]
        );
    }

    /// One clip + video asset document for the header drivers.
    fn header_document(clip: Clip) -> Document {
        Document {
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from("picture.mov"),
                name: "Picture".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            }],
            ..Document::default()
        }
    }

    /// Drag one keyframe row's value control and return the frame's ops.
    fn drag_opacity_row_value(effect: &Effect) -> Vec<Operation> {
        use super::review_c2_inspector::drag_frames;
        let clip = media_clip(ClipId(2), AssetId(1), None);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let paint = |events: Vec<egui::Event>, time: f64| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    let descriptor = EFFECT_DESCRIPTORS
                        .iter()
                        .find(|descriptor| descriptor.name == "opacity")
                        .expect("the opacity descriptor");
                    let parameter = descriptor
                        .parameters
                        .iter()
                        .find(|parameter| parameter.name == "percent")
                        .expect("the percent row");
                    motion_param_row(
                        ui,
                        clip.id,
                        effect,
                        parameter,
                        TimeCode(9),
                        TimeCode(30),
                        false,
                        &mut pending,
                    );
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        };
        let (rects, _) = paint(Vec::new(), 0.02);
        let from = rects
            .iter()
            .find(|(name, _)| name == "keyframe_row_value")
            .unwrap_or_else(|| panic!("the row lays out its value: {rects:?}"))
            .1
            .center();
        let mut operations = Vec::new();
        for edits in drag_frames(|events, time| paint(events, time).1, from, &[40.0, 80.0]) {
            operations.extend(edits.operations().iter().cloned());
        }
        operations
    }

    /// Drag one percent slider (keyed or static) and return the frame's ops.
    fn drag_percent_slider(keyed: bool) -> Vec<Operation> {
        use super::review_c2_inspector::{drag_frames, param_row_frame, texts};
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let keyframes = if keyed {
            BTreeMap::from([(
                "percent".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode(0),
                            value: 50,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(15),
                            value: 100,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            )])
        } else {
            BTreeMap::new()
        };
        let effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(5),
            name: "opacity".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(80))]),
            keyframes,
        };
        // Playhead 9 reads 80 either way (value-at-playhead or parked).
        let (output, _) = param_row_frame(&ctx, ClipId(2), &effect, "percent", 9, Vec::new(), 0.0);
        let value_box = texts(&output)
            .into_iter()
            .find(|(text, _)| text == "80")
            .expect("the value box shows 80")
            .1;
        let press = egui::pos2(value_box.left() - 60.0, value_box.center().y);
        let mut operations = Vec::new();
        for edits in drag_frames(
            |events, time| param_row_frame(&ctx, ClipId(2), &effect, "percent", 9, events, time).1,
            press,
            &[10.0, 20.0, 30.0],
        ) {
            operations.extend(edits.operations().iter().cloned());
        }
        operations
    }

    /// Press one recorded MOTION section add-row control.
    fn press_section_button(clip: &Clip, button: &str) -> InspectorEdits {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        press_recorded(button, |events, time| {
            let mut pending = InspectorEdits::default();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    motion_section(ui, clip, 9, TimeCode(30), TimeCode(30), false, &mut pending);
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        })
    }

    /// One 150-frame video clip document for the plan drivers.
    fn plan_driver_document(effects: Vec<Effect>) -> Document {
        Document {
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "f.mp4".into(),
                name: "f".into(),
                duration: TimeCode(100_000),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: AssetId(1),
                    source_range: TimeCode::ZERO..TimeCode(150),
                    content: ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
                    effects,
                    transition_in: None,
                    link: None,
                    picture_only: false,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                    track_matte: None,
                    parent: None,
                    time_remap: None,
                }],
            }],
            fps: Rational::new(30, 1).expect("valid fps"),
            resolution: (1920, 1080),
            duration: TimeCode(150),
            ..Document::default()
        }
    }

    /// Plan one preset exactly as the dialog does and return the operations.
    fn drive_plan(
        preset: kinewright_agent::MotionPreset,
        replace: bool,
        effects: Vec<Effect>,
    ) -> Vec<Operation> {
        let document = plan_driver_document(effects);
        let revision = kinewright_core::TimelineRevision::default();
        kinewright_agent::plan_motion(
            &document,
            revision,
            &kinewright_agent::MotionPlanArgs {
                expected_revision: revision,
                clip_id: ClipId(1),
                preset,
                replace,
            },
        )
        .expect("the driver clip plans")
        .operations
    }

    fn transform_with(keys: Vec<Keyframe>) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([
                ("scale_percent".to_owned(), ParamValue::Integer(100)),
                (
                    "scale_fine_hundredths".to_owned(),
                    ParamValue::Integer(10_000),
                ),
            ]),
            keyframes: BTreeMap::from([(
                "scale_fine_hundredths".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: keys,
                },
            )]),
        }
    }

    /// One linear key for the sender drivers.
    fn sender_key(at: i64, value: i64) -> Keyframe {
        Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        }
    }

    /// Map operations to variant names for the sender drivers.
    fn sender_variants(operations: Vec<Operation>) -> Vec<String> {
        operations
            .into_iter()
            .map(|operation| crate::app::operation_variant_name(&operation))
            .collect()
    }

    /// Assert every (variant, sender, produced) triple yields its variant.
    fn assert_sender_drivers(drivers: &[(&str, &str, Vec<String>)]) {
        for (variant, sender, produced) in drivers {
            assert!(
                produced.iter().any(|name| name == variant),
                "{sender} yields {variant}: {produced:?}"
            );
        }
    }

    /// N5.1 L4: every §4 sender proven through the GUI side. Each driver
    /// exercises the real widget — or the exact pure seam the widget calls
    /// where the full timeline body is out of headless reach — and yields
    /// its operation. Deleting a button, menu item, or wiring call fails
    /// these tests (missing strip rect, empty ops, or wrong variant).
    fn editor_sender_drivers() -> Vec<(&'static str, &'static str, Vec<String>)> {
        let keyed_opacity = motion_opacity_effect();
        let static_opacity = Effect {
            keyframes: BTreeMap::new(),
            ..keyed_opacity.clone()
        };
        vec![
            (
                "UpsertEffectKeyframe",
                "keyframe editor + Key",
                sender_variants(press_opacity_row_button(
                    &keyed_opacity,
                    "motion_add_key",
                    9,
                )),
            ),
            (
                "UpsertEffectKeyframe",
                "keyframe editor auto-key drag",
                sender_variants(drag_percent_slider(true)),
            ),
            (
                "RemoveEffectKeyframe",
                "keyframe editor row remove",
                sender_variants(press_opacity_row_button(
                    &keyed_opacity,
                    "keyframe_row_remove",
                    9,
                )),
            ),
            (
                "SetEffectEnabled",
                "effect card toggle",
                sender_variants({
                    let clip = media_clip(ClipId(2), AssetId(1), None);
                    motion_press(&clip, &static_opacity, 9, TimeCode(30), "motion_toggle")
                        .operations()
                        .to_vec()
                }),
            ),
            (
                "SetEffectKeyframes",
                "keyframe editor row edit",
                sender_variants(drag_opacity_row_value(&keyed_opacity)),
            ),
            (
                "ClearEffectKeyframes",
                "keyframe editor Clear",
                sender_variants(press_opacity_row_button(&keyed_opacity, "motion_clear", 9)),
            ),
            (
                "SetEffectParam",
                "static edit",
                sender_variants(drag_percent_slider(false)),
            ),
            (
                "RemoveEffect",
                "effect card Remove",
                sender_variants({
                    let mut clip = media_clip(ClipId(2), AssetId(1), None);
                    clip.effects = vec![keyed_opacity.clone()];
                    motion_press(&clip, &keyed_opacity, 9, TimeCode(30), "motion_remove")
                        .operations()
                        .to_vec()
                }),
            ),
        ]
    }

    fn header_sender_drivers() -> Vec<(&'static str, &'static str, Vec<String>)> {
        let mut keyed_clip = media_clip(ClipId(2), AssetId(1), None);
        keyed_clip.enabled_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: vec![sender_key(0, 1)],
        }));
        let header_keyed = header_document(keyed_clip.clone());
        let header_static = header_document(media_clip(ClipId(2), AssetId(1), None));
        vec![
            (
                "SetClipEnabled",
                "clip header toggle",
                sender_variants(
                    press_clip_enable_button(
                        &header_static,
                        &header_static.tracks[0].clips[0].clone(),
                        9,
                        "clip_enable_toggle",
                    )
                    .operations()
                    .to_vec(),
                ),
            ),
            (
                "SetTitleRevealCurve",
                "title inspector + Key",
                sender_variants(
                    press_title_button(
                        &Title {
                            text: "One two".into(),
                            ..Title::default()
                        },
                        9,
                        "title_reveal_add_key",
                    )
                    .operations()
                    .to_vec(),
                ),
            ),
            (
                "SetTitleAnimation",
                "title inspector + Key",
                sender_variants(
                    press_title_button(
                        &Title {
                            text: "One two".into(),
                            ..Title::default()
                        },
                        9,
                        "title_spacing_add_key",
                    )
                    .operations()
                    .to_vec(),
                ),
            ),
            (
                "SetClipEnabledCurve",
                "clip header + Key",
                sender_variants(
                    press_clip_enable_button(
                        &header_keyed,
                        &header_keyed.tracks[0].clips[0].clone(),
                        9,
                        "clip_enable_add_key",
                    )
                    .operations()
                    .to_vec(),
                ),
            ),
            (
                "SetClipEnabledCurve",
                "clip header toggle auto-key",
                sender_variants(
                    press_clip_enable_button(
                        &header_keyed,
                        &header_keyed.tracks[0].clips[0].clone(),
                        9,
                        "clip_enable_toggle",
                    )
                    .operations()
                    .to_vec(),
                ),
            ),
        ]
    }

    fn lane_band_menu_drivers() -> Vec<(&'static str, &'static str, Vec<String>)> {
        let band = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 40.0));
        let band_keys = vec![sender_key(0, 0), sender_key(15, 100)];
        let mut lane_clip = media_clip(ClipId(2), AssetId(1), None);
        lane_clip.effects = vec![motion_opacity_effect()];
        lane_clip.effects[0].keyframes = BTreeMap::from([(
            "x_basis_points".to_owned(),
            AutomationCurve {
                motion: None,
                keyframes: vec![sender_key(15, 100)],
            },
        )]);
        let lane_document = header_document(lane_clip);
        vec![
            (
                "RemoveEffectKeyframe",
                "timeline key lane hover+Delete",
                sender_variants(crate::timeline_ui::key_lane_delete_operations(
                    &crate::timeline_ui::key_lane_delete_action(
                        &lane_document,
                        Some(crate::timeline_ui::KeyLaneHover {
                            clip: ClipId(2),
                            frame: TimeCode(15),
                        }),
                    ),
                )),
            ),
            (
                "SetEffectKeyframes",
                "opacity band drag",
                sender_variants(vec![crate::timeline_ui::opacity_operation(
                    ClipId(2),
                    EffectId(1),
                    None,
                    crate::timeline_ui::opacity_drag_keys(
                        &band_keys,
                        0,
                        TimeCode(0),
                        band,
                        band.top(),
                        TimeCode(30),
                    ),
                )]),
            ),
            (
                "SetEffectKeyframes",
                "opacity band insert",
                sender_variants(vec![crate::timeline_ui::opacity_operation(
                    ClipId(2),
                    EffectId(1),
                    None,
                    crate::timeline_ui::opacity_insert_keys(None, TimeCode(9), 40),
                )]),
            ),
            (
                "CopyClipAttributes",
                "clip context menu paste",
                sender_variants(crate::timeline_ui::clip_attributes_paste_operations(
                    Some(ClipId(9)),
                    ClipId(2),
                )),
            ),
        ]
    }

    fn plan_sender_drivers() -> Vec<(&'static str, &'static str, Vec<String>)> {
        use kinewright_agent::MotionPreset;
        vec![
            (
                "SetEffectKeyframes",
                "plan Apply",
                sender_variants(drive_plan(MotionPreset::PushIn, false, Vec::new())),
            ),
            (
                "ClearEffectKeyframes",
                "plan Apply",
                sender_variants(drive_plan(
                    MotionPreset::Pip,
                    true,
                    vec![transform_with(vec![
                        sender_key(0, 10_000),
                        sender_key(29, 12_000),
                    ])],
                )),
            ),
            (
                "SetEffectParam",
                "plan Apply",
                sender_variants(drive_plan(MotionPreset::Pip, false, Vec::new())),
            ),
            (
                "AddEffect",
                "plan Apply",
                sender_variants(drive_plan(MotionPreset::PushIn, false, Vec::new())),
            ),
            (
                "AddEffect",
                "MOTION + effect button",
                sender_variants(
                    press_section_button(
                        &media_clip(ClipId(2), AssetId(1), None),
                        "motion_add_effect",
                    )
                    .operations()
                    .to_vec(),
                ),
            ),
        ]
    }

    #[test]
    fn editor_senders_are_exercised_through_widgets() {
        assert_sender_drivers(&editor_sender_drivers());
    }

    #[test]
    fn header_senders_are_exercised_through_widgets() {
        assert_sender_drivers(&header_sender_drivers());
    }

    #[test]
    fn lane_band_menu_senders_are_exercised() {
        assert_sender_drivers(&lane_band_menu_drivers());
    }

    #[test]
    fn plan_senders_are_exercised_through_the_planner() {
        assert_sender_drivers(&plan_sender_drivers());
        // The plan request itself: the Plan move… button opens the dialog.
        let plan_clip = media_clip(ClipId(2), AssetId(1), None);
        let requested = press_section_button(&plan_clip, "motion_plan_move");
        assert!(
            requested.motion_plan_request == Some(ClipId(2)),
            "Plan move… requests the dialog (the plan_motion sender)"
        );
        // Coverage: every MOTION_OPERATIONS variant has a driver in one of
        // the tables above — derived from the tables, not a mirror.
        let tables = [
            editor_sender_drivers(),
            header_sender_drivers(),
            lane_band_menu_drivers(),
            plan_sender_drivers(),
        ];
        for operation in MOTION_OPERATIONS {
            assert!(
                tables
                    .iter()
                    .flatten()
                    .any(|(variant, _, _)| variant == &operation),
                "{operation} has a GUI-side driver"
            );
        }
    }

    /// N5.1 L4: the wiring the drivers cannot reach headlessly — the paste
    /// menu's labels and offer call, the band's seam calls, the lane's seam
    /// call — is referenced by the production code. Deleting the menu item
    /// or unwiring the call fails here.
    #[test]
    fn motion_sender_wiring_is_referenced() {
        let timeline = include_str!("timeline_ui.rs");
        let production = timeline
            .split_once("#[cfg(test)]")
            .map_or(timeline, |(before, _)| before);
        for needle in [
            "\"Paste attributes (with keys)\"",
            "\"Paste attributes (values only)\"",
            "\"Copy attributes\"",
            "clip_attributes_paste_operations(clipboard, clip.id)",
            "opacity_drag_keys(",
            "opacity_insert_keys(",
            "key_lane_delete_operations(",
        ] {
            assert!(
                production.contains(needle),
                "production references {needle}"
            );
        }
    }

    /// MO1 R25: submitting a plan request opens the Apply-confirmation
    /// dialog on that clip.
    #[test]
    fn submitting_a_plan_request_opens_the_dialog() {
        let (_fixture, mut app) = crate::app::in1_tests::in1b_app();
        let clip = app.focused().document.tracks[0].clips[0].id;
        let edits = InspectorEdits {
            motion_plan_request: Some(clip),
            ..Default::default()
        };
        app.submit_inspector_edits(edits);
        let dialog = app.motion_plan_dialog.as_ref().expect("the dialog opens");
        assert_eq!(dialog.clip, clip);
        assert!(!dialog.replace);
        assert_eq!(dialog.session, app.focused().id, "bound to this session");
        crate::app::in1_tests::in1_shutdown(&mut app);
    }

    /// MO1 R17/R18: the clip header's toggle writes the linked batch, and
    /// its `+ Key`/`Clear` write the whole enable curve.
    #[test]
    fn the_clip_enable_header_toggles_links_and_keys_the_curve() {
        fn header_press(document: &Document, clip: &Clip, button: &str) -> InspectorEdits {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            press_recorded(button, |events, time| {
                let mut pending = InspectorEdits::default();
                let _ = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(400.0, 400.0),
                        )),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let _ = crate::mixer_ui::take_strip_rects();
                        clip_enable_header(ui, document, clip, 9, &mut pending);
                    },
                );
                (crate::mixer_ui::take_strip_rects(), pending)
            })
        }

        let mut document = curves_document();
        document.tracks[0].clips[0].id = ClipId(2);
        document.tracks[0].clips[0].link = Some(LinkId(1));
        let mut partner = media_clip(ClipId(3), AssetId(1), Some(LinkId(1)));
        partner.timeline_start = TimeCode::ZERO;
        document.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![partner],
        });
        let clip = document.tracks[0].clips[0].clone();
        let toggled = header_press(&document, &clip, "clip_enable_toggle");
        assert_eq!(
            toggled.operations(),
            [
                Operation::SetClipEnabled {
                    clip: ClipId(2),
                    enabled: false,
                },
                Operation::SetClipEnabled {
                    clip: ClipId(3),
                    enabled: false,
                },
            ]
        );
        // `+ Key` seeds the whole curve at the playhead, holding enabled.
        let keyed = header_press(&document, &clip, "clip_enable_add_key");
        assert_eq!(
            keyed.operations(),
            [Operation::SetClipEnabledCurve {
                clip: ClipId(2),
                curve: Some(AutomationCurve {
                    motion: None,
                    keyframes: vec![Keyframe {
                        at: TimeCode(9),
                        value: 1,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                }),
            }]
        );
        // And `Clear` on a curved clip nulls it.
        let mut curved = clip.clone();
        curved.enabled_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode::ZERO,
                value: 1,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        }));
        let cleared = header_press(&document, &curved, "clip_enable_clear");
        assert_eq!(
            cleared.operations(),
            [Operation::SetClipEnabledCurve {
                clip: ClipId(2),
                curve: None,
            }]
        );
    }

    /// MO1 R22: the generic `Effects` section skips motion effects — their
    /// sliders moved to MOTION cards — and keeps the rest.
    #[test]
    fn the_generic_effects_section_skips_motion_effects() {
        let clip = look_clip(vec![
            colour_effect(1, "transform"),
            colour_effect(2, "saturation"),
        ]);
        let document = look_document(clip.effects.clone(), Vec::new());
        let availability = BTreeMap::new();
        let qc_clipping = crate::color_qc_ui::ColorQcNodeClipping::default();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let looks = LookInspectorContext {
                    at: TimeCode::ZERO,
                    document: &document,
                    availability: &availability,
                    qc_clipping: &qc_clipping,
                    store_unavailable: None,
                };
                let mut pending = InspectorEdits::default();
                effects_section(ui, &clip, &looks, &mut pending);
                assert!(
                    pending.operations().is_empty(),
                    "painting writes nothing: {:?}",
                    pending.operations()
                );
            },
        );
        let painted = crate::theme::painted_text(&output);
        assert!(
            painted.iter().any(|text| text == "saturation"),
            "non-motion effects stay generic: {painted:?}"
        );
        assert!(
            painted.iter().all(|text| text != "scale_percent"),
            "no transform slider survives in the generic section: {painted:?}"
        );
        assert!(
            painted.iter().all(|text| text != "transform"),
            "no transform card survives in the generic section: {painted:?}"
        );
    }
}

#[cfg(test)]
#[path = "review_c2_inspector.rs"]
mod review_c2_inspector;

#[cfg(test)]
mod rr_probe {
    use super::review_c2_inspector::{drag_frames, param_row_frame, texts};
    use super::*;

    #[test]
    fn rr_keyed_toggle_writes_opposite_of_value_at_playhead() {
        let mut effect = super::tests::motion_opacity_effect();
        effect.enabled = true;
        effect.enabled_curve = Some(AutomationCurve {
            motion: None,
            keyframes: vec![
                Keyframe {
                    at: TimeCode::ZERO,
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                },
                Keyframe {
                    at: TimeCode(5),
                    value: 0,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            ],
        });
        let mut clip = super::tests::media_clip(ClipId(2), kinewright_core::AssetId(1), None);
        clip.effects = vec![effect.clone()];
        let pressed = super::tests::motion_press(&clip, &effect, 9, TimeCode(30), "motion_toggle");
        let values: Vec<i64> = pressed
            .operations()
            .iter()
            .filter_map(|op| match op {
                Operation::UpsertEffectKeyframe { name, key, .. } if name == "enabled" => {
                    Some(key.value)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            values,
            vec![1],
            "effect is off at 9 (curve=0); clicking should turn it ON"
        );
    }

    /// Static (unkeyed) param with the playhead outside the clip: can it be edited?
    #[test]
    fn rr_static_param_editable_outside_clip() {
        let mut effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(5),
            name: "opacity".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(80))]),
            keyframes: BTreeMap::new(),
        };
        effect.keyframes.clear();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let (output, _) = param_row_frame(&ctx, ClipId(2), &effect, "percent", 9, Vec::new(), 0.0);
        let value_box = texts(&output)
            .into_iter()
            .find(|(t, _)| t == "80")
            .unwrap()
            .1;
        let press = egui::pos2(value_box.left() - 60.0, value_box.center().y);
        let inside = drag_frames(
            |events, time| param_row_frame(&ctx, ClipId(2), &effect, "percent", 9, events, time).1,
            press,
            &[10.0, 20.0, 30.0],
        );
        assert!(
            inside.iter().any(|e| !e.operations().is_empty()),
            "inside writes"
        );
        let outside = drag_frames(
            |events, time| param_row_frame(&ctx, ClipId(2), &effect, "percent", 45, events, time).1,
            press,
            &[10.0, 20.0, 30.0],
        );
        let wrote: Vec<_> = outside.iter().flat_map(|e| e.operations().iter()).collect();
        assert!(
            !wrote.is_empty(),
            "static param outside clip must still be editable: {wrote:?}"
        );
    }
}

/// MO2 R26 / §8: the person GUI's parity checklist in the N5 L4 style. Every
/// MO2 sender is driven through its real widget or menu seam; every GUI
/// gesture's operations resolve in the agent's registry.
#[cfg(test)]
pub(crate) mod mo2_parity {
    use std::path::PathBuf;

    use kinewright_core::{AssetId, MediaAsset, Rational, SolidColor, Track, TrackId, TrackKind};
    use kinewright_project::operation_actor::Core;

    use super::review_c2_inspector::{drag_frames, undo};
    use super::tests::media_clip;
    use super::*;

    type Rects = Vec<(String, egui::Rect)>;
    type Draw<'a> = Box<dyn FnMut(&mut egui::Ui, &mut InspectorEdits) + 'a>;

    /// One headless inspector surface on its own context, with a clock that
    /// only moves forward so presses on the same context stay single clicks.
    struct Surface<'a> {
        ctx: egui::Context,
        time: f64,
        draw: Draw<'a>,
    }

    impl<'a> Surface<'a> {
        fn new(draw: impl FnMut(&mut egui::Ui, &mut InspectorEdits) + 'a) -> Self {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            Self {
                ctx,
                time: 0.0,
                draw: Box::new(draw),
            }
        }

        fn frame_at(&mut self, events: Vec<egui::Event>, time: f64) -> (Rects, InspectorEdits) {
            let mut pending = InspectorEdits::default();
            let draw = &mut self.draw;
            let _ = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500.0, 1_400.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = crate::mixer_ui::take_strip_rects();
                    draw(ui, &mut pending);
                },
            );
            (crate::mixer_ui::take_strip_rects(), pending)
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> (Rects, InspectorEdits) {
            self.time += 0.02;
            self.frame_at(events, self.time)
        }

        /// Settle (popups size on their first frame), then press and release
        /// `button` where it was laid out; the release frame's edits.
        fn press(&mut self, button: &str) -> InspectorEdits {
            let _ = self.frame(Vec::new());
            let (rects, _) = self.frame(Vec::new());
            let target = (rects.iter().find(|(name, _)| name == button))
                .unwrap_or_else(|| panic!("the surface lays out `{button}`: {rects:?}"))
                .1
                .center();
            let pressed = |pressed| egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = self.frame(vec![egui::Event::PointerMoved(target), pressed(true)]);
            self.frame(vec![pressed(false)]).1
        }

        /// A person's pick from an open dropdown list: wheel the list (from
        /// over its `first` row) until `button` is in view, then press it.
        /// egui caps a popup at its default area height, so long lists scroll.
        fn pick(&mut self, first: &str, button: &str) -> InspectorEdits {
            let _ = self.frame(Vec::new());
            let (rects, _) = self.frame(Vec::new());
            let at = |name: &str| {
                (rects.iter().find(|(recorded, _)| recorded == name))
                    .unwrap_or_else(|| panic!("the list lays out `{name}`: {rects:?}"))
                    .1
            };
            let (top, target) = (at(first), at(button));
            let wheel = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, top.top() - target.top()),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = self.frame(vec![egui::Event::PointerMoved(top.center()), wheel]);
            self.press(button)
        }
    }

    /// One 30 fps document: a 1920 × 1080 video asset and `clip` on video
    /// track 1.
    pub(super) fn mo2_document(clip: Clip) -> Document {
        let document = Document {
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from("picture.mov"),
                name: "Picture".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).expect("valid fps"),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            }],
            fps: Rational::new(30, 1).expect("valid fps"),
            resolution: (1920, 1080),
            duration: TimeCode(30),
            ..Document::default()
        };
        document.validate().expect("the fixture is a legal project");
        document
    }

    const GREY: SolidColor = SolidColor {
        r: 128,
        g: 128,
        b: 128,
    };

    fn header_surface(document: &Document) -> Surface<'_> {
        let clip = document.tracks[0].clips[0].clone();
        Surface::new(move |ui, pending| clip_enable_header(ui, document, &clip, 9, pending))
    }

    /// The dropdown, opened then picked — what the blend sender yields.
    fn pick_blend(current: BlendMode, mode: BlendMode) -> InspectorEdits {
        let mut clip = media_clip(ClipId(2), AssetId(1), None);
        clip.blend_mode = current;
        let document = mo2_document(clip);
        let mut surface = header_surface(&document);
        let opened = surface.press("clip_blend_mode");
        assert!(opened.operations().is_empty(), "opening sends nothing");
        surface.pick(blend_label(BlendMode::ALL[0]), blend_label(mode))
    }

    /// R26: the clip-header dropdown offers all seven modes and each pick
    /// sends one `SetClipBlendMode`, one discrete undo step.
    #[test]
    fn mo2_blend_dropdown_sends_each_of_the_seven_modes() {
        assert_eq!(BlendMode::ALL.len(), 7);
        for mode in BlendMode::ALL {
            let current = if mode == BlendMode::Normal {
                BlendMode::Screen
            } else {
                BlendMode::Normal
            };
            let picked = pick_blend(current, mode);
            assert_eq!(
                picked.operations(),
                [Operation::SetClipBlendMode {
                    clip: ClipId(2),
                    blend_mode: mode,
                }],
                "picking {mode:?}"
            );
            assert_eq!(picked.coalesce_key(), None, "one discrete undo step");
        }
    }

    /// R26: the header's two Solo buttons request the strip dialog (plain
    /// and full-res) and send nothing; an audio-track clip has no blend or
    /// solo row.
    #[test]
    fn mo2_solo_buttons_request_the_strip_dialog() {
        let document = mo2_document(media_clip(ClipId(2), AssetId(1), None));
        for (button, full_res) in [("clip_solo", false), ("clip_solo_full", true)] {
            let pressed = header_surface(&document).press(button);
            assert_eq!(pressed.solo_request, Some((ClipId(2), full_res)));
            assert!(pressed.operations().is_empty());
        }
        let mut audio = document.clone();
        audio.tracks[0].kind = TrackKind::Audio;
        audio.media_pool[0].kind = MediaKind::Audio;
        let (rects, _) = header_surface(&audio).frame(Vec::new());
        assert!(
            rects
                .iter()
                .all(|(name, _)| !["clip_blend_mode", "clip_solo"].contains(&name.as_str())),
            "no blend/solo row off a video track: {rects:?}"
        );
    }

    /// Drag one solid channel field, routing each frame into `core` the way
    /// `submit_inspector_edits` does and redrawing from the live document.
    fn drag_solid_channel(core: &Core, field: &str, steps: &[f32]) -> (Vec<Operation>, Document) {
        let current = std::cell::RefCell::new(mo2_document(solid_clip()));
        let mut surface = Surface::new(|ui, pending| {
            let clip = current.borrow().tracks[0].clips[0].clone();
            let ClipContent::Solid(color) = clip.content else {
                panic!("a solid")
            };
            solid_color_row(ui, clip.id, color, None, pending);
        });
        let (rects, _) = surface.frame(Vec::new());
        let from = (rects.iter().find(|(name, _)| name == field))
            .unwrap_or_else(|| panic!("the row lays out `{field}`: {rects:?}"))
            .1
            .center();
        let (mut sent, mut gesture) = (Vec::new(), 0u64);
        drag_frames(
            |events, time| {
                let edits = surface.frame_at(events, time).1;
                gesture += u64::from(edits.gesture_started());
                if let (Some(key), false) = (edits.coalesce_key(), edits.operations().is_empty()) {
                    let command = kinewright_core::Command::DoBatchCoalesced {
                        operations: edits.operations().to_vec(),
                        coalesce_key: format!("{key}#{gesture}"),
                    };
                    let kinewright_core::Event::DocumentChanged { doc, .. } =
                        core.request(command).expect("the actor answers")
                    else {
                        panic!("the live edit lands");
                    };
                    *current.borrow_mut() = doc.as_ref().clone();
                    sent.extend(edits.operations().iter().cloned());
                }
                edits
            },
            from,
            steps,
        );
        drop(surface);
        (sent, current.into_inner())
    }

    fn solid_clip() -> Clip {
        Clip {
            content: ClipContent::Solid(GREY),
            ..media_clip(ClipId(2), AssetId(1), None)
        }
    }

    /// R26: the solid colour editor's channel drag sends `SetSolidColor`
    /// live and the whole drag is one undo step.
    #[test]
    fn mo2_solid_colour_drag_is_one_undo_step() {
        let core = Core::for_test(mo2_document(solid_clip())).expect("the core starts");
        let (sent, after) = drag_solid_channel(&core, "solid_r", &[20.0, 40.0, 60.0]);
        assert!(sent.len() > 1, "a live drag sends every frame: {sent:?}");
        assert!(
            sent.iter()
                .all(|operation| matches!(operation, Operation::SetSolidColor { clip, .. } if *clip == ClipId(2)))
        );
        let ClipContent::Solid(color) = after.tracks[0].clips[0].content else {
            panic!("still a solid");
        };
        assert!(
            color.r > GREY.r && (color.g, color.b) == (GREY.g, GREY.b),
            "{color:?}"
        );
        let undone = undo(&core);
        assert_eq!(undone.tracks[0].clips[0].content, ClipContent::Solid(GREY));
    }

    /// The transition surface for `clip` (with or without a transition in).
    fn press_transition(transition: Option<&str>, opener: &str, name: &str) -> Vec<Operation> {
        let mut clip = media_clip(ClipId(2), AssetId(1), None);
        clip.transition_in = transition.map(|name| Transition {
            name: name.into(),
            duration: TimeCode(6),
        });
        let document = mo2_document(clip.clone());
        let mut surface =
            Surface::new(|ui, pending| transition_section(ui, &document, &clip, pending));
        assert!(surface.press(opener).operations().is_empty());
        surface
            .pick(TRANSITION_DESCRIPTORS[0].name, name)
            .operations()
            .to_vec()
    }

    /// R26: both transition menus offer all fifteen names, and each pick
    /// sends that transition.
    #[test]
    fn mo2_transition_menus_offer_all_fifteen_names() {
        assert_eq!(TRANSITION_DESCRIPTORS.len(), 15);
        for descriptor in TRANSITION_DESCRIPTORS {
            let other = TRANSITION_DESCRIPTORS
                .iter()
                .find(|other| other.name != descriptor.name)
                .expect("fifteen names")
                .name;
            for (existing, opener) in [(None, "transition_add"), (Some(other), "transition_type")] {
                let operations = press_transition(existing, opener, descriptor.name);
                assert!(
                    operations.iter().any(|operation| matches!(
                        operation,
                        Operation::AddTransition { clip, transition }
                            if *clip == ClipId(2) && transition.name.as_ref() == descriptor.name
                    )),
                    "{opener} ▸ {}: {operations:?}",
                    descriptor.name
                );
            }
        }
    }

    /// The four MO2 R8 operations — the agent-reachable set every person
    /// sender must cover.
    const MO2_OPERATIONS: [&str; 4] = [
        "SetClipBlendMode",
        "AddAdjustmentClip",
        "AddSolidClip",
        "SetSolidColor",
    ];

    fn variants(operations: &[Operation]) -> Vec<String> {
        operations
            .iter()
            .map(crate::app::operation_variant_name)
            .collect()
    }

    /// The operations `app`'s Core has applied — what a GUI
    /// sender actually delivered, not what a helper would have built.
    pub(crate) fn mo2_applied(app: &KinewrightApp) -> Vec<Operation> {
        app.focused()
            .core
            .operations(false)
            .expect("the applied delta")
            .iter()
            .cloned()
            .collect()
    }

    /// Click the inspector widget recorded as `name` in the real app.
    fn inspector_press(ctx: &egui::Context, app: &mut KinewrightApp, time: &mut f64, name: &str) {
        reviewer2_inspector_frame(ctx, app, time, vec![]);
        let (_, rects) = reviewer2_inspector_frame(ctx, app, time, vec![]);
        let at = (rects.iter().find(|(id, _)| id == name))
            .unwrap_or_else(|| panic!("the inspector draws {name}: {rects:?}"))
            .1
            .center();
        reviewer2_click(ctx, app, time, at);
    }

    /// Drive `presses` in the real inspector of `document` (clip 2
    /// selected); returns what the Core applied and the settled app.
    fn inspector_sends(document: Document, presses: &[&str]) -> (Vec<Operation>, KinewrightApp) {
        let (mut app, _engine) = crate::app::in1_tests::in1_harness(document);
        app.focused_mut().selected_clip = Some(ClipId(2));
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut time = 0.0;
        for name in presses {
            inspector_press(&ctx, &mut app, &mut time, name);
        }
        (mo2_applied(&app), app)
    }

    #[test]
    fn an_audio_track_clip_can_detach_picture_timing_to_unblock_a_trim() {
        let mut clip = media_clip(ClipId(2), AssetId(1), None);
        let mut effect = super::tests::motion_opacity_effect();
        let curve = effect.keyframes.get_mut("percent").unwrap();
        curve
            .fit_motion(
                kinewright_core::ProtectedFrames { intro: 6, outro: 0 },
                TimeCode(30),
                TimeCode(30),
            )
            .unwrap();
        let keys = curve.keyframes.clone();
        clip.effects.push(effect);
        let mut document = mo2_document(clip);
        document.tracks[0].kind = TrackKind::Audio;
        document.media_pool[0].kind = MediaKind::AudioVideo;
        let trim = Operation::TrimClip {
            clip: ClipId(2),
            new_source: TimeCode(0)..TimeCode(5),
        };
        assert!(kinewright_core::apply_batch(&mut document, std::slice::from_ref(&trim)).is_err());
        let (ops, _) = inspector_sends(document.clone(), &["motion_detach"]);
        kinewright_core::apply_batch(&mut document, &ops).unwrap();
        kinewright_core::apply_batch(&mut document, &[trim]).unwrap();
        let fitted = &document.tracks[0].clips[0].effects[0].keyframes["percent"];
        assert_eq!(fitted.keyframes, keys);
        assert!(fitted.motion.is_none());
    }

    /// The generated inspector's green channel dragged in the real app.
    fn solid_channel_sends() -> Vec<Operation> {
        let (mut app, ctx) = reviewer2_solid_app();
        let mut time = 0.0;
        let (_, rects) = reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
        let from = rects
            .iter()
            .find(|(n, _)| n == "solid_g")
            .unwrap()
            .1
            .center();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let press = vec![egui::Event::PointerMoved(from), button(from, true)];
        reviewer2_inspector_frame(&ctx, &mut app, &mut time, press);
        for dx in [15.0, 30.0] {
            let to = egui::Event::PointerMoved(from + egui::vec2(dx, 0.0));
            reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![to]);
        }
        let release = vec![button(from + egui::vec2(30.0, 0.0), false)];
        reviewer2_inspector_frame(&ctx, &mut app, &mut time, release);
        let applied = mo2_applied(&app);
        crate::app::in1_tests::in1_shutdown(&mut app);
        applied
    }

    /// §8 parity checklist as a production-sender gate: every MO2 operation
    /// row is driven through the real surface — inspector, toolbar menu,
    /// Program viewer — and read back from the Core's op log, so a surface
    /// disconnected anywhere between widget and Core fails its row. Every
    /// delivered operation is a registry operation (the agent's path);
    /// `preview_solo` is a registry capability whose Solo sender renders it.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn mo2_parity_checklist_is_complete() {
        let registry = kinewright_agent::operation_tools().expect("the registry builds");
        let registered = |variant: &str| registry.iter().any(|tool| tool.variant == variant);
        let media = || mo2_document(media_clip(ClipId(2), AssetId(1), None));
        let inspector = |presses: &[&str]| {
            let (applied, mut app) = inspector_sends(media(), presses);
            crate::app::in1_tests::in1_shutdown(&mut app);
            applied
        };
        let rows = [
            (
                "SetClipBlendMode",
                "clip header blend dropdown",
                inspector(&["clip_blend_mode", "multiply"]),
            ),
            (
                "SetSolidColor",
                "solid colour editor (channel drag)",
                solid_channel_sends(),
            ),
            (
                "AddSolidClip",
                "+ Layer ▸ New solid",
                crate::timeline_ui::mo2_tests::mo2_layer_menu_sends(false),
            ),
            (
                "AddAdjustmentClip",
                "+ Layer ▸ New adjustment clip",
                crate::timeline_ui::mo2_tests::mo2_layer_menu_sends(true),
            ),
            (
                "AddTransition",
                "+ Transition ▸ push/slide/wipe",
                inspector(&["transition_add", "slide_up"]),
            ),
            (
                "SetEffectParam",
                "Program viewer transform drag",
                crate::preview_ui::mo2_tests::mo2_program_viewer_drag(false).1,
            ),
            (
                "UpsertEffectKeyframe",
                "Program viewer transform drag (keyed)",
                crate::preview_ui::mo2_tests::mo2_program_viewer_drag(true).1,
            ),
        ];
        for (variant, sender, applied) in &rows {
            let produced = variants(applied);
            assert!(
                produced.iter().any(|name| name == variant),
                "{sender} delivers {variant} to the Core: {produced:?}"
            );
            assert!(
                produced.iter().all(|name| registered(name)),
                "{sender}'s operations are all agent-reachable: {produced:?}"
            );
        }
        for operation in MO2_OPERATIONS {
            assert!(registered(operation), "{operation} is in the registry");
            assert!(
                rows.iter().any(|(variant, ..)| *variant == operation),
                "{operation} has a GUI sender"
            );
        }

        // preview_solo: the header's Solo button opens the dialog, which runs
        // the capability with R24's defaults and shows its strip.
        let capabilities =
            kinewright_agent::capability_tool_names().expect("capabilities enumerate");
        assert!(capabilities.iter().any(|name| name == "preview_solo"));
        let (applied, mut app) = inspector_sends(mo2_document(solid_clip()), &["clip_solo"]);
        assert!(applied.is_empty(), "Solo applies nothing: {applied:?}");
        let dialog = app
            .solo_dialog
            .as_ref()
            .expect("the Solo button opens the dialog");
        let sent = (dialog.clip, dialog.full_res, dialog.samples, dialog.context);
        assert_eq!(sent, (ClipId(2), false, 8, None));
        // Whole app frames (`eframe::App::ui`), so the dialog's call site is
        // on the path too, until the capability's report line is painted.
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut frame = eframe::Frame::_new_kittest();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let painted = loop {
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                eframe::App::ui(&mut app, ui, &mut frame);
            });
            let painted = crate::theme::painted_text(&output);
            if painted
                .iter()
                .any(|text| text.starts_with("isolated · 8 of 8 samples"))
            {
                break painted;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no strip: {painted:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let dialog = app.solo_dialog.as_ref().expect("still open");
        assert!(
            dialog
                .strip()
                .is_some_and(|strip| strip.report["clip_id"] == 2),
            "the capability's strip is shown: {painted:?}"
        );
        crate::app::in1_tests::in1_shutdown(&mut app);
    }

    /// R26: a solo request opens the strip dialog, which runs the agent's
    /// own `preview_solo` and shows its typed refusal — the untagged fixture
    /// is refused by managed decode.
    #[test]
    fn mo2_a_solo_request_opens_the_dialog_and_shows_the_typed_refusal() {
        let (_fixture, mut app) = crate::app::in1_tests::in1b_app();
        let clip = app.focused().document.tracks[0].clips[0].id;
        app.submit_inspector_edits(InspectorEdits {
            solo_request: Some((clip, true)),
            ..Default::default()
        });
        let dialog = app.solo_dialog.as_ref().expect("the dialog opens");
        assert_eq!((dialog.clip, dialog.full_res), (clip, true));
        let painted = crate::solo_ui::tests::settle_solo_dialog(&mut app);
        assert!(
            painted
                .iter()
                .any(|text| text.starts_with("solo_render_failed")),
            "the typed refusal is shown: {painted:?}"
        );
        crate::app::in1_tests::in1_shutdown(&mut app);
    }

    // Injected inside inspector_ui::mo2_parity; experiments only.
    fn reviewer2_barrier(app: &mut KinewrightApp) {
        app.focused()
            .core
            .request(kinewright_core::Command::Query(
                kinewright_core::Query::Snapshot,
            ))
            .unwrap();
        crate::app::in1_tests::in1_drain_core(app, 0);
    }
    fn reviewer2_inspector_frame(
        ctx: &egui::Context,
        app: &mut KinewrightApp,
        time: &mut f64,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Rects) {
        *time += 0.05;
        let out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(700.0, 1400.0),
                )),
                time: Some(*time),
                events,
                ..Default::default()
            },
            |ui| {
                let _ = crate::mixer_ui::take_strip_rects();
                app.inspector(ui);
            },
        );
        reviewer2_barrier(app);
        (out, crate::mixer_ui::take_strip_rects())
    }
    fn reviewer2_click(
        ctx: &egui::Context,
        app: &mut KinewrightApp,
        time: &mut f64,
        at: egui::Pos2,
    ) {
        for pressed in [true, false] {
            reviewer2_inspector_frame(
                ctx,
                app,
                time,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }
    fn reviewer2_solid_app() -> (KinewrightApp, egui::Context) {
        let (mut app, _engine) = crate::app::in1_tests::in1_harness(mo2_document(solid_clip()));
        app.focused_mut().selected_clip = Some(ClipId(2));
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        (app, ctx)
    }
    fn reviewer2_rgb(app: &KinewrightApp) -> SolidColor {
        let ClipContent::Solid(c) = app.focused().document.clip(ClipId(2)).unwrap().content else {
            panic!("solid")
        };
        c
    }
    #[test]
    fn reviewer2_mo2_generated_inspector_channel_drags_reach_core_separately() {
        let (mut app, ctx) = reviewer2_solid_app();
        let mut time = 0.0;
        let original = app.focused().document.clone();
        let mut after = vec![];
        for (field, index) in [("solid_r", 0), ("solid_g", 1), ("solid_b", 2)] {
            let (_, rects) = reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
            let from = rects
                .iter()
                .find(|(n, _)| n == field)
                .expect("real generated inspector exposes field")
                .1
                .center();
            let before = reviewer2_rgb(&app);
            reviewer2_inspector_frame(
                &ctx,
                &mut app,
                &mut time,
                vec![
                    egui::Event::PointerMoved(from),
                    egui::Event::PointerButton {
                        pos: from,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            for dx in [15.0, 30.0, 45.0] {
                reviewer2_inspector_frame(
                    &ctx,
                    &mut app,
                    &mut time,
                    vec![egui::Event::PointerMoved(from + egui::vec2(dx, 0.0))],
                );
            }
            reviewer2_inspector_frame(
                &ctx,
                &mut app,
                &mut time,
                vec![egui::Event::PointerButton {
                    pos: from + egui::vec2(45.0, 0.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            let got = reviewer2_rgb(&app);
            let old = [before.r, before.g, before.b];
            let new = [got.r, got.g, got.b];
            assert!(new[index] > old[index]);
            for k in 0..3 {
                if k != index {
                    assert_eq!(new[k], old[k]);
                }
            }
            after.push(app.focused().document.clone());
        }
        for expected in [after[1].clone(), after[0].clone(), original] {
            app.undo();
            reviewer2_barrier(&mut app);
            assert_eq!(app.focused().document, expected);
        }
        crate::app::in1_tests::in1_shutdown(&mut app);
    }

    fn reviewer2_key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }
    #[test]
    fn reviewer2_mo2_separate_typed_channel_edits_are_separate_undo_steps() {
        let (mut app, ctx) = reviewer2_solid_app();
        let mut time = 0.0;
        for number in [150, 170] {
            let (_, rects) = reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
            let at = rects
                .iter()
                .find(|(n, _)| n == "solid_r")
                .unwrap()
                .1
                .center();
            reviewer2_click(&ctx, &mut app, &mut time, at);
            reviewer2_inspector_frame(
                &ctx,
                &mut app,
                &mut time,
                vec![
                    egui::Event::Text(number.to_string()),
                    reviewer2_key(egui::Key::Enter),
                ],
            );
            reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
            assert_eq!(reviewer2_rgb(&app).r, number);
            time += 0.6;
        }
        app.undo();
        reviewer2_barrier(&mut app);
        let restored = reviewer2_rgb(&app).r;
        crate::app::in1_tests::in1_shutdown(&mut app);
        assert_eq!(
            restored, 150,
            "two separately committed text edits must not merge"
        );
    }

    #[test]
    fn reviewer2_mo2_picker_sessions_each_undo_once() {
        let (mut app, ctx) = reviewer2_solid_app();
        let mut time = 0.0;
        let mut after = vec![];
        let initial = app.focused().document.clone();
        for session in 0..2_u8 {
            let (out, rects) = reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
            let label = super::review_c2_inspector::texts(&out)
                .into_iter()
                .find(|(t, _)| t == "Colour")
                .unwrap()
                .1;
            let field = rects.iter().find(|(n, _)| n == "solid_r").unwrap().1;
            let at = egui::pos2(f32::midpoint(label.right(), field.left()), field.center().y);
            reviewer2_click(&ctx, &mut app, &mut time, at);
            reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
            let (out, _) = reviewer2_inspector_frame(&ctx, &mut app, &mut time, vec![]);
            let square = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::epaint::Shape::Mesh(m)
                        if m.calc_bounds().width() > 200.0 && m.calc_bounds().height() > 150.0 =>
                    {
                        Some(m.calc_bounds())
                    }
                    _ => None,
                })
                .expect("the actual picker popup's saturation/value plane");
            for fraction in [
                0.3 + f32::from(session) * 0.2,
                0.4 + f32::from(session) * 0.2,
            ] {
                reviewer2_click(
                    &ctx,
                    &mut app,
                    &mut time,
                    square.min + square.size() * egui::vec2(fraction, 0.3),
                );
            }
            reviewer2_inspector_frame(
                &ctx,
                &mut app,
                &mut time,
                vec![reviewer2_key(egui::Key::Escape)],
            );
            after.push(app.focused().document.clone());
            time += 0.6;
        }
        assert_ne!(after[0], initial);
        assert_ne!(after[0], after[1]);
        for expected in [after[0].clone(), initial] {
            app.undo();
            reviewer2_barrier(&mut app);
            assert_eq!(app.focused().document, expected);
        }
        crate::app::in1_tests::in1_shutdown(&mut app);
    }

    #[test]
    fn reviewer2_mo2_unsupported_adjustment_transition_is_atomic_and_typed() {
        let mut clip = solid_clip();
        clip.content = ClipContent::Adjustment;
        clip.transition_in = Some(Transition {
            name: "push_left".into(),
            duration: TimeCode(6),
        });
        let initial = mo2_document(clip.clone());
        let (mut app, _engine) = crate::app::in1_tests::in1_harness(initial.clone());
        app.send_operation(Operation::SetClipBlendMode {
            clip: clip.id,
            blend_mode: BlendMode::Screen,
        });
        reviewer2_barrier(&mut app);
        let stable = app.focused().document.clone();
        let revision = app.focused().revision;
        let mut surface =
            Surface::new(|ui, pending| transition_section(ui, &stable, &clip, pending));
        surface.press("transition_type");
        let edits = surface.pick(TRANSITION_DESCRIPTORS[0].name, "fade_from_black");
        assert!(
            edits.operations().len() >= 2,
            "the real replacement removes then adds atomically"
        );
        // Assert the exact typed error through the same Core, then drive the app route.
        let response = app
            .focused()
            .core
            .request(kinewright_core::Command::DoBatch(
                edits.operations().to_vec(),
            ))
            .unwrap();
        assert!(format!("{response:?}").contains("TransitionUnsupportedOnAdjustment"));
        app.submit_inspector_edits(edits);
        reviewer2_barrier(&mut app);
        assert_eq!(app.focused().revision, revision);
        assert_eq!(app.focused().document, stable);
        app.undo();
        reviewer2_barrier(&mut app);
        assert_eq!(*app.focused().document, initial);
        crate::app::in1_tests::in1_shutdown(&mut app);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/unit/manual_gesture.rs"]
mod manual_gesture_tests;
