//! MO1 R20: `plan_motion`, the one motion planner.
//!
//! Revision-gated and evidence-only: it returns exact operations and applies
//! nothing. Animated presets author whole-curve [`Operation::SetEffectKeyframes`]
//! on the R1 fine triple (coarse values stay put, fractions ride fine — the
//! canonical-writer rule), so every move is sub-pixel; `pip` writes static
//! [`Operation::SetEffectParam`] instead. A missing `transform` effect is added
//! neutral first. The planner never touches enable (R17).

use std::collections::BTreeMap;

use kinewright_core::{
    AutomationCurve, Clip, ClipId, Document, Effect, EffectId, Keyframe, KeyframeInterpolation,
    Operation, ParamValue, TimeCode, TimelineRevision, TrackKind, apply_batch, effect_descriptor,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

/// MO1 R20: the six `plan_motion` presets, in registry order.
#[cfg(test)]
pub(crate) const MOTION_PRESET_NAMES: [&str; 6] = [
    "push_in",
    "pull_out",
    "pan_left",
    "pan_right",
    "ken_burns",
    "pip",
];

/// MO1 R25: the six presets in registry order, for the in-app plan dialog.
pub const MOTION_PRESETS: [(MotionPreset, &str); 6] = [
    (MotionPreset::PushIn, "push_in"),
    (MotionPreset::PullOut, "pull_out"),
    (MotionPreset::PanLeft, "pan_left"),
    (MotionPreset::PanRight, "pan_right"),
    (MotionPreset::KenBurns, "ken_burns"),
    (MotionPreset::Pip, "pip"),
];

/// MO1 R20: the response budget. A proposal serializing past this fails
/// closed with a summary, never a silently cut curve.
pub(crate) const MOTION_RESPONSE_BUDGET_BYTES: usize = 4096;

/// MO1 R20: the most keys one parameter curve in a proposal may carry. The
/// shipped presets emit two; anything past the cap is decimated, endpoints
/// kept, rather than refused.
pub(crate) const MOTION_MAX_KEYS_PER_CURVE: usize = 8;

/// MO1 R20: the effect every preset moves.
const MOTION_EFFECT_NAME: &str = "transform";

/// MO1 R20: `pip` writes a static bottom-right quarter frame. Positive `y` is
/// screen-down (the WGSL vertex stage negates `offset_y`), so both offsets
/// are positive; 37/50 = 0.74 NDC against the ideal 0.75, one coarse step off
/// the edge — a preset is a starting point, not a layout engine.
const PIP_STATICS: [(&str, i64); 3] = [("scale_percent", 25), ("x_percent", 37), ("y_percent", 37)];

/// MO1 R20: one `plan_motion` preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MotionPreset {
    PushIn,
    PullOut,
    PanLeft,
    PanRight,
    KenBurns,
    Pip,
}

impl MotionPreset {
    /// The wire name, matching [`MOTION_PRESET_NAMES`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PushIn => "push_in",
            Self::PullOut => "pull_out",
            Self::PanLeft => "pan_left",
            Self::PanRight => "pan_right",
            Self::KenBurns => "ken_burns",
            Self::Pip => "pip",
        }
    }
}

/// MO1 R20: arguments for `plan_motion`.
///
/// `deny_unknown_fields` so a misspelled `preset` is refused by name rather
/// than silently planned as the default — there is no default preset.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionPlanArgs {
    /// The timeline revision the proposal is computed against.
    pub expected_revision: TimelineRevision,
    /// The video-track clip the move lands on.
    pub clip_id: ClipId,
    /// Which of the six moves to author.
    pub preset: MotionPreset,
    /// Rebuild the target params' curves instead of refusing them.
    #[serde(default)]
    pub replace: bool,
}

/// MO1 R20: why a motion proposal was refused.
#[derive(Debug, Error)]
pub enum MotionPlanError {
    #[error("timeline revision conflict: expected {expected}, actual {actual}")]
    RevisionConflict {
        expected: TimelineRevision,
        actual: TimelineRevision,
    },
    #[error("clip {0} does not exist")]
    MissingClip(ClipId),
    #[error("clip {clip} is not on a video track (track={track:?})")]
    UnsupportedTrack { clip: ClipId, track: TrackKind },
    #[error("clip {clip} is {duration} frames long; a move needs at least 2 frames")]
    ClipTooShort { clip: ClipId, duration: i64 },
    #[error("clip {clip} already carries curves on {params}; clear them or pass replace: true")]
    ExistingCurves { clip: ClipId, params: String },
    #[error("clip {clip}'s transform {effect} is disabled; enable it or animate an enabled one")]
    DisabledTransform { clip: ClipId, effect: EffectId },
    #[error("the Core transform descriptor is unavailable")]
    MissingDescriptor,
    #[error("could not allocate a fresh transform effect id")]
    EffectIdExhausted,
    #[error("Core rejected the motion proposal: {0}")]
    CoreRejected(String),
}

