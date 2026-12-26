//! CC8 §7. Only the two luma endpoints use the neutral reference scale.
//! Keep the widget's value in selector codes so a drag can reach every code.
use eframe::egui;
use kinewright_core::{WorkingReference, WorkingSpace, s_white};
use kinewright_media::color_pipeline::{grade709_decode, grade709_encode};

use super::{
    ClipId, Effect, InspectorEdits, MATTE_ENABLED_PARAMETER, MATTE_QUALIFIER_PARAMETERS,
    MatteParams, MatteQualifierParams, color, effect_param_operation, intent_drag_value,
    matte_parameter_coalesce_key, matte_qualifier_operations, record_matte_edit,
};

const DOMAIN: &str = "matte_domain_token";

#[derive(Clone, Copy)]
struct Luma {
    peak: f32,
    gamma: f32,
    white: f32,
    maximum: f32,
}

impl Luma {
    fn new(reference: WorkingReference) -> Option<Self> {
        let gamma = reference.gamma().ok()?;
        let peak = f32::from(u16::try_from(reference.peak_nits).ok()?);
        let nits = f32::from(u16::try_from(reference.reference_white_nits).ok()?);
        let white = s_white(nits, peak, gamma).ok()?;
        Some(Self {
            peak,
            gamma,
            white,
            maximum: grade709_encode(white.recip()),
        })
    }

    fn parse(self, text: &str) -> Option<f64> {
        let nits: f32 = text.trim().parse().ok()?;
        if !nits.is_finite() {
            return None;
        }
        let scene = (nits.clamp(0.0, self.peak) / self.peak).powf(self.gamma.recip());
        let selector = grade709_encode(scene / self.white) / self.maximum;
        Some(f64::from((10_000.0 * selector.clamp(0.0, 1.0)).round()))
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "DragValue stores integral codes in 0..=10000"
    )]
    fn format(self, code: f64) -> String {
        if code >= 10_000.0 {
            return self.peak.to_string();
        }
        let scene = grade709_decode(code as f32 / 10_000.0 * self.maximum) * self.white;
        let nits = self.peak * scene.powf(self.gamma);
        // Near black, two decimal places can cover several selector steps.
        let short = format!("{nits:.2}");
        if self.parse(&short) == Some(code) {
            short
        } else {
            format!("{nits:.6}")
        }
    }
}

pub(super) fn endpoint(
    ui: &mut egui::Ui,
    reference: WorkingReference,
    clip: ClipId,
    effect: &Effect,
    name: &str,
    value: i64,
    pending: &mut InspectorEdits,
) {
    let Some(scale) = Luma::new(reference) else {
        ui.colored_label(color::STATUS_WARNING, "Invalid HDR reference");
        return;
    };
    let mut edited = value;
    let response = ui.add(intent_drag_value(&mut edited, |field| {
        field
            .range(0..=10_000)
            .update_while_editing(false)
            .custom_formatter(move |code, _| scale.format(code))
            .custom_parser(move |text| scale.parse(text))
    }));
    record_matte_edit(
        &response,
        clip,
        effect.id,
        name,
        (value, edited),
        &matte_parameter_coalesce_key(clip, effect.id, name),
        pending,
    );
}

pub(super) fn skin_unavailable(space: WorkingSpace, effect: &Effect, params: &MatteParams) -> bool {
    space == WorkingSpace::Hdr2020
        && effect.keyframes.get(DOMAIN).map_or_else(
            || params.domain_token == 1,
            |curve| curve.keyframes.iter().any(|key| key.value == 1),
        )
}

pub(super) fn preset(
    ui: &mut egui::Ui,
    space: WorkingSpace,
    clip: ClipId,
    effect: &Effect,
    params: &MatteParams,
    pending: &mut InspectorEdits,
) {
    if space == WorkingSpace::Hdr2020 {
        if skin_unavailable(space, effect, params) {
            ui.colored_label(color::STATUS_WARNING, "Skin preset · SDR only");
        }
        return;
    }
    let keyed = [DOMAIN, MATTE_ENABLED_PARAMETER]
        .iter()
        .chain(&MATTE_QUALIFIER_PARAMETERS)
        .any(|name| effect.keyframes.contains_key(*name));
    if ui
        .add_enabled(
            !keyed,
            egui::Button::new("Skin (SDR)")
                .small()
                .selected(params.domain_token == 1),
        )
        .clicked()
    {
        // CC5 chart skin patches span 17.65–19.29° in the qualifier hue space.
        let skin = MatteQualifierParams {
            enabled: 1,
            hue_center_cd: 1900,
            hue_width_cd: 1000,
            hue_softness_cd: 300,
            ..MatteQualifierParams::NEUTRAL
        };
        pending.push(effect_param_operation(clip, effect.id, DOMAIN, 1));
        pending.extend(matte_qualifier_operations(clip, effect.id, &skin));
        pending.push(effect_param_operation(
            clip,
            effect.id,
            MATTE_ENABLED_PARAMETER,
            1,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_displayed_code_round_trips_including_the_toe_and_peak() {
        for (white, peak) in [
            (203, 1000),
            (100, 400),
            (400, 400),
            (400, 10_000),
            (100, 10_000),
        ] {
            let scale = Luma::new(WorkingReference {
                space: WorkingSpace::Hdr2020,
                reference_white_nits: white,
                peak_nits: peak,
            })
            .unwrap();
            for code in 0..=10000 {
                let text = scale.format(f64::from(code));
                assert_eq!(
                    scale.parse(&text),
                    Some(f64::from(code)),
                    "{white}/{peak} {code} {text}"
                );
            }
            assert_eq!(scale.parse("NaN"), None);
            assert_eq!(scale.parse("inf"), None);
        }
    }
}
