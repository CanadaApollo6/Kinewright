use std::collections::BTreeMap;

use super::{Span, check_cancelled, overflow, sampled_overlap};
use crate::{
    CURVE_SCALE, Clip, ClipId, ColorFailureKind, Effect, ExportSettings, Keyframe,
    KeyframeInterpolation, MediaError, ParamValue, TimeCode, effect_compatibility_stage,
    value_at_keys,
};

impl Effect {
    /// Check one evaluated effect against the HDR compositor's compatibility policy.
    ///
    /// # Errors
    /// Returns the unsupported effect and its clip when the caller knows the placement.
    pub fn validate_hdr_compatibility(&self, clip: Option<ClipId>) -> Result<(), MediaError> {
        if !self.enabled || effect_compatibility_stage(&self.name).is_none() {
            return Ok(());
        }
        let value = |name, default| self.static_integer_parameter(name).unwrap_or(default);
        let active = match self.name.as_str() {
            "brightness" | "contrast" | "saturation" => value("percent", 0) != 0,
            "look_lut" => value("preset_token", 0) != 0 && value("intensity_percent", 100) != 0,
            "cube_lut" => value("intensity_percent", 100) != 0,
            _ => true,
        };
        if active {
            return Err(MediaError::ColorContextInvalid {
                field: "compatibility_effect",
                observed: match clip {
                    Some(id) => format!("{} on clip {id}, effect {}", self.name, self.id),
                    None => self.name.clone(),
                },
                allowed: "managed colour nodes in HDR Rec.2020",
                reason: ColorFailureKind::Unavailable,
                location: None,
            });
        }
        Ok(())
    }
}

pub(super) fn refusal(
    clip: &Clip,
    visible: &[Span],
    settings: &ExportSettings,
    sampled: &dyn Fn(&Span) -> Result<bool, MediaError>,
) -> Result<Option<MediaError>, MediaError> {
    let local = |t: TimeCode| t.checked_sub(clip.timeline_start).ok_or_else(overflow);
    let start = local(visible[0].start)?;
    let end = local(visible[visible.len() - 1].end)?;
    for effect in &clip.effects {
        check_cancelled(settings)?;
        if effect_compatibility_stage(&effect.name).is_none()
            || (!effect.enabled && effect.enabled_curve.is_none())
        {
            continue;
        }
        if effect.enabled_curve.is_none() && effect.keyframes.is_empty() {
            if let Err(error) = effect.validate_hdr_compatibility(Some(clip.id)) {
                return Ok(Some(error));
            }
            continue;
        }
        let mut frame = effect.evaluated_at(start);
        let mut changes = BTreeMap::from([(start, Vec::new())]);
        let curves = effect.enabled_curve.iter().map(|c| (None, c)).chain(
            effect
                .keyframes
                .iter()
                .map(|(name, c)| (Some(name.as_str()), c)),
        );
        for (name, curve) in curves {
            let from = curve.keyframes.partition_point(|key| key.at <= start);
            for pair in curve.keyframes[from.saturating_sub(1)..].windows(2) {
                if pair[0].at >= end {
                    break;
                }
                check_cancelled(settings)?;
                let left = start.max(pair[0].at).0;
                let right = (end.0 - 1).min(pair[1].at.0);
                crossings(pair, left, right, &mut |at, value| {
                    changes.entry(at).or_default().push((name, value));
                });
            }
        }
        let mut changes = changes.into_iter().peekable();
        while let Some((left, updates)) = changes.next() {
            check_cancelled(settings)?;
            for (name, value) in updates {
                if let Some(name) = name {
                    frame
                        .parameters
                        .insert(name.into(), ParamValue::Integer(value));
                } else {
                    frame.enabled = value >= 1;
                }
            }
            if let Err(error) = frame.validate_hdr_compatibility(Some(clip.id)) {
                let right = changes.peek().map_or(end, |next| next.0);
                let at = |t| clip.timeline_start.checked_add(t).ok_or_else(overflow);
                if sampled_overlap(visible, &(at(left)?..at(right)?), sampled)? {
                    return Ok(Some(error));
                }
            }
        }
    }
    Ok(None)
}

// Only zero and nonzero matter to these effects. Between ordered keys every
// interpolation except fixed-point EaseInOut is monotone, including Hold.
fn crossings(pair: &[Keyframe], first: i64, last: i64, emit: &mut impl FnMut(TimeCode, i64)) {
    if first >= last || pair[0].value.signum() == pair[1].value.signum() {
        return;
    }
    let value = |at| value_at_keys(pair, at).unwrap_or_default();
    if first + 1 == last {
        if (value(first) == 0) != (value(last) == 0) {
            emit(TimeCode(last), value(last));
        }
        return;
    }
    if pair[0].interpolation == KeyframeInterpolation::EaseInOut {
        if eased_same_sign(pair, first, last) {
            return;
        }
    } else if value(first).signum() == value(last).signum() {
        return;
    }
    let middle = first + (last - first) / 2;
    crossings(pair, first, middle, emit);
    crossings(pair, middle, last, emit);
}

fn eased_same_sign(pair: &[Keyframe], first: i64, last: i64) -> bool {
    let span = pair[1].at.0 - pair[0].at.0;
    let tick = |at| (at - pair[0].at.0) * CURVE_SCALE / span;
    let (lo, hi) = (tick(first), tick(last));
    if lo == hi {
        return true;
    }
    // The exact cubic is monotone. Flooring its square before multiplying
    // by (3 - 2t) loses less than three ticks, flooring again less than one.
    // Pad the endpoints before asking the integer evaluator about the sign.
    let linear = [
        Keyframe {
            at: TimeCode::ZERO,
            interpolation: KeyframeInterpolation::Linear,
            ..pair[0]
        },
        Keyframe {
            at: TimeCode(CURVE_SCALE),
            ..pair[1]
        },
    ];
    let sign = |t, pad| {
        let progress = crate::ease_kernel(t, KeyframeInterpolation::EaseInOut);
        value_at_keys(&linear, progress + pad)
            .unwrap_or_default()
            .signum()
    };
    sign(lo, -4) == sign(hi, 4)
}