impl MotionPlanError {
    /// Stable machine-readable recovery code for structured agent responses.
    #[must_use]
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::RevisionConflict { .. } => "revision_conflict",
            Self::MissingClip(_) => "clip_not_found",
            Self::UnsupportedTrack { .. } => "unsupported_track_kind",
            Self::ClipTooShort { .. } => "clip_too_short",
            Self::ExistingCurves { .. } => "motion_curves_exist",
            Self::DisabledTransform { .. } => "motion_transform_disabled",
            Self::MissingDescriptor => "missing_transform_descriptor",
            Self::EffectIdExhausted => "effect_id_exhausted",
            Self::CoreRejected(_) => "motion_plan_core_rejected",
        }
    }

    /// Structured recovery evidence for the agent response.
    #[must_use]
    pub(crate) fn details(&self) -> Value {
        match self {
            Self::RevisionConflict { expected, actual } => {
                json!({"expected_revision": expected, "actual_revision": actual})
            }
            Self::MissingClip(clip) => json!({"clip_id": clip}),
            Self::UnsupportedTrack { clip, track } => {
                json!({"clip_id": clip, "track_kind": track})
            }
            Self::ClipTooShort { clip, duration } => {
                json!({"clip_id": clip, "duration_frames": duration})
            }
            Self::ExistingCurves { clip, params } => {
                json!({"clip_id": clip, "params": params})
            }
            Self::DisabledTransform { clip, effect } => {
                json!({"clip_id": clip, "effect_id": effect})
            }
            Self::MissingDescriptor | Self::EffectIdExhausted => json!({}),
            Self::CoreRejected(error) => json!({"error": error}),
        }
    }
}

/// MO1 R20: one accepted motion proposal — exact operations, nothing applied.
#[derive(Debug)]
pub struct MotionPlan {
    pub expected_revision: TimelineRevision,
    pub clip_id: ClipId,
    pub preset: MotionPreset,
    pub operations: Vec<Operation>,
    pub target_effect_id: EffectId,
    pub created_new_effect: bool,
    /// Parameter name to key count, in emission order.
    pub key_counts: Vec<(String, usize)>,
}

/// N5 K2: how one preset ramp derives its far end from the clip's existing
/// static `S` — every move starts where the still is (no frame-0 jump) and
/// travels the documented distance: additive points for pans and drifts,
/// exact rational factors for the fine zoom (a ×6/5 looks the same whatever
/// the base, so a baked still fit survives the move).
#[derive(Debug, Clone, Copy)]
enum RampSpec {
    /// Ends `(S, S + delta)`.
    Offset(i64),
    /// Ends `(S, S * num / den)`.
    Factor(i64, i64),
}

/// MO1 R20: the animated ramps one preset authors — `(param, spec)` over the
/// clip ends, resolved against the target's static. `pan_left` slides the
/// picture 2400 points toward the left edge (`x` decreases); `pan_right`
/// mirrors it. `ken_burns` zooms ×23/20 while drifting down-left. Ends clamp
/// to the R1 descriptor ranges, so the proposal cannot fail its own validation.
const fn preset_ramps(preset: MotionPreset) -> &'static [(&'static str, RampSpec)] {
    match preset {
        MotionPreset::PushIn => &[("scale_fine_hundredths", RampSpec::Factor(6, 5))],
        MotionPreset::PullOut => &[("scale_fine_hundredths", RampSpec::Factor(5, 6))],
        MotionPreset::PanLeft => &[("x_basis_points", RampSpec::Offset(-2_400))],
        MotionPreset::PanRight => &[("x_basis_points", RampSpec::Offset(2_400))],
        MotionPreset::KenBurns => &[
            ("scale_fine_hundredths", RampSpec::Factor(23, 20)),
            ("x_basis_points", RampSpec::Offset(-1_600)),
            ("y_basis_points", RampSpec::Offset(900)),
        ],
        MotionPreset::Pip => &[],
    }
}

/// N5 K2: resolve one ramp's ends against the target's existing static (or
/// the descriptor neutral for a fresh transform), clamped to the
/// parameter's range. Non-integer statics cannot occur on these params;
/// they fall back to neutral rather than refusing.
fn ramp_ends(
    descriptor: kinewright_core::EffectDescriptor,
    existing: Option<&BTreeMap<String, ParamValue>>,
    name: &str,
    spec: RampSpec,
) -> (i64, i64) {
    let (neutral, min, max) = descriptor
        .parameter(name)
        .map_or((0, i64::MIN, i64::MAX), |param| {
            (param.neutral, param.min, param.max)
        });
    let base = existing
        .and_then(|params| params.get(name))
        .and_then(|value| match value {
            ParamValue::Integer(stored) => Some(*stored),
            _ => None,
        })
        .unwrap_or(neutral);
    let to = match spec {
        RampSpec::Offset(delta) => base.saturating_add(delta),
        RampSpec::Factor(num, den) => base.saturating_mul(num) / den.max(1),
    };
    (base.clamp(min, max), to.clamp(min, max))
}

/// MO1 R20: one two-key eased ramp from `from` at frame 0 to `to` at `end`.
/// The trailing key's interpolation never evaluates (no segment follows it);
/// it rides `EaseInOut` so the curve reads uniformly.
fn ramp_curve(from: i64, to: i64, end: TimeCode) -> AutomationCurve {
    AutomationCurve {
        keyframes: vec![
            Keyframe {
                at: TimeCode::ZERO,
                value: from,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 0,
                tangent_out: 0,
            },
            Keyframe {
                at: end,
                value: to,
                interpolation: KeyframeInterpolation::EaseInOut,
                tangent_in: 0,
                tangent_out: 0,
            },
        ],
    }
}

