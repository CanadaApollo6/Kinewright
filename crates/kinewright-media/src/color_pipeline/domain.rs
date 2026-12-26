use kinewright_core::{
    BT709_TO_BT2020, BT2020_TO_BT709, ColorFailureKind, Effect, MatteParams, MediaError,
    WorkingReference, WorkingSpace, apply_matrix, display_to_scene, s_white, scene_to_working,
};

use super::{BT709_LUMA_BLUE, BT709_LUMA_GREEN, BT709_LUMA_RED, grade709_encode};

#[derive(Clone, Copy)]
pub(crate) enum GradeDomain {
    Sdr709,
    Hdr2020 {
        g_max: f32,
        white: f32,
        peak: f32,
        gamma: f32,
        scene_white: f32,
    },
}

impl GradeDomain {
    #[allow(
        clippy::cast_precision_loss,
        reason = "validated nits are at most 10000"
    )]
    pub(crate) fn new(reference: WorkingReference) -> Result<Self, MediaError> {
        let invalid = |observed| MediaError::ColorContextInvalid {
            field: "working_reference",
            observed,
            allowed: "100..=400 nits white and 400..=10000 nits peak",
            reason: ColorFailureKind::Settings,
            location: None,
        };
        let gamma = reference.gamma().map_err(|e| invalid(e.to_string()))?;
        match reference.space {
            WorkingSpace::Sdr709 => Ok(Self::Sdr709),
            WorkingSpace::Hdr2020 => {
                let white = reference.reference_white_nits as f32;
                let peak = reference.peak_nits as f32;
                let scene_white =
                    s_white(white, peak, gamma).map_err(|e| invalid(e.to_string()))?;
                Ok(Self::Hdr2020 {
                    g_max: grade709_encode(scene_white.recip()),
                    white,
                    peak,
                    gamma,
                    scene_white,
                })
            }
        }
    }

    pub(crate) const fn is_hdr(self) -> bool {
        matches!(self, Self::Hdr2020 { .. })
    }

    /// Insert an authored sRGB graphic after its transfer has been removed.
    pub(crate) fn insert_graphic(self, linear: [f32; 3]) -> Result<[f32; 3], MediaError> {
        let Self::Hdr2020 {
            white,
            peak,
            gamma,
            scene_white,
            ..
        } = self
        else {
            return Ok(linear);
        };
        if linear.map(f32::to_bits) == [1.0_f32.to_bits(); 3] {
            return Ok([1.0; 3]);
        }
        apply_matrix(BT709_TO_BT2020, linear)
            .and_then(|rgb| display_to_scene(rgb.map(|v| v * white), peak, gamma))
            .and_then(|scene| scene_to_working(scene, scene_white))
            .map_err(|e| MediaError::ColorContextInvalid {
                field: "graphic_color",
                observed: e.to_string(),
                allowed: "finite sRGB color",
                reason: ColorFailureKind::NonFiniteSample,
                location: None,
            })
    }

    pub(super) const fn space(self) -> WorkingSpace {
        match self {
            Self::Sdr709 => WorkingSpace::Sdr709,
            Self::Hdr2020 { .. } => WorkingSpace::Hdr2020,
        }
    }

    pub(super) fn luma(self, [r, g, b]: [f32; 3]) -> f32 {
        match self {
            Self::Sdr709 => BT709_LUMA_RED * r + BT709_LUMA_GREEN * g + BT709_LUMA_BLUE * b,
            Self::Hdr2020 { .. } => 0.2627 * r + 0.6780 * g + 0.0593 * b,
        }
    }

    pub(super) fn selectors(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Sdr709 => rgb.map(|v| grade709_encode(v).clamp(0.0, 1.0)),
            Self::Hdr2020 { g_max, .. } => {
                rgb.map(|v| grade709_encode(v.max(0.0)).min(g_max) / g_max)
            }
        }
    }
}

pub(super) fn convert(rgb: [f32; 3], from: WorkingSpace, to: WorkingSpace) -> [f32; 3] {
    let matrix = match (from, to) {
        (WorkingSpace::Sdr709, WorkingSpace::Hdr2020) => BT709_TO_BT2020,
        (WorkingSpace::Hdr2020, WorkingSpace::Sdr709) => BT2020_TO_BT709,
        _ => return rgb,
    };
    apply_matrix(matrix, rgb).unwrap_or([f32::NAN; 3])
}

pub(super) fn sdr_qualifier(params: &MatteParams) -> bool {
    params.domain_token == 1 && params.is_enabled() && params.qualifier.is_enabled()
}

pub(super) fn qualifier_error() -> MediaError {
    MediaError::ColorContextInvalid {
        field: "matte_domain_token",
        observed: "SDR skin qualifier in HDR Rec.2020".to_owned(),
        allowed: "generic qualifier",
        reason: ColorFailureKind::Qualifier,
        location: None,
    }
}

pub(crate) fn validate_hdr_effects(effects: &[Effect]) -> Result<(), MediaError> {
    for effect in effects.iter().filter(|e| e.enabled) {
        if kinewright_core::effect_compatibility_stage(&effect.name).is_some() {
            let value = |name, default| effect.static_integer_parameter(name).unwrap_or(default);
            let active = match effect.name.as_str() {
                "brightness" | "contrast" | "saturation" => value("percent", 0) != 0,
                "look_lut" => value("preset_token", 0) != 0 && value("intensity_percent", 100) != 0,
                "cube_lut" => value("intensity_percent", 100) != 0,
                _ => true,
            };
            if active {
                return Err(MediaError::ColorContextInvalid {
                    field: "compatibility_effect",
                    observed: effect.name.clone(),
                    allowed: "managed colour nodes in HDR Rec.2020",
                    reason: ColorFailureKind::Unavailable,
                    location: None,
                });
            }
        }
        if kinewright_core::is_matte_capable_color_node(&effect.name)
            && kinewright_core::color_node_inactive_reason(effect).is_none()
            && sdr_qualifier(&MatteParams::from_effect(effect))
        {
            return Err(qualifier_error());
        }
    }
    Ok(())
}
