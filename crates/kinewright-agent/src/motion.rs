//! Revision-gated, editable motion proposals for visual clips.
//!
//! Revision-gated and evidence-only: it returns exact operations and applies
//! nothing. Animated presets author whole-curve [`Operation::SetEffectKeyframes`]
//! on opacity or transform channels; `pip` writes static
//! [`Operation::SetEffectParam`] instead. A missing target effect is added
//! neutral first. The planner never touches enable.

use std::collections::BTreeMap;
use std::ops::Range;

use kinewright_core::{
    AutomationCurve, Clip, ClipContent, ClipId, Document, Effect, EffectId, Keyframe,
    KeyframeInterpolation, Operation, ParamValue, TimeCode, TimelineRevision, TrackKind,
    apply_batch, effect_descriptor,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

#[cfg(test)]
pub(crate) const MOTION_PRESET_NAMES: [&str; 15] = [
    "push_in",
    "pull_out",
    "pan_left",
    "pan_right",
    "ken_burns",
    "pip",
    "fade_in",
    "fade_out",
    "slide_in",
    "slide_out",
    "drift",
    "spin",
    "pulse",
    "bounce",
    "wiggle",
];

/// The presets in registry order, for the in-app plan dialog.
pub const MOTION_PRESETS: [(MotionPreset, &str); 15] = [
    (MotionPreset::PushIn, "push_in"),
    (MotionPreset::PullOut, "pull_out"),
    (MotionPreset::PanLeft, "pan_left"),
    (MotionPreset::PanRight, "pan_right"),
    (MotionPreset::KenBurns, "ken_burns"),
    (MotionPreset::Pip, "pip"),
    (MotionPreset::FadeIn, "fade_in"),
    (MotionPreset::FadeOut, "fade_out"),
    (MotionPreset::SlideIn, "slide_in"),
    (MotionPreset::SlideOut, "slide_out"),
    (MotionPreset::Drift, "drift"),
    (MotionPreset::Spin, "spin"),
    (MotionPreset::Pulse, "pulse"),
    (MotionPreset::Bounce, "bounce"),
    (MotionPreset::Wiggle, "wiggle"),
];

/// The presets that only apply to a title clip.
pub const TITLE_MOTION_PRESETS: [(MotionPreset, &str); 1] =
    [(MotionPreset::Typewriter, "typewriter")];

/// MO1 R20: the response budget. A proposal serializing past this fails
/// closed with a summary, never a silently cut curve.
pub(crate) const MOTION_RESPONSE_BUDGET_BYTES: usize = 4096;

/// MO1 R20: the most keys one parameter curve in a proposal may carry. The
/// shipped presets emit at most seven; anything past the cap is decimated, endpoints
/// kept, rather than refused.
pub(crate) const MOTION_MAX_KEYS_PER_CURVE: usize = 8;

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
    FadeIn,
    FadeOut,
    SlideIn,
    SlideOut,
    Drift,
    Spin,
    Pulse,
    Bounce,
    Wiggle,
    Typewriter,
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
            Self::FadeIn => "fade_in",
            Self::FadeOut => "fade_out",
            Self::SlideIn => "slide_in",
            Self::SlideOut => "slide_out",
            Self::Drift => "drift",
            Self::Spin => "spin",
            Self::Pulse => "pulse",
            Self::Bounce => "bounce",
            Self::Wiggle => "wiggle",
            Self::Typewriter => "typewriter",
        }
    }

    #[must_use]
    pub const fn adjustable(self) -> bool {
        !matches!(
            self,
            Self::Pip | Self::FadeIn | Self::FadeOut | Self::Spin | Self::Typewriter
        )
    }

    const fn effect_name(self) -> &'static str {
        match self {
            Self::FadeIn | Self::FadeOut => "opacity",
            _ => MOTION_EFFECT_NAME,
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
    /// Which move to author.
    pub preset: MotionPreset,
    /// Rebuild the target params' curves instead of refusing them.
    #[serde(default)]
    pub replace: bool,
}

/// Controls used while generating keys. No procedural state is needed for playback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MotionOptions {
    pub range: Option<[TimeCode; 2]>,
    pub strength_percent: Option<u16>,
    pub wiggle_seed: Option<u32>,
}

