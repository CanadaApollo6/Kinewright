//! CC8 §7 colour node controls and labels.
use eframe::egui;
use kinewright_core::{
    Clip, ClipId, ColorNodeKind, Document, Effect, LutAssetId, LutNodeParams, MatteParams,
    MatteQualifierParams, TimeCode, WorkingReference, WorkingSpace, s_white,
};
use kinewright_media::color_pipeline::{grade709_decode, grade709_encode};

use super::{
    InspectorEdits, MATTE_ENABLED_PARAMETER, MATTE_QUALIFIER_PARAMETERS, color,
    effect_param_operation, input_encoding_label, intent_drag_value, matte_parameter_coalesce_key,
    matte_qualifier_operations, record_matte_edit,
};

const DOMAIN: &str = "matte_domain_token";

/// The two luma endpoints use the neutral reference scale. Keep the
/// widget's value in selector codes so a drag can reach every code.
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

pub(super) fn skin_unavailable(
    ui: &egui::Ui,
    document: &Document,
    clip: &Clip,
    effect: &Effect,
    parameter: &str,
) -> bool {
    if document.color_context.management.working_reference.space != WorkingSpace::Hdr2020
        || (!effect.keyframes.contains_key(DOMAIN)
            && effect.static_integer_parameter(DOMAIN) != Some(1))
    {
        return false;
    }

    // Core checks coincident intervals. Reuse its answer across repaints
    // while the node, clip enablement and evaluated duration are unchanged.
    let id = ui.make_persistent_id(("skin-domain", clip.id, effect.id, parameter));
    let span = egui::Id::new((
        document.clip_duration(clip).ok(),
        clip.enabled,
        &clip.enabled_curve,
    ));
    if let Some((previous, node, blocked)) =
        ui.data(|data| data.get_temp::<(egui::Id, std::sync::Arc<Effect>, bool)>(id))
        && previous == span
        && *node == *effect
    {
        return blocked;
    }
    let enable = effect_param_operation(clip.id, effect.id, parameter, 1);
    let blocked = matches!(
        enable.apply_to_unpublished(&mut document.clone()),
        Err(kinewright_core::BatchError::OperationFailed {
            error: kinewright_core::OpError::UnsupportedColorNodeDomain { .. },
            ..
        })
    );
    ui.data_mut(|data| data.insert_temp(id, (span, std::sync::Arc::new(effect.clone()), blocked)));
    blocked
}

pub(super) fn qualifier_actions(
    ui: &mut egui::Ui,
    space: WorkingSpace,
    clip: ClipId,
    effect: &Effect,
    params: &MatteParams,
    pending: &mut InspectorEdits,
) {
    ui.horizontal_wrapped(|ui| {
        preset(ui, space, clip, effect, params, pending);
        if ui
            .small_button("Reset qualifier")
            .on_hover_text("Return every qualifier control to its neutral.")
            .clicked()
        {
            if params.domain_token != 0 {
                pending.push(effect_param_operation(clip, effect.id, DOMAIN, 0));
            }
            pending.extend(matte_qualifier_operations(
                clip,
                effect.id,
                &MatteQualifierParams::NEUTRAL,
            ));
        }
    });
}

fn preset(
    ui: &mut egui::Ui,
    space: WorkingSpace,
    clip: ClipId,
    effect: &Effect,
    params: &MatteParams,
    pending: &mut InspectorEdits,
) {
    if space == WorkingSpace::Hdr2020 {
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

pub(crate) struct HdrLut {
    pub(crate) asset: LutAssetId,
    authored: String,
    placement: String,
}

impl HdrLut {
    pub(crate) fn for_node(
        document: &Document,
        clip: &Clip,
        effect: &Effect,
        at: TimeCode,
    ) -> Option<Self> {
        if document.color_context.management.working_reference.space != WorkingSpace::Hdr2020 {
            return None;
        }
        let placement = match ColorNodeKind::from_effect_name(&effect.name)? {
            ColorNodeKind::TechnicalLut => "Before corrections",
            ColorNodeKind::CreativeLook => "After corrections",
            _ => return None,
        };
        let evaluated = (!effect.keyframes.is_empty() || effect.enabled_curve.is_some())
            .then(|| effect.evaluated_at(at));
        let current = evaluated.as_ref().unwrap_or(effect);
        let params = LutNodeParams::from_effect(current);
        let asset = document.lut_asset(params.lut_asset_id)?;
        let space = match asset.authored_space {
            WorkingSpace::Sdr709 => "SDR Rec.709",
            WorkingSpace::Hdr2020 => "HDR Rec.2020",
        };
        let encoding = input_encoding_label(params.input_encoding_token);
        let state = if !clip.is_enabled_at(at) || !current.enabled {
            "Disabled"
        } else if params.bypass() {
            "Bypassed"
        } else if params.mix_basis_points == 0 {
            "Zero mix"
        } else if MatteParams::from_effect(current).node_excluded_by_matte() {
            "Excluded by matte"
        } else if asset.authored_space == WorkingSpace::Sdr709 {
            "2020 → 709 → 2020"
        } else {
            "Native Rec.2020"
        };
        Some(Self {
            asset: asset.id,
            authored: format!("Authored in {space} · {encoding}"),
            placement: format!("{placement} · {state}"),
        })
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui) {
        ui.colored_label(color::TEXT_MUTED, &self.authored);
        ui.colored_label(color::TEXT_MUTED, &self.placement);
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
