//! A preset belongs to a domain only while its qualifier participates.
//! Count coincident intervals, including automation outside a trimmed clip.

use crate::{Clip, Effect, OpError, TimeCode, WorkingSpace, enabled_runs::positive_runs};
use std::collections::BTreeMap;

pub(crate) fn validate_qualifier(
    clip: &Clip,
    effect: &Effect,
    duration: TimeCode,
) -> Result<(), OpError> {
    if !crate::is_matte_capable_color_node(&effect.name) {
        return Ok(());
    }
    let control = |name: &str, default: i64| {
        (
            effect.keyframes.get(name),
            effect.static_integer_parameter(name).unwrap_or(default) > 0,
            name != "bypass",
        )
    };
    let switches = [
        control("matte_domain_token", 0),
        control("matte_qualifier_enabled", 0),
        control("matte_enabled", 0),
        control("matte_mix_basis_points", crate::MATTE_MIX_BASIS_POINTS_MAX),
        control(crate::LUT_MIX_PARAMETER, crate::LUT_MIX_BASIS_POINTS_MAX),
        control(crate::COLOR_NODE_BYPASS_PARAMETER, 0),
        (clip.enabled_curve.as_deref(), clip.enabled, true),
        (effect.enabled_curve.as_ref(), effect.enabled, true),
    ];
    // Merge simultaneous starts and ends before testing participation. Two
    // adjacent half-open runs never activate the qualifier on the same frame.
    let mut changes = BTreeMap::from([(TimeCode::ZERO, 0_i32)]);
    let mut missing = 0;
    for (curve, on, required) in switches {
        let Some(curve) = curve else {
            if on != required {
                return Ok(());
            }
            continue;
        };
        let delta = if required {
            missing += 1;
            -1
        } else {
            1
        };
        for (start, end) in positive_runs(curve, TimeCode::ZERO, duration) {
            *changes.entry(start).or_default() += delta;
            *changes.entry(end).or_default() -= delta;
        }
    }
    for (_, change) in changes.range(..duration) {
        missing += change;
        if missing == 0 {
            return Err(OpError::UnsupportedColorNodeDomain {
                node: "matte_qualifier",
                qualifier_animated: effect.keyframes.contains_key("matte_qualifier_enabled"),
                clip: clip.id,
                effect: effect.id,
                space: WorkingSpace::Hdr2020,
                supported: WorkingSpace::Sdr709,
            });
        }
    }
    Ok(())
}