/// MO1 R20: why a motion proposal was refused.
#[derive(Debug, Error)]
pub enum MotionPlanError {
    #[error("timeline revision conflict: expected {expected}, actual {actual}")]
    RevisionConflict {
        expected: TimelineRevision,
        actual: TimelineRevision,
    },
    #[error("{0}")]
    InvalidOptions(&'static str),
    #[error("clip {0} does not exist")]
    MissingClip(ClipId),
    #[error("clip {clip} is not on a video track (track={track:?})")]
    UnsupportedTrack { clip: ClipId, track: TrackKind },
    #[error("clip {clip} is {duration} frames long; a move needs at least 2 frames")]
    ClipTooShort { clip: ClipId, duration: i64 },
    #[error(
        "clip {clip}'s motion range [{start}, {end}) is outside its {duration}-frame duration or empty"
    )]
    InvalidRange {
        clip: ClipId,
        start: TimeCode,
        end: TimeCode,
        duration: TimeCode,
    },
    #[error(
        "clip {clip}'s motion range is {frames} frames long; this move needs at least {minimum} frames"
    )]
    RangeTooShort {
        clip: ClipId,
        frames: i64,
        minimum: i64,
    },
    #[error("clip {clip}'s static pip preset requires the full clip range")]
    StaticPresetRange { clip: ClipId },
    #[error("clip {clip} already carries curves on {params}; clear them or pass replace: true")]
    ExistingCurves { clip: ClipId, params: String },
    #[error("clip {clip}'s transform {effect} is disabled; enable it or animate an enabled one")]
    DisabledTransform { clip: ClipId, effect: EffectId },
    #[error(
        "clip {clip}'s {name} effect {effect} is disabled; enable it or animate an enabled one"
    )]
    DisabledEffect {
        clip: ClipId,
        effect: EffectId,
        name: &'static str,
    },
    #[error("clip {0} is not a title; typewriter reveals the words of a title")]
    TitleRequired(ClipId),
    #[error("title clip {0} has no words to reveal")]
    TitleEmpty(ClipId),
    #[error("the Core transform descriptor is unavailable")]
    MissingDescriptor,
    #[error("the Core {0} descriptor is unavailable")]
    MissingEffectDescriptor(&'static str),
    #[error("could not allocate a fresh motion effect id")]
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
            Self::InvalidOptions(_) => "motion_options_invalid",
            Self::MissingClip(_) => "clip_not_found",
            Self::UnsupportedTrack { .. } => "unsupported_track_kind",
            Self::ClipTooShort { .. } => "clip_too_short",
            Self::InvalidRange { .. } => "motion_range_invalid",
            Self::RangeTooShort { .. } => "motion_range_too_short",
            Self::StaticPresetRange { .. } => "motion_static_range",
            Self::ExistingCurves { .. } => "motion_curves_exist",
            Self::DisabledTransform { .. } => "motion_transform_disabled",
            Self::DisabledEffect { .. } => "motion_effect_disabled",
            Self::TitleRequired(_) => "motion_title_required",
            Self::TitleEmpty(_) => "motion_title_empty",
            Self::MissingDescriptor => "missing_transform_descriptor",
            Self::MissingEffectDescriptor(_) => "missing_motion_descriptor",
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
            Self::InvalidOptions(reason) => json!({"reason": reason}),
            Self::MissingClip(clip)
            | Self::StaticPresetRange { clip }
            | Self::TitleRequired(clip)
            | Self::TitleEmpty(clip) => json!({"clip_id": clip}),
            Self::UnsupportedTrack { clip, track } => {
                json!({"clip_id": clip, "track_kind": track})
            }
            Self::ClipTooShort { clip, duration } => {
                json!({"clip_id": clip, "duration_frames": duration})
            }
            Self::InvalidRange {
                clip,
                start,
                end,
                duration,
            } => {
                json!({"clip_id": clip, "start_frame": start, "end_frame": end, "duration_frames": duration})
            }
            Self::RangeTooShort {
                clip,
                frames,
                minimum,
            } => {
                json!({"clip_id": clip, "range_frames": frames, "minimum_frames": minimum})
            }
            Self::ExistingCurves { clip, params } => {
                json!({"clip_id": clip, "params": params})
            }
            Self::DisabledTransform { clip, effect } => {
                json!({"clip_id": clip, "effect_id": effect})
            }
            Self::DisabledEffect { clip, effect, name } => {
                json!({"clip_id": clip, "effect_id": effect, "effect_name": name})
            }
            Self::MissingDescriptor | Self::EffectIdExhausted => json!({}),
            Self::MissingEffectDescriptor(name) => json!({"effect_name": name}),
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
    /// `None` for a move that keys the clip's content, not an effect.
    pub target_effect_id: Option<EffectId>,
    pub created_new_effect: bool,
    /// Parameter name to key count, in emission order.
    pub key_counts: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Copy)]
enum RampSpec {
    Offset(i64),
    Factor(i64, i64),
    Absolute(i64),
    FullTurn,
}

struct MotionCurveSpec {
    name: &'static str,
    values: &'static [RampSpec],
}

const fn preset_curves(preset: MotionPreset) -> &'static [MotionCurveSpec] {
    use RampSpec::{Absolute, Factor, FullTurn, Offset};
    match preset {
        MotionPreset::PushIn => &[MotionCurveSpec {
            name: "scale_fine_hundredths",
            values: &[Offset(0), Factor(6, 5)],
        }],
        MotionPreset::PullOut => &[MotionCurveSpec {
            name: "scale_fine_hundredths",
            values: &[Offset(0), Factor(5, 6)],
        }],
        MotionPreset::PanLeft => &[MotionCurveSpec {
            name: "x_basis_points",
            values: &[Offset(0), Offset(-2_400)],
        }],
        MotionPreset::PanRight => &[MotionCurveSpec {
            name: "x_basis_points",
            values: &[Offset(0), Offset(2_400)],
        }],
        MotionPreset::KenBurns => &[
            MotionCurveSpec {
                name: "scale_fine_hundredths",
                values: &[Offset(0), Factor(23, 20)],
            },
            MotionCurveSpec {
                name: "x_basis_points",
                values: &[Offset(0), Offset(-1_600)],
            },
            MotionCurveSpec {
                name: "y_basis_points",
                values: &[Offset(0), Offset(900)],
            },
        ],
        MotionPreset::Pip | MotionPreset::Typewriter => &[],
        MotionPreset::FadeIn => &[MotionCurveSpec {
            name: "percent",
            values: &[Absolute(0), Offset(0)],
        }],
        MotionPreset::FadeOut => &[MotionCurveSpec {
            name: "percent",
            values: &[Offset(0), Absolute(0)],
        }],
        MotionPreset::SlideIn => &[MotionCurveSpec {
            name: "x_basis_points",
            values: &[Offset(-10_000), Offset(0)],
        }],
        MotionPreset::SlideOut => &[MotionCurveSpec {
            name: "x_basis_points",
            values: &[Offset(0), Offset(10_000)],
        }],
        MotionPreset::Drift => &[
            MotionCurveSpec {
                name: "x_basis_points",
                values: &[Offset(0), Offset(1_200)],
            },
            MotionCurveSpec {
                name: "y_basis_points",
                values: &[Offset(0), Offset(-600)],
            },
        ],
        MotionPreset::Spin => &[MotionCurveSpec {
            name: "rotation_centidegrees",
            values: &[Offset(0), FullTurn],
        }],
        MotionPreset::Pulse => &[MotionCurveSpec {
            name: "scale_fine_hundredths",
            values: &[Offset(0), Factor(11, 10), Offset(0)],
        }],
        MotionPreset::Bounce => &[MotionCurveSpec {
            name: "y_basis_points",
            values: &[
                Offset(0),
                Offset(-1_800),
                Offset(0),
                Offset(-600),
                Offset(0),
            ],
        }],
        MotionPreset::Wiggle => &[MotionCurveSpec {
            name: "rotation_centidegrees",
            values: &[
                Offset(0),
                Offset(-600),
                Offset(500),
                Offset(-400),
                Offset(300),
                Offset(-200),
                Offset(0),
            ],
        }],
    }
}

fn motion_value(
    descriptor: kinewright_core::EffectDescriptor,
    existing: Option<&BTreeMap<String, ParamValue>>,
    name: &str,
    spec: RampSpec,
    strength: u16,
) -> i64 {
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
        .unwrap_or(neutral)
        .clamp(min, max);
    let value = match spec {
        RampSpec::Offset(delta) => base.saturating_add(delta),
        RampSpec::Factor(num, den) => base.saturating_mul(num) / den.max(1),
        RampSpec::Absolute(value) => value,
        RampSpec::FullTurn if base > 0 => base - 36_000,
        RampSpec::FullTurn => base + 36_000,
    };
    (base + (value - base) * i64::from(strength) / 100).clamp(min, max)
}