/// MO1 R20: thin `keys` to at most [`MOTION_MAX_KEYS_PER_CURVE`]. Pure; the
/// shipped presets emit two keys and never reach it, but the cap is enforced
/// rather than assumed.
///
/// N5 K6 tolerance contract, amended N5.1 L6 — the checkable numeric claims,
/// all asserted by `decimation_contract_is_the_exact_kept_set`: at most 8
/// keys out; the first and last (frame, value) equal the input's; every
/// interior bucket contributes its first-minimum and first-maximum key with
/// exact frames and values, so a spike or dip inside any bucket is never
/// dropped and deviation is exactly 0 at every kept key. Between kept keys
/// NO deviation bound is promised — none finite exists (scaling the values
/// scales any gap), so the guarantee there is structural-only, not a
/// Lipschitz bound.
fn decimate_keys(keys: Vec<Keyframe>) -> Vec<Keyframe> {
    if keys.len() <= MOTION_MAX_KEYS_PER_CURVE {
        return keys;
    }
    // Endpoints plus per-bucket min/max: at most 2 + 2 buckets, and buckets
    // is 3 while the cap is 8, so the cap holds by construction.
    let buckets = (MOTION_MAX_KEYS_PER_CURVE - 2) / 2;
    let mut picks = Vec::with_capacity(MOTION_MAX_KEYS_PER_CURVE);
    picks.push(keys[0]);
    let interior = &keys[1..keys.len() - 1];
    let chunk = interior.len().div_ceil(buckets);
    for run in interior.chunks(chunk) {
        let (mut low, mut high) = (run[0], run[0]);
        for key in &run[1..] {
            if key.value < low.value {
                low = *key;
            }
            if key.value > high.value {
                high = *key;
            }
        }
        picks.push(low);
        if high.at != low.at {
            picks.push(high);
        }
    }
    picks.push(keys[keys.len() - 1]);
    picks.sort_by_key(|key| key.at.0);
    picks.dedup_by_key(|key| key.at.0);
    debug_assert!(picks.len() <= MOTION_MAX_KEYS_PER_CURVE);
    picks
}

/// MO1 R20: whether the response fits the byte budget — the text plus the
/// serialized structured body.
#[must_use]
pub(crate) fn motion_response_fits_budget(text: &str, body: &Value) -> bool {
    text.len().saturating_add(body.to_string().len()) <= MOTION_RESPONSE_BUDGET_BYTES
}

/// MO1 R20: what the registry serves for one accepted proposal — the text
/// plus the structured body, either the exact operations or the fail-closed
/// budget summary.
pub(crate) enum MotionProposal {
    Fits { text: String, body: Value },
    OverBudget { text: String, body: Value },
}

/// MO1 R20: render one accepted proposal. A body past the 4 KiB budget fails
/// closed with a summary naming the preset, the clip and the bytes — never a
/// silently cut curve.
pub(crate) fn motion_response(plan: &MotionPlan, operations: Value) -> MotionProposal {
    let key_counts = plan
        .key_counts
        .iter()
        .map(|(name, count)| (name.clone(), json!(*count)))
        .collect::<serde_json::Map<_, _>>();
    let total_keys: usize = plan.key_counts.iter().map(|(_, count)| count).sum();
    let mut body = json!({
        "timeline_revision": plan.expected_revision.0,
        "expected_revision": plan.expected_revision.0,
        "clip_id": plan.clip_id.0,
        "preset": plan.preset.as_str(),
        "target_effect_id": plan.target_effect_id.0,
        "created_new_effect": plan.created_new_effect,
        "key_counts": key_counts,
        "evidence_only": true,
        "applied": false,
        "next": "Review these exact operations; submit them through prepare_edit_plan at the same revision if the edit is requested.",
    });
    // Index assignment moves `operations` in; `json!` interpolation would
    // only borrow it through `to_value`.
    body["operations"] = operations;
    let text = format!(
        "prepared evidence-only {} proposal for clip {} at revision {} ({} key(s) across {} param(s)); no operation was applied",
        plan.preset.as_str(),
        plan.clip_id,
        plan.expected_revision,
        total_keys,
        plan.key_counts.len(),
    );
    if !motion_response_fits_budget(&text, &body) {
        let bytes = text.len().saturating_add(body.to_string().len());
        return MotionProposal::OverBudget {
            text: format!(
                "plan_motion {} proposal for clip {} exceeds the {} B response budget ({} B); no curve was emitted",
                plan.preset.as_str(),
                plan.clip_id,
                MOTION_RESPONSE_BUDGET_BYTES,
                bytes,
            ),
            body: json!({
                "code": "motion_response_over_budget",
                "preset": plan.preset.as_str(),
                "clip_id": plan.clip_id.0,
                "bytes": bytes,
                "budget_bytes": MOTION_RESPONSE_BUDGET_BYTES,
                "evidence_only": true,
                "applied": false,
            }),
        };
    }
    MotionProposal::Fits { text, body }
}

/// MO1 R20: one fresh effect id — one past the document-global maximum, the
/// colour planners' rule, so a planned id can never collide.
fn next_effect_id(document: &Document) -> Option<EffectId> {
    document
        .every_clip()
        .flat_map(|clip| clip.effects.iter())
        .map(|effect| effect.id.0)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .map(EffectId)
}

/// MO1 R20: the clip plus its track kind, or why the clip cannot take a move.
fn motion_clip(
    document: &Document,
    clip_id: ClipId,
) -> Result<(&Clip, TrackKind), MotionPlanError> {
    for track in &document.tracks {
        if let Some(clip) = track.clips.iter().find(|clip| clip.id == clip_id) {
            if !matches!(track.kind, TrackKind::Video) {
                return Err(MotionPlanError::UnsupportedTrack {
                    clip: clip_id,
                    track: track.kind,
                });
            }
            return Ok((clip, track.kind));
        }
    }
    Err(MotionPlanError::MissingClip(clip_id))
}

/// MO1 R20: the effect one proposal targets — its id, whether the proposal
/// creates it, and which of the preset's params already carry curves.
struct MotionTarget {
    effect_id: EffectId,
    created: bool,
    curved: Vec<&'static str>,
}

/// N5 K2: the fine-triple params `pip` also clears — a static frame with a
/// live fine/basis curve underneath would drift.
const PIP_CLEARED_CURVES: [&str; 3] = ["scale_fine_hundredths", "x_basis_points", "y_basis_points"];

