mod delivery;
mod proofs;

use kinewright_core::{
    Analysis, AssetId, ColorSourceProfile, ColorSourceProfileAssumption, ColorWhitePoint,
    DeliveryLane, Document, Export, TimeCode,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::{
    ColorAssertionOutcome, ColorEvalEvidence, ColorEvidenceQuantity, color_not_measured,
    color_outcome, color_unmeasurable,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdrEvalRequest {
    pub source_asset: AssetId,
    pub insertion_frame: TimeCode,
    pub programme_range: std::ops::Range<TimeCode>,
    pub lane: DeliveryLane,
}

impl HdrEvalRequest {
    pub(super) fn two_frame_chart() -> Self {
        Self {
            source_asset: AssetId(1),
            insertion_frame: TimeCode::ZERO,
            programme_range: TimeCode::ZERO..TimeCode(2),
            lane: DeliveryLane::YoutubeHlg,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HdrEvalEvidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr_import: Option<HdrImport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insertion: Option<Insertion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub programme_light: Option<RenderedLight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lane_tags: Option<LaneTags>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sdr_regression: Option<SdrRegression>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HdrImport {
    pub profile: ColorSourceProfile,
    pub assumption: ColorSourceProfileAssumption,
    pub raw_white: ColorWhitePoint,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Insertion {
    pub white_bit_equal_working_1: bool,
    pub hlg_signal: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderedLight {
    pub max_cll_nits: f64,
    pub max_fall_nits: f64,
    pub max_frame_mean_luminance_nits: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaneTags {
    pub primaries: String,
    pub transfer: String,
    pub matrix: String,
    pub range: String,
    pub pix_fmt: String,
    pub profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SdrRegression {
    pub byte_equal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrAssertion {
    HdrImport,
    Insertion,
    ProgrammeLight,
    LaneTags,
    SdrRegression,
}

impl HdrAssertion {
    fn name(self) -> &'static str {
        match self {
            Self::HdrImport => "hdr_import",
            Self::Insertion => "insertion",
            Self::ProgrammeLight => "programme_light",
            Self::LaneTags => "lane_tags",
            Self::SdrRegression => "sdr_regression",
        }
    }

    fn check(self, hdr: &HdrEvalEvidence) -> Option<(bool, String)> {
        match self {
            Self::HdrImport => {
                let value = hdr.hdr_import.as_ref()?;
                Some((
                    value.profile == ColorSourceProfile::HlgRec2020
                        && value.assumption == ColorSourceProfileAssumption::D65
                        && value.raw_white == ColorWhitePoint::Unknown,
                    format!("expected hlg_rec2020/d65/unknown, observed {value:?}"),
                ))
            }
            Self::Insertion => {
                let value = hdr.insertion.as_ref()?;
                Some((
                    value.white_bit_equal_working_1
                        && (f64::from(value.hlg_signal) - 0.749_877_365).abs() <= 1e-5,
                    format!(
                        "expected exact working white and 0.749877365 ±0.00001, observed {value:?}"
                    ),
                ))
            }
            Self::ProgrammeLight => {
                let value = hdr.programme_light.as_ref()?;
                Some((
                    (value.max_cll_nits - 400.0).abs() <= 0.5
                        && (value.max_fall_nits - 203.0).abs() <= 0.5
                        && (value.max_frame_mean_luminance_nits - 67.8).abs() <= 0.5,
                    format!("expected 400/203/67.8 ±0.5 nit, observed {value:?}"),
                ))
            }
            Self::LaneTags => {
                let value = hdr.lane_tags.as_ref()?;
                Some((
                    value.primaries == "bt2020"
                        && value.transfer == "arib-std-b67"
                        && value.matrix == "bt2020nc"
                        && value.range == "tv"
                        && value.pix_fmt == "yuv420p10le"
                        && value.profile == "High 10",
                    format!(
                        "expected bt2020/arib-std-b67/bt2020nc/tv/yuv420p10le/High 10, observed {value:?}"
                    ),
                ))
            }
            Self::SdrRegression => {
                let value = hdr.sdr_regression.as_ref()?;
                Some((
                    value.byte_equal,
                    format!(
                        "SDR monitor bytes equal authored RGBA: {}",
                        value.byte_equal
                    ),
                ))
            }
        }
    }

    pub(super) fn score(self, evidence: Option<&ColorEvalEvidence>) -> ColorAssertionOutcome {
        let name = self.name();
        let quantity = ColorEvidenceQuantity::Hdr(self);
        if let Some(failed) = color_unmeasurable(name, evidence, quantity, 0, 1, "boolean") {
            return failed;
        }
        let (passed, detail) = evidence
            .and_then(|color| self.check(color.hdr.as_ref()?))
            .unwrap_or_else(|| {
                (
                    false,
                    color_not_measured(name, "boolean", evidence, quantity),
                )
            });
        color_outcome(name, passed, detail, i64::from(passed), 1, "boolean")
    }
}

pub(super) fn measure(
    request: &HdrEvalRequest,
    analysis: &dyn Analysis,
    document: &Arc<Document>,
    exporter: Option<&dyn Export>,
    scratch: &std::path::Path,
    color: &mut ColorEvalEvidence,
) -> HdrEvalEvidence {
    let (light, tags) = match delivery::measure(request, document, exporter, scratch) {
        Ok(output) => (output.light, output.tags),
        Err(error) => (Err(error.clone()), Err(error)),
    };
    HdrEvalEvidence {
        hdr_import: record(
            color,
            HdrAssertion::HdrImport,
            proofs::import(request, analysis, document),
        ),
        insertion: record(
            color,
            HdrAssertion::Insertion,
            proofs::insertion(request, analysis, document),
        ),
        programme_light: record(color, HdrAssertion::ProgrammeLight, light),
        lane_tags: record(color, HdrAssertion::LaneTags, tags),
        sdr_regression: record(color, HdrAssertion::SdrRegression, proofs::sdr(analysis)),
    }
}

fn record<T>(
    color: &mut ColorEvalEvidence,
    quantity: HdrAssertion,
    result: Result<T, String>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(message) => {
            color.record(ColorEvidenceQuantity::Hdr(quantity), message);
            None
        }
    }
}

#[cfg(test)]
mod tests;