fn motion_curve(
    descriptor: kinewright_core::EffectDescriptor,
    existing: Option<&BTreeMap<String, ParamValue>>,
    spec: &MotionCurveSpec,
    range: &Range<TimeCode>,
    preset: MotionPreset,
    options: MotionOptions,
) -> AutomationCurve {
    let segments = i64::try_from(spec.values.len() - 1).unwrap_or(1);
    let span = range.end.0 - range.start.0 - 1;
    let interpolation = if preset == MotionPreset::Spin {
        KeyframeInterpolation::Linear
    } else {
        KeyframeInterpolation::EaseInOut
    };
    let mut seed = options.wiggle_seed.filter(|seed| *seed != 0);
    let keyframes = spec
        .values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let value = match (value, seed.as_mut()) {
                (RampSpec::Offset(delta), Some(state)) if *delta != 0 => {
                    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let amplitude = 50 + i64::from((*state >> 16) % 76);
                    RampSpec::Offset(delta * amplitude / 100)
                }
                _ => *value,
            };
            let index = i64::try_from(index).unwrap_or(0);
            Keyframe {
                at: TimeCode(
                    range.start.0
                        + (span / segments) * index
                        + (span % segments) * index / segments,
                ),
                value: motion_value(
                    descriptor,
                    existing,
                    spec.name,
                    value,
                    options.strength_percent.unwrap_or(100),
                ),
                interpolation,
                tangent_in: 0,
                tangent_out: 0,
            }
        })
        .collect();
    AutomationCurve {
        motion: None,
        keyframes: decimate_keys(keyframes),
    }
}