/// MO1 R20: resolve the transform one preset moves and refuse the params it
/// must not overwrite. Several same-named transforms stack legally (R19);
/// the proposal targets the first in compositor order and names its id, so
/// the evidence is exact. N5 K2: a disabled first transform yields to the
/// first enabled one, else refuses typed — the planner never animates an
/// effect that renders through.
fn resolve_motion_target(
    document: &Document,
    clip: &Clip,
    preset: MotionPreset,
    replace: bool,
) -> Result<MotionTarget, MotionPlanError> {
    let first = clip
        .effects
        .iter()
        .find(|effect| effect.name == MOTION_EFFECT_NAME);
    let existing = clip
        .effects
        .iter()
        .find(|effect| effect.name == MOTION_EFFECT_NAME && effect.enabled);
    if let (Some(disabled), None) = (first, existing)
        && !disabled.enabled
    {
        return Err(MotionPlanError::DisabledTransform {
            clip: clip.id,
            effect: disabled.id,
        });
    }
    let (effect_id, created) = match existing {
        Some(effect) => (effect.id, false),
        None => (
            next_effect_id(document).ok_or(MotionPlanError::EffectIdExhausted)?,
            true,
        ),
    };
    let target_params: Vec<&str> = if preset == MotionPreset::Pip {
        PIP_STATICS
            .iter()
            .map(|(name, _)| *name)
            .chain(PIP_CLEARED_CURVES.iter().copied())
            .collect()
    } else {
        preset_ramps(preset).iter().map(|(name, _)| *name).collect()
    };
    let curved: Vec<&'static str> = target_params
        .iter()
        .copied()
        .filter(|name| {
            existing.is_some_and(|effect| {
                effect
                    .keyframes
                    .get(*name)
                    .is_some_and(|curve| !curve.keyframes.is_empty())
            })
        })
        .collect();
    if !curved.is_empty() && !replace {
        return Err(MotionPlanError::ExistingCurves {
            clip: clip.id,
            params: curved.join(", "),
        });
    }
    Ok(MotionTarget {
        effect_id,
        created,
        curved,
    })
}

/// MO1 R20: the fresh neutral transform a preset creates when the clip has no
/// usable one — every parameter at its descriptor neutral.
fn new_motion_effect(
    descriptor: kinewright_core::EffectDescriptor,
    target_effect_id: EffectId,
) -> Effect {
    let parameters = descriptor
        .parameters
        .iter()
        .map(|parameter| {
            (
                parameter.name.to_owned(),
                ParamValue::Integer(parameter.neutral),
            )
        })
        .collect::<BTreeMap<_, _>>();
    Effect {
        enabled: true,
        enabled_curve: None,
        id: target_effect_id,
        name: MOTION_EFFECT_NAME.to_owned(),
        parameters,
        keyframes: BTreeMap::new(),
    }
}

/// MO1 R20: plan one preset against `document` at `actual_revision`. Pure over
/// the snapshot; the proposed operations are verified against a scratch copy
/// before they are returned, so a proposal the planner emits is one Core
/// accepts.
///
/// # Errors
///
/// Refuses revision conflicts, missing/non-video/too-short clips, existing
/// curves without `replace`, a missing transform descriptor, and proposals
/// Core itself rejects (see [`MotionPlanError`]).
pub fn plan_motion(
    document: &Document,
    actual_revision: TimelineRevision,
    args: &MotionPlanArgs,
) -> Result<MotionPlan, MotionPlanError> {
    if args.expected_revision != actual_revision {
        return Err(MotionPlanError::RevisionConflict {
            expected: args.expected_revision,
            actual: actual_revision,
        });
    }
    let (clip, _) = motion_clip(document, args.clip_id)?;
    let duration = document
        .clip_duration(clip)
        .map_err(|error| MotionPlanError::CoreRejected(error.to_string()))?;
    if duration.0 < 2 {
        return Err(MotionPlanError::ClipTooShort {
            clip: args.clip_id,
            duration: duration.0,
        });
    }
    let descriptor =
        effect_descriptor(MOTION_EFFECT_NAME).ok_or(MotionPlanError::MissingDescriptor)?;
    let target = resolve_motion_target(document, clip, args.preset, args.replace)?;
    let target_effect_id = target.effect_id;
    let created_new_effect = target.created;

    let mut operations = Vec::new();
    if created_new_effect {
        operations.push(Operation::AddEffect {
            clip: args.clip_id,
            effect: new_motion_effect(descriptor, target_effect_id),
        });
    }
    let mut key_counts = Vec::new();
    let end = TimeCode(duration.0 - 1);
    if args.preset == MotionPreset::Pip {
        for name in target.curved {
            operations.push(Operation::ClearEffectKeyframes {
                clip: args.clip_id,
                effect: target_effect_id,
                name: name.to_owned(),
            });
        }
        for (name, value) in PIP_STATICS {
            operations.push(Operation::SetEffectParam {
                clip: args.clip_id,
                effect: target_effect_id,
                name: name.to_owned(),
                value: ParamValue::Integer(value),
            });
        }
    } else {
        // N5 K2: ramps resolve against the target's statics (`None` for a
        // fresh transform reads neutral), so the move starts where the clip is.
        let existing_params = clip
            .effects
            .iter()
            .find(|effect| effect.id == target_effect_id)
            .map(|effect| &effect.parameters);
        for (name, spec) in preset_ramps(args.preset) {
            let (from, to) = ramp_ends(descriptor, existing_params, name, *spec);
            let curve = AutomationCurve {
                keyframes: decimate_keys(ramp_curve(from, to, end).keyframes),
            };
            key_counts.push(((*name).to_owned(), curve.keyframes.len()));
            operations.push(Operation::SetEffectKeyframes {
                clip: args.clip_id,
                effect: target_effect_id,
                name: (*name).to_owned(),
                curve,
            });
        }
    }
    debug_assert!(
        key_counts
            .iter()
            .all(|(_, count)| *count <= MOTION_MAX_KEYS_PER_CURVE),
        "decimation caps every emitted curve"
    );

    let mut candidate = document.clone();
    apply_batch(&mut candidate, &operations)
        .map_err(|error| MotionPlanError::CoreRejected(error.to_string()))?;
    Ok(MotionPlan {
        expected_revision: actual_revision,
        clip_id: args.clip_id,
        preset: args.preset,
        operations,
        target_effect_id,
        created_new_effect,
        key_counts,
    })
}

