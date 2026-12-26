//! A preset belongs to a domain only while its qualifier participates.
//! Count coincident intervals, including automation outside a trimmed clip.

use crate::{Clip, Effect, OpError, TimeCode, WorkingSpace, enabled_runs::positive_runs};
use std::collections::{BTreeMap, BTreeSet};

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
                disable_in: None,
                clip: clip.id,
                effect: effect.id,
                space: WorkingSpace::Hdr2020,
                supported: WorkingSpace::Sdr709,
            });
        }
    }
    Ok(())
}

impl Clip {
    /// LUTs that participate on any frame of this clip. Between changes
    /// of the Hold-only asset id, only crossings of zero affect activity.
    #[must_use]
    pub fn active_lut_assets(&self, duration: TimeCode) -> BTreeSet<crate::LutAssetId> {
        self.active_lut_runs(duration)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    pub(crate) fn active_lut_runs(
        &self,
        duration: TimeCode,
    ) -> Vec<(crate::LutAssetId, std::ops::Range<TimeCode>)> {
        #[derive(Clone, Copy)]
        enum Switch {
            ClipEnabled,
            EffectEnabled,
            Parameter(&'static str),
        }
        use Switch::{ClipEnabled, EffectEnabled, Parameter};
        let mut runs = Vec::new();
        for node in self
            .effects
            .iter()
            .filter(|e| crate::is_lut_color_node(&e.name))
        {
            let mut frame = node.evaluated_at(TimeCode::ZERO);
            let mut enabled = self.is_enabled_at(TimeCode::ZERO);
            let mut changes = BTreeMap::from([(TimeCode::ZERO, Vec::new())]);
            let controls = [
                crate::LUT_MIX_PARAMETER,
                crate::COLOR_NODE_BYPASS_PARAMETER,
                "matte_enabled",
                "matte_window_count",
                "matte_invert",
                "matte_qualifier_enabled",
                "matte_mix_basis_points",
            ];
            for (switch, curve) in [
                (ClipEnabled, self.enabled_curve.as_deref()),
                (EffectEnabled, node.enabled_curve.as_ref()),
            ]
            .into_iter()
            .chain(controls.map(|name| (Parameter(name), node.keyframes.get(name))))
            {
                if let Some(curve) = curve {
                    for (start, end) in positive_runs(curve, TimeCode::ZERO, duration) {
                        changes.entry(start).or_default().push((switch, 1));
                        changes.entry(end).or_default().push((switch, 0));
                    }
                }
            }
            if let Some(curve) = node.keyframes.get(crate::LUT_ASSET_ID_PARAMETER) {
                for key in &curve.keyframes {
                    if key.at > TimeCode::ZERO && key.at < duration {
                        changes
                            .entry(key.at)
                            .or_default()
                            .push((Parameter(crate::LUT_ASSET_ID_PARAMETER), key.value));
                    }
                }
            }
            let mut changes = changes.range(..duration).peekable();
            while let Some((&start, updates)) = changes.next() {
                for &(switch, value) in updates {
                    match switch {
                        ClipEnabled => enabled = value > 0,
                        EffectEnabled => frame.enabled = value > 0,
                        Parameter(name) => {
                            frame
                                .parameters
                                .insert(name.into(), crate::ParamValue::Integer(value));
                        }
                    }
                }
                if enabled && frame.enabled && crate::color_node_inactive_reason(&frame).is_none() {
                    let end = changes.peek().map_or(duration, |(&next, _)| next);
                    runs.push((
                        crate::LutNodeParams::from_effect(&frame).lut_asset_id,
                        start..end,
                    ));
                }
            }
        }
        runs
    }
}