/// MO1 R20: thin `keys` to at most [`MOTION_MAX_KEYS_PER_CURVE`]. Pure; the
/// shipped presets stay below the cap, but the cap is enforced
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
        "target_effect_id": plan.target_effect_id.map(|effect| effect.0),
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
pub(crate) fn motion_clip(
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
pub(crate) struct MotionTarget {
    pub(crate) effect_id: EffectId,
    pub(crate) created: bool,
    curved: Vec<&'static str>,
}

/// N5 K2: the fine-triple params `pip` also clears — a static frame with a
/// live fine/basis curve underneath would drift.
const PIP_CLEARED_CURVES: [&str; 3] = ["scale_fine_hundredths", "x_basis_points", "y_basis_points"];

fn preset_target(
    document: &Document,
    clip: &Clip,
    preset: MotionPreset,
    replace: bool,
) -> Result<MotionTarget, MotionPlanError> {
    let target_params: Vec<&str> = if preset == MotionPreset::Pip {
        PIP_STATICS
            .iter()
            .map(|(name, _)| *name)
            .chain(PIP_CLEARED_CURVES.iter().copied())
            .collect()
    } else {
        preset_curves(preset).iter().map(|spec| spec.name).collect()
    };
    resolve_motion_target(
        document,
        clip,
        preset.effect_name(),
        &target_params,
        replace,
    )
}

/// MO1 R20: resolve the effect one preset moves and refuse the params it
/// must not overwrite. Several same-named transforms stack legally (R19);
/// the proposal targets the first in compositor order and names its id, so
/// the evidence is exact. N5 K2: a disabled first transform yields to the
/// first enabled one, else refuses typed — the planner never animates an
/// effect that renders through.
pub(crate) fn resolve_motion_target(
    document: &Document,
    clip: &Clip,
    effect_name: &'static str,
    target_params: &[&'static str],
    replace: bool,
) -> Result<MotionTarget, MotionPlanError> {
    let first = clip
        .effects
        .iter()
        .find(|effect| effect.name == effect_name);
    let existing = clip
        .effects
        .iter()
        .find(|effect| effect.name == effect_name && effect.enabled);
    if let (Some(disabled), None) = (first, existing)
        && !disabled.enabled
    {
        return Err(if effect_name == MOTION_EFFECT_NAME {
            MotionPlanError::DisabledTransform {
                clip: clip.id,
                effect: disabled.id,
            }
        } else {
            MotionPlanError::DisabledEffect {
                clip: clip.id,
                effect: disabled.id,
                name: effect_name,
            }
        });
    }
    let (effect_id, created) = match existing {
        Some(effect) => (effect.id, false),
        None => (
            next_effect_id(document).ok_or(MotionPlanError::EffectIdExhausted)?,
            true,
        ),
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

/// MO1 R20: the fresh neutral effect a preset creates when the clip has no
/// usable one — every parameter at its descriptor neutral.
pub(crate) fn new_motion_effect(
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
        name: descriptor.name.to_owned(),
        parameters,
        keyframes: BTreeMap::new(),
    }
}

/// MO1 R20: plan one preset against `document` at `actual_revision`. Pure over
/// the snapshot; the proposed operations are verified against a scratch copy
/// before they are returned, so a proposal the planner emits is one Core
/// accepts. The full clip bounds the plan. The original six presets retain
/// their full-clip timing. New behaviours use short defaults (fade 400 ms,
/// slide 500 ms, drift 2 s, spin 1 s, pulse/wiggle 600 ms, bounce 800 ms),
/// capped to the clip duration. Exits end at the clip's last frame; other
/// behaviours start at frame zero. Use [`plan_motion_in_range`] for exact timing.
///
/// # Errors
///
/// Refuses revision conflicts, missing/non-video/too-short clips, existing
/// curves without `replace`, a missing effect descriptor, and proposals
/// Core itself rejects (see [`MotionPlanError`]).
pub fn plan_motion(
    document: &Document,
    actual_revision: TimelineRevision,
    args: &MotionPlanArgs,
) -> Result<MotionPlan, MotionPlanError> {
    plan_motion_with_options(document, actual_revision, args, MotionOptions::default())
}

/// Plan editable motion over an exact clip-local half-open range.
///
/// Animated keys run from `range.start` through `range.end - 1`; evaluation
/// outside the range holds the respective endpoint. `replace` rebuilds the
/// target channels' whole curves. Static `PiP` accepts only the full clip.
/// Pulse needs three frames, bounce five, wiggle seven, and other moves two.
///
/// # Errors
/// Returns [`MotionPlanError`] for invalid or too-short ranges, revision or
/// target conflicts, and proposals rejected by Core, as with [`plan_motion`].
pub fn plan_motion_in_range(
    document: &Document,
    actual_revision: TimelineRevision,
    args: &MotionPlanArgs,
    range: Range<TimeCode>,
) -> Result<MotionPlan, MotionPlanError> {
    plan_motion_with_options(
        document,
        actual_revision,
        args,
        MotionOptions {
            range: Some([range.start, range.end]),
            ..Default::default()
        },
    )
}

fn default_motion_range(
    document: &Document,
    duration: TimeCode,
    preset: MotionPreset,
    minimum: i64,
) -> Range<TimeCode> {
    let millis = match preset {
        MotionPreset::FadeIn | MotionPreset::FadeOut => 400,
        MotionPreset::SlideIn | MotionPreset::SlideOut => 500,
        MotionPreset::Drift => 2_000,
        MotionPreset::Spin => 1_000,
        MotionPreset::Pulse | MotionPreset::Wiggle => 600,
        MotionPreset::Bounce => 800,
        _ => return TimeCode::ZERO..duration,
    };
    let frames = (i64::from(document.fps.numerator()) * millis
        / (i64::from(document.fps.denominator()) * 1_000))
        .max(minimum)
        .min(duration.0);
    if matches!(preset, MotionPreset::FadeOut | MotionPreset::SlideOut) {
        TimeCode(duration.0 - frames)..duration
    } else {
        TimeCode::ZERO..TimeCode(frames)
    }
}

fn resolve_motion_range(
    document: &Document,
    duration: TimeCode,
    args: &MotionPlanArgs,
    options: MotionOptions,
) -> Result<Range<TimeCode>, MotionPlanError> {
    if options
        .strength_percent
        .is_some_and(|amount| !args.preset.adjustable() || !(1..=200).contains(&amount))
    {
        return Err(MotionPlanError::InvalidOptions(
            "Use 1–200% strength on an adjustable move.",
        ));
    }
    if options.wiggle_seed.is_some() && args.preset != MotionPreset::Wiggle {
        return Err(MotionPlanError::InvalidOptions(
            "Only wiggle accepts a seed.",
        ));
    }
    let range = options.range.map(|[start, end]| start..end);
    let minimum = preset_curves(args.preset)
        .iter()
        .map(|spec| i64::try_from(spec.values.len()).unwrap_or(i64::MAX))
        .max()
        .unwrap_or(2);
    let range =
        range.unwrap_or_else(|| default_motion_range(document, duration, args.preset, minimum));
    if range.start < TimeCode::ZERO || range.start >= range.end || range.end > duration {
        return Err(MotionPlanError::InvalidRange {
            clip: args.clip_id,
            start: range.start,
            end: range.end,
            duration,
        });
    }
    if args.preset == MotionPreset::Pip && range != (TimeCode::ZERO..duration) {
        return Err(MotionPlanError::StaticPresetRange { clip: args.clip_id });
    }
    if range.end.0 - range.start.0 < minimum {
        return Err(MotionPlanError::RangeTooShort {
            clip: args.clip_id,
            frames: range.end.0 - range.start.0,
            minimum,
        });
    }
    Ok(range)
}

/// Plan a move with explicit timing, strength or repeatable wiggle variation.
///
/// # Errors
/// Rejects invalid controls and the same conflicts as [`plan_motion`].
pub fn plan_motion_with_options(
    document: &Document,
    actual_revision: TimelineRevision,
    args: &MotionPlanArgs,
    options: MotionOptions,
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
    if args.preset == MotionPreset::Typewriter {
        return plan_typewriter(document, actual_revision, clip, duration, args, options);
    }
    let range = resolve_motion_range(document, duration, args, options)?;
    let descriptor = effect_descriptor(args.preset.effect_name()).ok_or_else(|| {
        if args.preset.effect_name() == MOTION_EFFECT_NAME {
            MotionPlanError::MissingDescriptor
        } else {
            MotionPlanError::MissingEffectDescriptor(args.preset.effect_name())
        }
    })?;
    let target = preset_target(document, clip, args.preset, args.replace)?;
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
        let existing_params = clip
            .effects
            .iter()
            .find(|effect| effect.id == target_effect_id)
            .map(|effect| &effect.parameters);
        for spec in preset_curves(args.preset) {
            let curve = motion_curve(
                descriptor,
                existing_params,
                spec,
                &range,
                args.preset,
                options,
            );
            key_counts.push((spec.name.to_owned(), curve.keyframes.len()));
            operations.push(Operation::SetEffectKeyframes {
                clip: args.clip_id,
                effect: target_effect_id,
                name: spec.name.to_owned(),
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
        target_effect_id: Some(target_effect_id),
        created_new_effect,
        key_counts,
    })
}

/// How long `typewriter` takes for each word unless a range is given.
const TYPEWRITER_WORD_MILLIS: i64 = 250;

/// Plan the word reveal of one title: two linear keys, no words to all of them.
fn plan_typewriter(
    document: &Document,
    revision: TimelineRevision,
    clip: &Clip,
    duration: TimeCode,
    args: &MotionPlanArgs,
    options: MotionOptions,
) -> Result<MotionPlan, MotionPlanError> {
    const NAME: &str = "words_revealed";
    let ClipContent::Title(title) = &clip.content else {
        return Err(MotionPlanError::TitleRequired(clip.id));
    };
    let words = i64::try_from(title.word_count()).unwrap_or(i64::MAX);
    if words == 0 {
        return Err(MotionPlanError::TitleEmpty(clip.id));
    }
    if title.words_revealed_curve.is_some() && !args.replace {
        return Err(MotionPlanError::ExistingCurves {
            clip: clip.id,
            params: NAME.to_owned(),
        });
    }
    let frames = i64::from(document.fps.numerator())
        .saturating_mul(TYPEWRITER_WORD_MILLIS)
        .saturating_mul(words)
        / (i64::from(document.fps.denominator()) * 1_000);
    let default_end = TimeCode(frames.max(2).min(duration.0));
    let options = MotionOptions {
        range: options.range.or(Some([TimeCode::ZERO, default_end])),
        ..options
    };
    let range = resolve_motion_range(document, duration, args, options)?;
    let key = |at, value| Keyframe {
        at,
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let operations = vec![Operation::SetTitleRevealCurve {
        clip: clip.id,
        curve: Some(AutomationCurve {
            motion: None,
            keyframes: vec![key(range.start, 0), key(TimeCode(range.end.0 - 1), words)],
        }),
    }];
    let mut candidate = document.clone();
    apply_batch(&mut candidate, &operations)
        .map_err(|error| MotionPlanError::CoreRejected(error.to_string()))?;
    Ok(MotionPlan {
        expected_revision: revision,
        clip_id: clip.id,
        preset: args.preset,
        operations,
        target_effect_id: None,
        created_new_effect: false,
        key_counts: vec![(NAME.to_owned(), 2)],
    })
}

#[cfg(test)]
mod tests {
    use kinewright_core::{
        AssetId, AudioMix, ColorContext, ColorDescription, CompositeId, CompositeShot, FreezeFrame,
        MediaAsset, MediaCatalog, MediaKind, MediaSourceFingerprint, Rational, SolidColor, Title,
        Track, TrackId,
    };

    use super::*;

    /// One video- or audio-track document holding a single `duration`-frame
    /// freeze clip (source-range duration, so no asset is needed) carrying
    /// `effects`.
    fn motion_fixture(track_kind: TrackKind, duration: i64, effects: Vec<Effect>) -> Document {
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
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
                    track_matte: None,
                    parent: None,
                    time_remap: None,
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
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (1920, 1080),
            duration: TimeCode(duration),
            color_context: ColorContext::default(),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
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
                motion: None,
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

    fn planned_curve<'a>(plan: &'a MotionPlan, parameter: &str) -> &'a AutomationCurve {
        plan.operations
            .iter()
            .find_map(|operation| match operation {
                Operation::SetEffectKeyframes { name, curve, .. } if name == parameter => {
                    Some(curve)
                }
                _ => None,
            })
            .expect("the proposal carries the requested curve")
    }

    #[test]
    fn new_preset_curves_have_distinct_short_editable_defaults() {
        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        for (preset, effect_name, parameter, frames, values) in [
            (
                MotionPreset::FadeIn,
                "opacity",
                "percent",
                vec![0, 11],
                vec![0, 100],
            ),
            (
                MotionPreset::FadeOut,
                "opacity",
                "percent",
                vec![48, 59],
                vec![100, 0],
            ),
            (
                MotionPreset::SlideIn,
                "transform",
                "x_basis_points",
                vec![0, 14],
                vec![-10_000, 0],
            ),
            (
                MotionPreset::SlideOut,
                "transform",
                "x_basis_points",
                vec![45, 59],
                vec![0, 10_000],
            ),
            (
                MotionPreset::Drift,
                "transform",
                "x_basis_points",
                vec![0, 59],
                vec![0, 1_200],
            ),
            (
                MotionPreset::Spin,
                "transform",
                "rotation_centidegrees",
                vec![0, 29],
                vec![0, 36_000],
            ),
            (
                MotionPreset::Pulse,
                "transform",
                "scale_fine_hundredths",
                vec![0, 8, 17],
                vec![10_000, 11_000, 10_000],
            ),
            (
                MotionPreset::Bounce,
                "transform",
                "y_basis_points",
                vec![0, 5, 11, 17, 23],
                vec![0, -1_800, 0, -600, 0],
            ),
            (
                MotionPreset::Wiggle,
                "transform",
                "rotation_centidegrees",
                vec![0, 2, 5, 8, 11, 14, 17],
                vec![0, -600, 500, -400, 300, -200, 0],
            ),
        ] {
            let plan =
                plan_motion(&document, TimelineRevision(7), &motion_args(preset, false)).unwrap();
            let curve = planned_curve(&plan, parameter);
            assert_eq!(
                curve
                    .keyframes
                    .iter()
                    .map(|key| key.at.0)
                    .collect::<Vec<_>>(),
                frames,
                "{preset:?}"
            );
            assert_eq!(
                curve
                    .keyframes
                    .iter()
                    .map(|key| key.value)
                    .collect::<Vec<_>>(),
                values,
                "{preset:?}"
            );
            let mut applied = document.clone();
            apply_batch(&mut applied, &plan.operations).unwrap();
            let effect = &applied.tracks[0].clips[0].effects[0];
            assert_eq!(effect.name, effect_name);
            if preset == MotionPreset::Drift {
                assert_eq!(
                    planned_curve(&plan, "y_basis_points").keyframes[1].value,
                    -600
                );
            }
        }
    }

    fn title_fixture(text: &str, duration: i64) -> Document {
        let mut document = motion_fixture(TrackKind::Video, duration, Vec::new());
        document.tracks[0].clips[0].content = ClipContent::Title(Title {
            text: text.into(),
            ..Title::default()
        });
        document
    }

    fn reveal_keys(plan: &MotionPlan) -> Vec<(i64, i64)> {
        let [
            Operation::SetTitleRevealCurve {
                curve: Some(curve), ..
            },
        ] = plan.operations.as_slice()
        else {
            panic!("one reveal operation, got {:?}", plan.operations);
        };
        curve
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect()
    }

    #[test]
    fn typewriter_reveals_a_title_word_by_word() {
        let args = motion_args(MotionPreset::Typewriter, false);
        let document = title_fixture("One two three four", 60);
        let plan = plan_motion(&document, TimelineRevision(7), &args).unwrap();
        assert_eq!(reveal_keys(&plan), [(0, 0), (29, 4)]);
        assert_eq!(
            (plan.target_effect_id, plan.created_new_effect),
            (None, false)
        );
        let MotionProposal::Fits { body, .. } =
            motion_response(&plan, serde_json::to_value(&plan.operations).unwrap())
        else {
            panic!("two keys fit the response budget");
        };
        assert_eq!(body["target_effect_id"], Value::Null);
        assert_eq!(body["key_counts"]["words_revealed"], json!(2));

        // A clip shorter than the default, and an exact range.
        let short = title_fixture("One two three four", 10);
        let plan = plan_motion(&short, TimelineRevision(7), &args).unwrap();
        assert_eq!(reveal_keys(&plan), [(0, 0), (9, 4)]);
        let range = TimeCode(6)..TimeCode(20);
        let plan = plan_motion_in_range(&document, TimelineRevision(7), &args, range).unwrap();
        assert_eq!(reveal_keys(&plan), [(6, 0), (19, 4)]);

        let mut revealed = document;
        apply_batch(&mut revealed, &plan.operations).unwrap();
        let error = plan_motion(&revealed, TimelineRevision(7), &args).unwrap_err();
        assert_eq!(error.code(), "motion_curves_exist");
        let replace = motion_args(MotionPreset::Typewriter, true);
        let plan = plan_motion(&revealed, TimelineRevision(7), &replace).unwrap();
        assert_eq!(reveal_keys(&plan), [(0, 0), (29, 4)]);
    }

    #[test]
    fn typewriter_needs_a_title_with_words() {
        let args = motion_args(MotionPreset::Typewriter, false);
        for (document, code) in [
            (
                motion_fixture(TrackKind::Video, 60, Vec::new()),
                "motion_title_required",
            ),
            (title_fixture(" \n ", 60), "motion_title_empty"),
        ] {
            let error = plan_motion(&document, TimelineRevision(7), &args).unwrap_err();
            assert_eq!(error.code(), code);
        }
        let error = plan_motion_with_options(
            &title_fixture("One two", 60),
            TimelineRevision(7),
            &args,
            MotionOptions {
                strength_percent: Some(50),
                ..MotionOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code(), "motion_options_invalid");
    }

    #[test]
    fn new_presets_apply_atomically_refuse_conflicts_and_replace_idempotently() {
        for (preset, _) in &MOTION_PRESETS[6..] {
            let document = motion_fixture(TrackKind::Video, 60, Vec::new());
            let before = document.clone();
            let plan =
                plan_motion(&document, TimelineRevision(7), &motion_args(*preset, false)).unwrap();
            assert_eq!(document, before, "planning is evidence only");
            let wire = serde_json::to_value(&plan.operations).unwrap();
            let operations: Vec<Operation> = serde_json::from_value(wire).unwrap();
            let mut applied = document.clone();
            apply_batch(&mut applied, &operations).unwrap();
            assert!(matches!(
                plan_motion(&applied, TimelineRevision(7), &motion_args(*preset, false)),
                Err(MotionPlanError::ExistingCurves { .. })
            ));
            let replacement =
                plan_motion(&applied, TimelineRevision(7), &motion_args(*preset, true)).unwrap();
            let mut twice = applied.clone();
            apply_batch(&mut twice, &replacement.operations).unwrap();
            assert_eq!(twice, applied, "{preset:?}");
            let mut invalid = operations;
            invalid.push(Operation::SetEffectParam {
                clip: ClipId(1),
                effect: EffectId(0),
                name: "percent".to_owned(),
                value: ParamValue::Integer(10),
            });
            let mut failed = document.clone();
            assert!(apply_batch(&mut failed, &invalid).is_err());
            assert_eq!(
                failed, before,
                "{preset:?} leaves no added effect after failure"
            );
        }
    }

    #[test]
    fn fades_reuse_enabled_opacity_preserve_statics_and_leave_transform_untouched() {
        let transform = keyed_transform(EffectId(2), "scale_fine_hundredths", 15_000);
        let mut disabled = new_motion_effect(effect_descriptor("opacity").unwrap(), EffectId(3));
        disabled.enabled = false;
        let mut opacity = new_motion_effect(effect_descriptor("opacity").unwrap(), EffectId(4));
        opacity
            .parameters
            .insert("percent".to_owned(), ParamValue::Integer(40));
        let document = motion_fixture(
            TrackKind::Video,
            60,
            vec![transform.clone(), disabled.clone(), opacity.clone()],
        );
        for (preset, expected) in [
            (MotionPreset::FadeIn, [0, 40]),
            (MotionPreset::FadeOut, [40, 0]),
        ] {
            let plan =
                plan_motion(&document, TimelineRevision(7), &motion_args(preset, false)).unwrap();
            assert!(!plan.created_new_effect);
            assert_eq!(plan.target_effect_id, Some(EffectId(4)));
            assert_eq!(plan.operations.len(), 1);
            assert_eq!(
                planned_curve(&plan, "percent")
                    .keyframes
                    .iter()
                    .map(|key| key.value)
                    .collect::<Vec<_>>(),
                expected
            );
            let mut applied = document.clone();
            apply_batch(&mut applied, &plan.operations).unwrap();
            assert_eq!(
                applied.tracks[0].clips[0].effects[..2],
                [transform.clone(), disabled.clone()]
            );
            assert_eq!(
                applied.tracks[0].clips[0].effects[2].parameters,
                opacity.parameters
            );
        }
        let disabled_only = motion_fixture(TrackKind::Video, 60, vec![disabled]);
        let error = plan_motion(
            &disabled_only,
            TimelineRevision(7),
            &motion_args(MotionPreset::FadeIn, true),
        )
        .unwrap_err();
        assert!(matches!(
            error,
            MotionPlanError::DisabledEffect {
                name: "opacity",
                ..
            }
        ));
        assert_eq!(error.code(), "motion_effect_disabled");
        assert_eq!(error.details()["effect_id"], json!(3));
    }

    #[test]
    fn new_transform_moves_preserve_photo_fit_and_unrelated_channels() {
        let mut effect = keyed_transform(EffectId(1), "anchor_x_basis_points", 4_000);
        for (name, value) in [
            ("scale_percent", 80),
            ("scale_x_percent", 120),
            ("scale_y_percent", 75),
            ("scale_fine_hundredths", 15_000),
            ("x_percent", 30),
            ("y_percent", -20),
            ("x_basis_points", 700),
            ("y_basis_points", -400),
            ("rotation_centidegrees", 1_000),
        ] {
            effect
                .parameters
                .insert(name.to_owned(), ParamValue::Integer(value));
        }
        let document = motion_fixture(TrackKind::Video, 60, vec![effect.clone()]);
        for (preset, _) in &MOTION_PRESETS[8..] {
            let plan =
                plan_motion(&document, TimelineRevision(7), &motion_args(*preset, false)).unwrap();
            assert_eq!(plan.target_effect_id, Some(EffectId(1)));
            assert!(!plan.created_new_effect);
            let mut applied = document.clone();
            apply_batch(&mut applied, &plan.operations).unwrap();
            let result = &applied.tracks[0].clips[0].effects[0];
            assert_eq!(
                result.parameters, effect.parameters,
                "{preset:?} keeps the fitted statics"
            );
            assert_eq!(
                result.keyframes["anchor_x_basis_points"],
                effect.keyframes["anchor_x_basis_points"]
            );
            for (name, _) in &plan.key_counts {
                let curve = &result.keyframes[name];
                let base = effect.static_integer_parameter(name).unwrap();
                let preserved_end = if *preset == MotionPreset::SlideIn {
                    curve.keyframes.last().unwrap()
                } else {
                    &curve.keyframes[0]
                };
                assert_eq!(preserved_end.value, base, "{preset:?} {name}");
            }
        }
    }

    #[test]
    fn spin_uses_a_full_turn_and_wiggle_is_deterministic_with_preserved_endpoints() {
        for rotation in [-36_000, -1_000, 0, 1_000, 36_000] {
            let mut effect = neutral_transform(EffectId(1));
            effect.parameters.insert(
                "rotation_centidegrees".to_owned(),
                ParamValue::Integer(rotation),
            );
            let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
            let spin = plan_motion(
                &document,
                TimelineRevision(7),
                &motion_args(MotionPreset::Spin, false),
            )
            .unwrap();
            let curve = planned_curve(&spin, "rotation_centidegrees");
            assert_eq!(curve.keyframes[0].value, rotation);
            assert_eq!((curve.keyframes[1].value - rotation).abs(), 36_000);
            assert!(
                curve
                    .keyframes
                    .iter()
                    .all(|key| key.interpolation == KeyframeInterpolation::Linear)
            );
            let args = motion_args(MotionPreset::Wiggle, false);
            let a = plan_motion_in_range(
                &document,
                TimelineRevision(7),
                &args,
                TimeCode(7)..TimeCode(42),
            )
            .unwrap();
            let b = plan_motion_in_range(
                &document,
                TimelineRevision(7),
                &args,
                TimeCode(7)..TimeCode(42),
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&a.operations).unwrap(),
                serde_json::to_value(&b.operations).unwrap()
            );
            let wiggle = planned_curve(&a, "rotation_centidegrees");
            assert_eq!(wiggle.keyframes.len(), 7);
            assert_eq!(
                (wiggle.keyframes[0].at, wiggle.keyframes[0].value),
                (TimeCode(7), rotation)
            );
            assert_eq!(
                (wiggle.keyframes[6].at, wiggle.keyframes[6].value),
                (TimeCode(41), rotation)
            );
            assert!(wiggle.keyframes.iter().any(|key| key.value != rotation));
            assert!(
                wiggle
                    .keyframes
                    .iter()
                    .all(|key| (-36_000..=36_000).contains(&key.value))
            );
        }
    }

    #[test]
    fn strength_and_seed_control_amplitude_without_changing_key_times() {
        let doc = motion_fixture(TrackKind::Video, 60, Vec::new());
        let plan = |preset, strength_percent, wiggle_seed| {
            plan_motion_with_options(
                &doc,
                TimelineRevision(7),
                &motion_args(preset, false),
                MotionOptions {
                    range: None,
                    strength_percent,
                    wiggle_seed,
                },
            )
        };
        let half = plan(MotionPreset::Pulse, Some(50), None).unwrap();
        assert_eq!(
            planned_curve(&half, "scale_fine_hundredths").keyframes[1].value,
            10_500
        );
        let shake = |seed| {
            plan(MotionPreset::Wiggle, Some(70), Some(seed))
                .unwrap()
                .operations
        };
        assert_eq!(shake(17), shake(17));
        assert_ne!(shake(17), shake(18));
        assert!(plan(MotionPreset::Pulse, None, Some(1)).is_err());
        assert!(plan(MotionPreset::Wiggle, Some(201), None).is_err());
        assert!(plan(MotionPreset::FadeIn, Some(50), None).is_err());
    }

    #[test]
    fn new_moves_clamp_values_to_descriptor_ranges() {
        let descriptor = effect_descriptor("transform").unwrap();
        for upper in [false, true] {
            let mut effect = new_motion_effect(descriptor, EffectId(1));
            for parameter in descriptor.parameters {
                effect.parameters.insert(
                    parameter.name.to_owned(),
                    ParamValue::Integer(if upper { parameter.max } else { parameter.min }),
                );
            }
            let document = motion_fixture(TrackKind::Video, 60, vec![effect]);
            for (preset, _) in &MOTION_PRESETS[8..] {
                let plan =
                    plan_motion(&document, TimelineRevision(7), &motion_args(*preset, false))
                        .unwrap();
                for (name, _) in &plan.key_counts {
                    let parameter = descriptor.parameter(name).unwrap();
                    assert!(
                        planned_curve(&plan, name)
                            .keyframes
                            .iter()
                            .all(|key| (parameter.min..=parameter.max).contains(&key.value)),
                        "{preset:?} {name}"
                    );
                }
            }
        }
    }

    #[test]
    fn explicit_ranges_retime_every_animated_preset_and_hold_endpoints() {
        let mut document = motion_fixture(TrackKind::Video, 120, Vec::new());
        document.tracks[0].clips[0].timeline_start = TimeCode(500);
        document.duration = TimeCode(620);
        for (preset, _) in MOTION_PRESETS {
            if preset == MotionPreset::Pip {
                continue;
            }
            let plan = plan_motion_in_range(
                &document,
                TimelineRevision(7),
                &motion_args(preset, false),
                TimeCode(17)..TimeCode(52),
            )
            .unwrap();
            for (name, _) in &plan.key_counts {
                let curve = planned_curve(&plan, name);
                assert_eq!(curve.keyframes[0].at, TimeCode(17), "{preset:?}");
                let last = curve.keyframes.last().unwrap();
                assert_eq!(last.at, TimeCode(51));
                assert_eq!(
                    curve.value_at(TimeCode::ZERO),
                    Some(curve.keyframes[0].value)
                );
                assert_eq!(curve.value_at(TimeCode(119)), Some(last.value));
                assert!(
                    curve
                        .keyframes
                        .windows(2)
                        .all(|pair| pair[0].at < pair[1].at)
                );
            }
            let mut applied = document.clone();
            apply_batch(&mut applied, &plan.operations).unwrap();
        }
    }

    #[test]
    fn ranges_refuse_invalid_and_too_short_moves_and_partial_pip() {
        let document = motion_fixture(TrackKind::Video, 60, Vec::new());
        let args = motion_args(MotionPreset::PushIn, false);
        for range in [
            TimeCode(-1)..TimeCode(20),
            TimeCode(20)..TimeCode(20),
            TimeCode(25)..TimeCode(20),
            TimeCode(0)..TimeCode(61),
            TimeCode(i64::MIN)..TimeCode(i64::MAX),
        ] {
            let error =
                plan_motion_in_range(&document, TimelineRevision(7), &args, range).unwrap_err();
            assert!(matches!(error, MotionPlanError::InvalidRange { .. }));
            assert_eq!(error.code(), "motion_range_invalid");
        }
        for (preset, minimum) in [
            (MotionPreset::PushIn, 2),
            (MotionPreset::Pulse, 3),
            (MotionPreset::Bounce, 5),
            (MotionPreset::Wiggle, 7),
        ] {
            let args = motion_args(preset, false);
            let error = plan_motion_in_range(
                &document,
                TimelineRevision(7),
                &args,
                TimeCode(10)..TimeCode(10 + minimum - 1),
            )
            .unwrap_err();
            assert!(
                matches!(error, MotionPlanError::RangeTooShort { minimum: actual, .. } if actual == minimum)
            );
            assert_eq!(error.code(), "motion_range_too_short");
            assert_eq!(error.details()["minimum_frames"], json!(minimum));
            assert!(
                plan_motion_in_range(
                    &document,
                    TimelineRevision(7),
                    &args,
                    TimeCode(10)..TimeCode(10 + minimum)
                )
                .is_ok()
            );
            if minimum > 2 {
                let short = motion_fixture(TrackKind::Video, minimum - 1, Vec::new());
                assert!(matches!(
                    plan_motion(&short, TimelineRevision(7), &args),
                    Err(MotionPlanError::RangeTooShort { .. })
                ));
            }
        }
        let pip = motion_args(MotionPreset::Pip, false);
        assert!(matches!(
            plan_motion_in_range(
                &document,
                TimelineRevision(7),
                &pip,
                TimeCode(1)..TimeCode(60)
            ),
            Err(MotionPlanError::StaticPresetRange { .. })
        ));
        let full = plan_motion_in_range(
            &document,
            TimelineRevision(7),
            &pip,
            TimeCode::ZERO..TimeCode(60),
        )
        .unwrap();
        let default = plan_motion(&document, TimelineRevision(7), &pip).unwrap();
        assert_eq!(
            serde_json::to_value(&full.operations).unwrap(),
            serde_json::to_value(&default.operations).unwrap()
        );
        assert!(matches!(
            plan_motion_in_range(
                &document,
                TimelineRevision(8),
                &args,
                TimeCode(-1)..TimeCode(99)
            ),
            Err(MotionPlanError::RevisionConflict { .. })
        ));
    }

    #[test]
    fn motion_ranges_use_playback_duration_in_project_frames() {
        let mut document = motion_fixture(TrackKind::Video, 120, Vec::new());
        document.tracks[0].clips[0].content = ClipContent::Media;
        document.tracks[0].clips[0].speed_percent = 200;
        document.media_pool[0].fps = Rational::new(60, 1).unwrap();
        document.duration = TimeCode(30);
        let args = motion_args(MotionPreset::SlideOut, false);
        let plan = plan_motion_in_range(
            &document,
            TimelineRevision(7),
            &args,
            TimeCode(20)..TimeCode(30),
        )
        .unwrap();
        assert_eq!(
            planned_curve(&plan, "x_basis_points").keyframes[1].at,
            TimeCode(29)
        );
        assert!(matches!(
            plan_motion_in_range(
                &document,
                TimelineRevision(7),
                &args,
                TimeCode(20)..TimeCode(31)
            ),
            Err(MotionPlanError::InvalidRange {
                duration: TimeCode(30),
                ..
            })
        ));
    }

    #[test]
    fn motion_supports_titles_solids_stills_freezes_and_composite_clips() {
        for content in [
            ClipContent::Title(Title::default()),
            ClipContent::Solid(SolidColor::default()),
            ClipContent::Freeze(FreezeFrame {
                source_frame: TimeCode::ZERO,
            }),
            ClipContent::Composite(CompositeId(1)),
        ] {
            let mut document = motion_fixture(TrackKind::Video, 60, Vec::new());
            document.tracks[0].clips[0].content = content;
            if matches!(
                document.tracks[0].clips[0].content,
                ClipContent::Composite(_)
            ) {
                document.composites.push(CompositeShot {
                    id: CompositeId(1),
                    name: "Shot".to_owned(),
                    template_fields: kinewright_core::TemplateFields::All,
                    tracks: Vec::new(),
                    markers: Vec::new(),
                    audio_mix: AudioMix::default(),
                    fps: document.fps,
                    resolution: document.resolution,
                    duration: TimeCode::ZERO,
                });
            }
            if matches!(document.tracks[0].clips[0].content, ClipContent::Freeze(_)) {
                document.media_pool[0].kind = MediaKind::Image;
                document.media_pool[0].duration = TimeCode(1);
            }
            for (preset, _) in MOTION_PRESETS {
                let plan = plan_motion(&document, TimelineRevision(7), &motion_args(preset, false))
                    .unwrap();
                let mut applied = document.clone();
                apply_batch(&mut applied, &plan.operations).unwrap();
                assert_eq!(
                    applied.tracks[0].clips[0].content,
                    document.tracks[0].clips[0].content
                );
            }
        }
    }

    #[test]
    fn all_presets_fit_wire_and_key_budgets_with_large_ids_and_frame_offsets() {
        let duration = kinewright_core::MAX_KEY_FRAME_OFFSET + 1;
        let mut document = motion_fixture(TrackKind::Video, duration, Vec::new());
        document.tracks[0].clips[0].id = ClipId(u64::MAX);
        document.tracks[0].clips[0].effects.push(new_motion_effect(
            effect_descriptor("brightness").unwrap(),
            EffectId(u64::MAX - 1),
        ));
        for (preset, _) in MOTION_PRESETS {
            let args = MotionPlanArgs {
                expected_revision: TimelineRevision(u64::MAX),
                clip_id: ClipId(u64::MAX),
                preset,
                replace: false,
            };
            let plan = plan_motion_in_range(
                &document,
                TimelineRevision(u64::MAX),
                &args,
                TimeCode::ZERO..TimeCode(duration),
            )
            .unwrap();
            assert_eq!(plan.target_effect_id, Some(EffectId(u64::MAX)));
            assert!(plan.key_counts.iter().all(|(_, count)| *count <= 8));
            let operations = serde_json::to_value(&plan.operations).unwrap();
            let MotionProposal::Fits { text, body } = motion_response(&plan, operations) else {
                panic!("{preset:?} exceeds the response budget");
            };
            assert!(text.len() + body.to_string().len() <= 4096, "{preset:?}");
        }
    }

    #[test]
    fn legacy_presets_keep_full_clip_defaults_and_two_frame_support() {
        for duration in [2, 60] {
            let document = motion_fixture(TrackKind::Video, duration, Vec::new());
            for (preset, _) in &MOTION_PRESETS[..6] {
                let args = motion_args(*preset, false);
                let default = plan_motion(&document, TimelineRevision(7), &args).unwrap();
                let explicit = plan_motion_in_range(
                    &document,
                    TimelineRevision(7),
                    &args,
                    TimeCode::ZERO..TimeCode(duration),
                )
                .unwrap();
                assert_eq!(
                    serde_json::to_value(&default.operations).unwrap(),
                    serde_json::to_value(&explicit.operations).unwrap()
                );
            }
        }
    }

    /// MO1 R20: every preset name round-trips through the wire enum, so the
    /// registry order and the planner agree.
    #[test]
    fn every_preset_name_round_trips() {
        for name in MOTION_PRESET_NAMES {
            let decoded: MotionPreset =
                serde_json::from_value(serde_json::json!(name)).expect("a preset decodes");
            assert_eq!(decoded.as_str(), name);
        }
    }

    /// MO1 R25: the in-app plan dialog lists the same presets in the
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
        assert_eq!(plan.target_effect_id, Some(EffectId(1)));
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
        assert_eq!(plan.target_effect_id, Some(EffectId(4)));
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
                motion: None,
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
        assert_eq!(plan.target_effect_id, Some(EffectId(2)));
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
                    motion: None,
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