#[cfg(test)]
mod tests {
    use kinewright_core::{
        AssetId, AudioMix, ClipContent, ColorContext, ColorDescription, FreezeFrame, MediaAsset,
        MediaCatalog, MediaKind, MediaSourceFingerprint, Rational, Track, TrackId,
    };

    use super::*;

    /// One video- or audio-track document holding a single `duration`-frame
    /// freeze clip (source-range duration, so no asset is needed) carrying
    /// `effects`.
    fn motion_fixture(track_kind: TrackKind, duration: i64, effects: Vec<Effect>) -> Document {
        Document {
            investigator: None,
            imported_from: Vec::new(),
            composites: Vec::new(),
            opened: None,
            catalog: MediaCatalog::default(),
            audio_mix: AudioMix::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: track_kind,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: AssetId(1),
                    source_range: TimeCode::ZERO..TimeCode(duration),
                    content: ClipContent::Freeze(FreezeFrame {
                        source_frame: TimeCode::ZERO,
                    }),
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
                }],
            }],
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "fixture.mp4".into(),
                name: "fixture".into(),
                duration: TimeCode(duration),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: MediaSourceFingerprint::default(),
                color_description: ColorDescription::default(),
                assumed_from: None,
            }],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (1920, 1080),
            duration: TimeCode(duration),
            color_context: ColorContext::default(),
            lut_assets: Vec::new(),
        }
    }

    fn motion_args(preset: MotionPreset, replace: bool) -> MotionPlanArgs {
        MotionPlanArgs {
            expected_revision: TimelineRevision(7),
            clip_id: ClipId(1),
            preset,
            replace,
        }
    }

    fn neutral_transform(id: EffectId) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id,
            name: MOTION_EFFECT_NAME.to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::new(),
        }
    }

    fn keyed_transform(id: EffectId, name: &str, value: i64) -> Effect {
        let mut effect = neutral_transform(id);
        effect.keyframes.insert(
            name.to_owned(),
            AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        effect
    }

    /// MO1 R20: every preset name round-trips through the wire enum, so the
    /// registry order and the planner agree on the six.
    #[test]
    fn every_preset_name_round_trips() {
        for name in MOTION_PRESET_NAMES {
            let decoded: MotionPreset =
                serde_json::from_value(serde_json::json!(name)).expect("a preset decodes");
            assert_eq!(decoded.as_str(), name);
        }
    }

    /// MO1 R25: the in-app plan dialog lists the same six presets in the
    /// same registry order as the wire enum.
    #[test]
    fn gui_preset_list_matches_registry_order() {
        let listed: Vec<&str> = MOTION_PRESETS.iter().map(|preset| preset.1).collect();
        assert_eq!(listed, MOTION_PRESET_NAMES);
        for preset in MOTION_PRESETS {
            assert_eq!(preset.0.as_str(), preset.1);
        }
    }

    /// MO1 R20: the push-in golden — a missing transform is added neutral,
    /// then the fine scale ramps ×1.2 from neutral across the clip ends, eased.
    #[test]
    fn push_in_adds_a_neutral_transform_then_ramps_fine_scale() {
        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect("a clean clip plans");
        assert_eq!(plan.target_effect_id, EffectId(1));
        assert!(plan.created_new_effect);
        assert_eq!(plan.key_counts, [("scale_fine_hundredths".to_owned(), 2)]);
        let Operation::AddEffect { clip, effect } = &plan.operations[0] else {
            panic!("first op adds the transform: {:?}", plan.operations[0]);
        };
        assert_eq!(*clip, ClipId(1));
        assert_eq!(effect.name, "transform");
        assert_eq!(effect.parameters.len(), 11, "all neutrals, explicit");
        let Operation::SetEffectKeyframes {
            clip,
            effect: effect_id,
            name,
            curve,
        } = &plan.operations[1]
        else {
            panic!("second op writes the curve: {:?}", plan.operations[1]);
        };
        assert_eq!(
            (*clip, *effect_id, name.as_str()),
            (ClipId(1), EffectId(1), "scale_fine_hundredths")
        );
        assert_eq!(plan.operations.len(), 2);
        let keys = &curve.keyframes;
        assert_eq!(keys.len(), 2);
        assert_eq!((keys[0].at, keys[0].value), (TimeCode::ZERO, 10_000));
        assert_eq!((keys[1].at, keys[1].value), (TimeCode(59), 12_000));
        assert!(
            keys.iter()
                .all(|key| key.interpolation == KeyframeInterpolation::EaseInOut),
            "eased, both ends"
        );
    }

    /// MO1 R20: the remaining animated preset goldens — values and ramps only;
    /// the push-in pins the op shapes.
    #[test]
    fn animated_preset_ramps_carry_their_documented_values() {
        let document = motion_fixture(TrackKind::Video, 48, Vec::new());
        for (preset, expected) in [
            (
                MotionPreset::PullOut,
                vec![("scale_fine_hundredths", 10_000, 8_333)],
            ),
            (MotionPreset::PanLeft, vec![("x_basis_points", 0, -2_400)]),
            (MotionPreset::PanRight, vec![("x_basis_points", 0, 2_400)]),
            (
                MotionPreset::KenBurns,
                vec![
                    ("scale_fine_hundredths", 10_000, 11_500),
                    ("x_basis_points", 0, -1_600),
                    ("y_basis_points", 0, 900),
                ],
            ),
        ] {
            let plan = plan_motion(&document, TimelineRevision(7), &motion_args(preset, false))
                .expect("a clean clip plans");
            let curves: Vec<(&str, i64, i64)> = plan.operations[1..]
                .iter()
                .map(|operation| {
                    let Operation::SetEffectKeyframes { name, curve, .. } = operation else {
                        panic!("{preset:?} emits whole curves: {operation:?}");
                    };
                    let keys = &curve.keyframes;
                    assert_eq!(keys.len(), 2, "{preset:?} {name}");
                    assert_eq!((keys[0].at, keys[1].at), (TimeCode::ZERO, TimeCode(47)));
                    (name.as_str(), keys[0].value, keys[1].value)
                })
                .collect();
            assert_eq!(curves, expected, "{preset:?}");
        }
    }

    /// MO1 R20: `pip` is static — three `SetEffectParam` on the transform it
    /// adds, no curves anywhere.
    #[test]
    fn pip_writes_static_params_and_no_curves() {
        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::Pip, false),
        )
        .expect("a clean clip plans");
        assert!(plan.created_new_effect);
        assert!(plan.key_counts.is_empty());
        assert_eq!(plan.operations.len(), 4);
        assert!(matches!(plan.operations[0], Operation::AddEffect { .. }));
        let statics: Vec<(&str, i64)> = plan.operations[1..]
            .iter()
            .map(|operation| {
                let Operation::SetEffectParam { name, value, .. } = operation else {
                    panic!("pip emits statics: {operation:?}");
                };
                let ParamValue::Integer(value) = value else {
                    panic!("integer statics: {value:?}");
                };
                (name.as_str(), *value)
            })
            .collect();
        assert_eq!(
            statics,
            [("scale_percent", 25), ("x_percent", 37), ("y_percent", 37)]
        );
    }

    /// MO1 R20: an existing transform is reused in place — no second node —
    /// and the proposal names its id.
    #[test]
    fn an_existing_transform_is_reused_and_named() {
        let document = motion_fixture(TrackKind::Video, 60, vec![neutral_transform(EffectId(4))]);
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect("a static transform plans");
        assert_eq!(plan.target_effect_id, EffectId(4));
        assert!(!plan.created_new_effect);
        assert_eq!(plan.operations.len(), 1);
        assert!(matches!(
            plan.operations[0],
            Operation::SetEffectKeyframes { .. }
        ));
    }

    /// MO1 R20: target params that already carry curves refuse by name unless
    /// `replace` rebuilds them.
    #[test]
    fn existing_curves_refuse_by_name_unless_replace_rebuilds() {
        let document = motion_fixture(
            TrackKind::Video,
            60,
            vec![keyed_transform(
                EffectId(2),
                "scale_fine_hundredths",
                11_000,
            )],
        );
        let refused = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect_err("curves without replace refuse");
        assert_eq!(refused.code(), "motion_curves_exist");
        let message = refused.to_string();
        assert!(message.contains("scale_fine_hundredths"), "{message}");
        assert!(message.contains("replace: true"), "{message}");
        let rebuilt = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, true),
        )
        .expect("replace rebuilds");
        assert_eq!(
            rebuilt.operations.len(),
            1,
            "whole-curve overwrite, no clear needed"
        );
    }

    /// MO1 R20: `pip` with `replace` clears the curved params it then writes
    /// statically; unrelated curves are untouched.
    #[test]
    fn pip_replace_clears_only_the_params_it_writes() {
        let mut effect = keyed_transform(EffectId(2), "scale_percent", 150);
        effect.keyframes.insert(
            "rotation_centidegrees".to_owned(),
            AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 900,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::Pip, true),
        )
        .expect("pip replace plans");
        let Operation::ClearEffectKeyframes { name, .. } = &plan.operations[0] else {
            panic!("first op clears the curved param: {:?}", plan.operations[0]);
        };
        assert_eq!(name, "scale_percent");
        assert_eq!(plan.operations.len(), 4, "one clear plus three statics");
        let mut landed = document.clone();
        apply_batch(&mut landed, &plan.operations).expect("the proposal applies");
        let landed_effect = landed.tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.id == EffectId(2))
            .unwrap();
        assert!(!landed_effect.keyframes.contains_key("scale_percent"));
        assert!(
            landed_effect
                .keyframes
                .contains_key("rotation_centidegrees")
        );
    }

    /// N5 K2: ramps start where the clip is — a push-in on fine 15000 runs
    /// 15000 → 18000 (×1.2), not 10000 → 12000.
    #[test]
    fn push_in_ramps_relative_to_a_non_neutral_fine_static() {
        let mut effect = neutral_transform(EffectId(1));
        effect.parameters.insert(
            "scale_fine_hundredths".to_owned(),
            ParamValue::Integer(15_000),
        );
        let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect("a clean clip plans");
        let Operation::SetEffectKeyframes { curve, .. } = &plan.operations[0] else {
            panic!("{:?}", plan.operations);
        };
        let values: Vec<i64> = curve.keyframes.iter().map(|key| key.value).collect();
        assert_eq!(values, vec![15_000, 18_000]);
    }

    /// N5 K2: every move starts where the clip is — a pull-out runs S to
    /// S/1.2, pans run S to S∓2400 — never from neutral.
    #[test]
    fn pull_out_and_pans_are_relative_to_the_static() {
        let mut effect = neutral_transform(EffectId(1));
        effect.parameters.insert(
            "scale_fine_hundredths".to_owned(),
            ParamValue::Integer(15_000),
        );
        effect
            .parameters
            .insert("x_basis_points".to_owned(), ParamValue::Integer(500));
        let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
        for (preset, param, expected) in [
            (
                MotionPreset::PullOut,
                "scale_fine_hundredths",
                vec![15_000, 12_500],
            ),
            (MotionPreset::PanLeft, "x_basis_points", vec![500, -1_900]),
            (MotionPreset::PanRight, "x_basis_points", vec![500, 2_900]),
        ] {
            let plan = plan_motion(&document, TimelineRevision(7), &motion_args(preset, false))
                .expect("a clean clip plans");
            let Operation::SetEffectKeyframes { name, curve, .. } = &plan.operations[0] else {
                panic!("{preset:?}: {plan:?}");
            };
            assert_eq!(name, param);
            let values: Vec<i64> = curve.keyframes.iter().map(|key| key.value).collect();
            assert_eq!(values, expected, "{preset:?}");
        }
    }

    /// N5 K2: relative ends clamp to the descriptor range instead of failing
    /// their own validation.
    #[test]
    fn relative_ramps_clamp_to_the_descriptor_range() {
        let mut effect = neutral_transform(EffectId(1));
        effect.parameters.insert(
            "scale_fine_hundredths".to_owned(),
            ParamValue::Integer(40_000),
        );
        effect
            .parameters
            .insert("x_basis_points".to_owned(), ParamValue::Integer(-9_000));
        let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect("clamped plans still plan");
        let Operation::SetEffectKeyframes { curve, .. } = &plan.operations[0] else {
            panic!("{plan:?}");
        };
        assert_eq!(curve.keyframes[1].value, 40_000, "fine caps at its max");
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PanLeft, false),
        )
        .expect("clamped plans still plan");
        let Operation::SetEffectKeyframes { curve, .. } = &plan.operations[0] else {
            panic!("{plan:?}");
        };
        let values: Vec<i64> = curve.keyframes.iter().map(|key| key.value).collect();
        assert_eq!(values, vec![-9_000, -10_000]);
    }

    /// N5 K2: a disabled first transform refuses typed rather than animating
    /// an effect that renders through.
    #[test]
    fn disabled_first_transform_refuses_typed() {
        let mut effect = neutral_transform(EffectId(1));
        effect.enabled = false;
        let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
        let refused = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect_err("a disabled transform refuses");
        assert_eq!(refused.code(), "motion_transform_disabled");
        assert!(matches!(refused, MotionPlanError::DisabledTransform { .. }));
    }

    /// N5 K2: ...unless a later transform is enabled — then the plan targets
    /// the enabled one.
    #[test]
    fn disabled_first_transform_yields_to_an_enabled_one() {
        let mut first = neutral_transform(EffectId(1));
        first.enabled = false;
        let document = motion_fixture(
            TrackKind::Video,
            60,
            vec![first, neutral_transform(EffectId(2))],
        );
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect("an enabled transform plans");
        assert_eq!(plan.target_effect_id, EffectId(2));
        assert!(!plan.created_new_effect);
    }

    /// N5 K2: `pip` with `replace` also clears fine/basis-point curves, so no
    /// animation drifts under the static frame.
    #[test]
    fn pip_replace_clears_fine_and_basis_curves() {
        let mut effect = keyed_transform(EffectId(2), "scale_percent", 150);
        // N5.1: the whole fine/basis triple is curved, so a narrowed clear
        // (K2_pip's `[..1]`) cannot hide — every triple member must clear.
        for (name, value) in [
            ("scale_fine_hundredths", 12_000),
            ("x_basis_points", 100),
            ("y_basis_points", -100),
        ] {
            effect.keyframes.insert(
                name.to_owned(),
                AutomationCurve {
                    keyframes: vec![Keyframe {
                        at: TimeCode::ZERO,
                        value,
                        interpolation: KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            );
        }
        let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
        let refused = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::Pip, false),
        )
        .expect_err("pip refuses curved fine without replace");
        assert!(matches!(refused, MotionPlanError::ExistingCurves { .. }));
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::Pip, true),
        )
        .expect("pip replace plans");
        let cleared: Vec<&str> = plan
            .operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::ClearEffectKeyframes { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            cleared,
            vec![
                "scale_percent",
                "scale_fine_hundredths",
                "x_basis_points",
                "y_basis_points",
            ]
        );
    }

    /// MO1 R20: `ken_burns` is a move preset and is NOT refused on video.
    #[test]
    fn ken_burns_is_allowed_on_video() {
        let document = motion_fixture(TrackKind::Video, 120, Vec::new());
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::KenBurns, false),
        )
        .expect("ken_burns plans on video");
        assert_eq!(plan.key_counts.len(), 3);
    }

    /// MO1 R20: audio-track clips, missing clips, stale revisions and
    /// sub-2-frame clips refuse with typed codes.
    #[test]
    fn unplannable_clips_refuse_typed() {
        let audio = motion_fixture(TrackKind::Audio, 60, Vec::new());
        let refused = plan_motion(
            &audio,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect_err("audio-track clips refuse");
        assert_eq!(refused.code(), "unsupported_track_kind");

        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        let missing = MotionPlanArgs {
            clip_id: ClipId(99),
            ..motion_args(MotionPreset::PushIn, false)
        };
        assert_eq!(
            plan_motion(&document, TimelineRevision(7), &missing)
                .expect_err("missing clips refuse")
                .code(),
            "clip_not_found"
        );
        assert!(matches!(
            plan_motion(
                &document,
                TimelineRevision(9),
                &motion_args(MotionPreset::PushIn, false)
            )
            .expect_err("stale revisions refuse"),
            MotionPlanError::RevisionConflict { .. }
        ));

        let single = motion_fixture(TrackKind::Video, 1, Vec::new());
        assert_eq!(
            plan_motion(
                &single,
                TimelineRevision(7),
                &motion_args(MotionPreset::PushIn, false)
            )
            .expect_err("1-frame clips refuse")
            .code(),
            "clip_too_short"
        );
    }

    /// MO1 R20 + N5 K6: decimation keeps the endpoints and every bucket's
    /// value extrema, and leaves short curves alone.
    #[test]
    fn decimation_keeps_endpoints_and_leaves_short_curves_alone() {
        let keys: Vec<Keyframe> = (0..20)
            .map(|at| Keyframe {
                at: TimeCode(at),
                value: at * 100,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect();
        let thinned = decimate_keys(keys.clone());
        assert_eq!(thinned.len(), MOTION_MAX_KEYS_PER_CURVE);
        assert_eq!(thinned.first().unwrap().at, TimeCode::ZERO);
        assert_eq!(thinned.last().unwrap().at, TimeCode(19));
        let mut frames: Vec<i64> = thinned.iter().map(|key| key.at.0).collect();
        frames.dedup();
        assert_eq!(frames.len(), MOTION_MAX_KEYS_PER_CURVE, "no doubled frames");

        let short: Vec<Keyframe> = keys[..8].to_vec();
        assert_eq!(decimate_keys(short.clone()), short);
    }

    /// N5 K6: the tolerance contract structurally — a spike and a dip in the
    /// interior both survive decimation at their exact frames and values.
    #[test]
    fn decimation_keeps_interior_extrema() {
        let keys: Vec<Keyframe> = (0..20)
            .map(|at| Keyframe {
                at: TimeCode(at),
                value: match at {
                    5 => 10_000,
                    13 => -10_000,
                    _ => 0,
                },
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect();
        let thinned = decimate_keys(keys);
        assert!(thinned.len() <= MOTION_MAX_KEYS_PER_CURVE);
        for (at, value) in [(0, 0), (5, 10_000), (13, -10_000), (19, 0)] {
            assert!(
                thinned
                    .iter()
                    .any(|key| key.at == TimeCode(at) && key.value == value),
                "kept keys hold ({at}, {value}): {thinned:?}"
            );
        }
    }

    /// N5.1 L6: the decimation contract as an exact kept set — 12 keys thin
    /// to exactly 8: both endpoints plus every interior bucket's first-min
    /// and first-max at their exact frames and values (ties keep the first
    /// key, strict-inequality scan).
    #[test]
    fn decimation_contract_is_the_exact_kept_set() {
        let keys: Vec<Keyframe> = [
            (0, 5),
            (1, 10),
            (2, 50),
            (3, 30),
            (4, 20),
            (5, 0),
            (6, 40),
            (7, 40),
            (8, 10),
            (9, 70),
            (10, 60),
            (11, 55),
        ]
        .into_iter()
        .map(|(at, value)| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        })
        .collect();
        let thinned = decimate_keys(keys);
        let kept: Vec<(i64, i64)> = thinned.iter().map(|key| (key.at.0, key.value)).collect();
        assert_eq!(
            kept,
            [
                (0, 5),
                (1, 10),
                (2, 50),
                (5, 0),
                (6, 40),
                (9, 70),
                (10, 60),
                (11, 55),
            ],
            "endpoints + every bucket's extrema, exactly"
        );
    }

    /// MO1 R20: the budget helper draws the line at exactly 4 KiB.
    #[test]
    fn the_budget_helper_draws_the_line_at_4kib() {
        let body = json!({"operations": []});
        let room = MOTION_RESPONSE_BUDGET_BYTES - body.to_string().len();
        assert!(motion_response_fits_budget(&"t".repeat(room), &body));
        assert!(!motion_response_fits_budget(&"t".repeat(room + 1), &body));
    }

    /// MO1 R20: a real proposal renders with its exact operations inside the
    /// budget, and carries the evidence-only markers.
    #[test]
    fn a_real_proposal_renders_inside_the_budget() {
        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::KenBurns, false),
        )
        .expect("ken_burns plans");
        let operations = serde_json::to_value(&plan.operations).unwrap();
        let MotionProposal::Fits { text, body } = motion_response(&plan, operations) else {
            panic!("the largest preset fits the budget");
        };
        let bytes = text.len() + body.to_string().len();
        assert!(
            bytes < MOTION_RESPONSE_BUDGET_BYTES,
            "ken_burns renders {bytes} B against a 4 KiB budget"
        );
        assert_eq!(body["applied"], json!(false));
        assert_eq!(body["evidence_only"], json!(true));
        assert_eq!(body["operations"].as_array().unwrap().len(), 4);
    }

    /// MO1 R20: an over-budget proposal fails closed with a summary — the
    /// code, the preset, the clip, the bytes — and no operations.
    #[test]
    fn an_over_budget_proposal_fails_closed_with_a_summary() {
        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        let plan = plan_motion(
            &document,
            TimelineRevision(7),
            &motion_args(MotionPreset::PushIn, false),
        )
        .expect("push_in plans");
        let operations = json!([Value::String("o".repeat(MOTION_RESPONSE_BUDGET_BYTES))]);
        let MotionProposal::OverBudget { text, body } = motion_response(&plan, operations) else {
            panic!("a 4 KiB operation fails closed");
        };
        assert!(text.contains("push_in"), "{text}");
        assert!(text.contains("clip 1"), "{text}");
        assert!(text.contains("no curve was emitted"), "{text}");
        assert_eq!(body["code"], json!("motion_response_over_budget"));
        assert_eq!(body["applied"], json!(false));
        assert!(
            body.get("operations").is_none(),
            "no cut curve leaks: {body}"
        );
    }
}

#[cfg(test)]
#[path = "motion_review_c2.rs"]
mod review_c2;
