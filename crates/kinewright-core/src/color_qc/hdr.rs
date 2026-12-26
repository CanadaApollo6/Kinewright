//! CC8 §9 QC for a full, post-composite HDR working proof.

mod input;
mod render;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    BT709_KB, BT709_KR, ColorGamutReport, ColorQcRegion, DeliveryEncodeDepth, MatteRegionScope,
    NormalizedRoi, PlaneAccumulator, WorkingProof, YCBCR_CHROMA_LEGAL_HIGH, YCBCR_CHROMA_OFFSET,
    YCBCR_CHROMA_SPAN, YCBCR_LUMA_LEGAL_HIGH, YCBCR_LUMA_OFFSET, YCBCR_LUMA_SPAN, YCbCrLegalReport,
    YCbCrLegalSource, basis_points, bt709_limited_ycbcr, millionths, ycbcr_scale,
};
use crate::{ColorContext, ColorMatrix, DeliveryLane, OutputTarget, WorkingReference};

const REC2020: [f64; 3] = [0.2627, 0.6780, 0.0593];

/// Predict BT.2020 non-constant luminance limited-range codes from signal RGB.
/// As in [`super::bt709_limited_ycbcr`], the codes are unrounded and unclamped.
#[must_use]
pub fn bt2020_ncl_limited_ycbcr(encoded_rgb: [f64; 3], depth: DeliveryEncodeDepth) -> [f64; 3] {
    let [r, g, b] = encoded_rgb;
    let [kr, _, kb] = REC2020;
    let y = luma(encoded_rgb, REC2020);
    // Expand (B' - Y') and (R' - Y') around green. This keeps cyan and
    // yellow exactly on the legal floor under strict excursion comparisons.
    let cb = 0.5 * ((b - g) - kr / (1.0 - kb) * (r - g));
    let cr = 0.5 * ((r - g) - kb / (1.0 - kr) * (b - g));
    let scale = ycbcr_scale(depth.bits());
    [
        scale * (f64::from(YCBCR_LUMA_OFFSET) + f64::from(YCBCR_LUMA_SPAN) * y),
        scale * (f64::from(YCBCR_CHROMA_OFFSET) + f64::from(YCBCR_CHROMA_SPAN) * cb),
        scale * (f64::from(YCBCR_CHROMA_OFFSET) + f64::from(YCBCR_CHROMA_SPAN) * cr),
    ]
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub lane: DeliveryLane,
    pub delivery_bit_depth: DeliveryEncodeDepth,
    pub project_frame: i64,
    pub roi: Option<NormalizedRoi>,
    pub matte_region: Option<&'a MatteRegionScope>,
}

impl Request<'_> {
    #[must_use]
    pub const fn new(
        lane: DeliveryLane,
        delivery_bit_depth: DeliveryEncodeDepth,
        project_frame: i64,
    ) -> Self {
        Self {
            lane,
            delivery_bit_depth,
            project_frame,
            roi: None,
            matte_region: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Error {
    #[error("Invalid HDR QC request field {field}")]
    InvalidRequest { field: &'static str },
    #[error("Invalid HDR QC proof field {field}")]
    InvalidProof { field: &'static str },
    #[error("Non-finite HDR QC sample")]
    NonFinite,
    #[error("No pixels in the HDR QC region")]
    EmptyPopulation,
}

impl Error {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest { .. } => "color_qc_invalid_request",
            Self::InvalidProof { .. } => "color_qc_invalid_proof",
            Self::NonFinite => "color_qc_non_finite_sample",
            Self::EmptyPopulation => "color_qc_region_empty",
        }
    }

    #[must_use]
    pub const fn field(self) -> &'static str {
        match self {
            Self::InvalidRequest { field } | Self::InvalidProof { field } => field,
            Self::NonFinite => "pixels",
            Self::EmptyPopulation => "region",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LightStage {
    RenderedDisplayBeforeSignalEncoding,
}

/// One selected population in one rendered frame, after tone and gamut
/// fitting and before signal encoding. Only export can certify a programme.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LightEstimate {
    pub stage: LightStage,
    pub pixel_count: u64,
    pub max_rgb_nits: f64,
    pub mean_max_rgb_nits: f64,
    pub mean_luminance_nits: f64,
}

/// Both gamut reports and the signal prediction use the same population
/// as the light estimate. Counts of tone and gamut changes can overlap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub stage: String,
    pub full_resolution: bool,
    pub raster: (u32, u32),
    pub project_frame: i64,
    pub working_reference: WorkingReference,
    pub target: OutputTarget,
    pub region: ColorQcRegion,
    /// Working-scene RGB relative to diffuse white.
    pub working_gamut: ColorGamutReport,
    /// Destination RGB relative to target peak, after tone mapping and before gamut fitting.
    pub output_gamut: ColorGamutReport,
    pub matrix: ColorMatrix,
    /// Predicted from the fitted signal before quantization, subsampling, or codec processing.
    pub predicted_ycbcr: YCbCrLegalReport,
    pub eetf_clipped_pixels: u64,
    pub gamut_compressed_pixels: u64,
    pub y_clamped_pixels: u64,
    pub light_estimate: LightEstimate,
    pub skin_withheld_reason: String,
}

#[derive(Default)]
struct Gamut {
    outside: u64,
    below_black: u64,
    minimum: f64,
    desaturation: f64,
}

fn luma([r, g, b]: [f64; 3], [kr, kg, kb]: [f64; 3]) -> f64 {
    kr * r + kg * g + kb * b
}

impl Gamut {
    fn observe(&mut self, rgb: [f64; 3], weights: [f64; 3]) {
        let minimum = rgb[0].min(rgb[1]).min(rgb[2]);
        if minimum >= 0. {
            return;
        }
        self.minimum = self.minimum.min(minimum);
        self.outside += 1;
        let y = luma(rgb, weights);
        if y < 0. {
            self.below_black += 1;
        } else {
            self.desaturation = self.desaturation.max(-minimum / (y - minimum));
        }
    }

    fn report(self, count: u64, definition: &str) -> ColorGamutReport {
        ColorGamutReport {
            out_of_gamut_pixel_count: self.outside,
            out_of_gamut_basis_points: basis_points(self.outside, count),
            minimum_linear_millionths: millionths(self.minimum),
            maximum_desaturation_millionths: millionths(self.desaturation),
            below_black_pixel_count: self.below_black,
            definition: definition.to_owned(),
        }
    }
}

fn prediction_planes(bits: u8) -> [PlaneAccumulator; 3] {
    let scale = ycbcr_scale(bits);
    [
        YCBCR_LUMA_LEGAL_HIGH,
        YCBCR_CHROMA_LEGAL_HIGH,
        YCBCR_CHROMA_LEGAL_HIGH,
    ]
    .map(|high| {
        PlaneAccumulator::new(
            f64::from(YCBCR_LUMA_OFFSET) * scale,
            f64::from(high) * scale,
        )
    })
}

const WORKING_GAMUT: &str =
    "A negative working channel lies outside the Rec.2020 triangle. Linear 1 is reference white.";
const HLG_GAMUT: &str = "A negative channel after tone mapping and before gamut fitting lies outside the Rec.2020 triangle. Linear 1 is target peak.";
const SDR_GAMUT: &str = "A negative channel after tone mapping and before gamut fitting lies outside the Rec.709 triangle. Linear 1 is target peak.";

#[derive(Default)]
struct Light {
    maximum: f64,
    sum_max: f64,
    sum_y: f64,
}

impl Light {
    fn observe(&mut self, fitted: [f32; 3], weights: [f64; 3]) {
        let rgb = fitted.map(f64::from);
        let max = rgb[0].max(rgb[1]).max(rgb[2]);
        self.maximum = self.maximum.max(max);
        self.sum_max += max;
        self.sum_y += luma(rgb, weights);
    }

    fn estimate(self, pixel_count: u64) -> LightEstimate {
        #[allow(
            clippy::cast_precision_loss,
            reason = "Only the means use a floating-point denominator"
        )]
        let denominator = pixel_count as f64;
        LightEstimate {
            stage: LightStage::RenderedDisplayBeforeSignalEncoding,
            pixel_count,
            max_rgb_nits: self.maximum,
            mean_max_rgb_nits: self.sum_max / denominator,
            mean_luminance_nits: self.sum_y / denominator,
        }
    }
}

/// Measure one full HDR working proof for a managed delivery lane.
///
/// The caller binds the proof and optional matte to the same document and
/// frame. Positive matte coverage intersects the ROI. Delivery reads RGB
/// over black, so alpha is recorded but never used as a weight or mask.
///
/// # Errors
/// Refuses incompatible references, lanes, depths, invalid proofs, non-finite
/// samples and empty selections.
pub fn measure(
    proof: &WorkingProof,
    context: &ColorContext,
    request: &Request<'_>,
) -> Result<Report, Error> {
    let transform = render::Transform::new(context, request)?;
    let mut region = input::region(proof, request)?;
    let hlg = request.lane == DeliveryLane::YoutubeHlg;
    let (weights, matrix, definition) = if hlg {
        (REC2020, ColorMatrix::Bt2020Ncl, HLG_GAMUT)
    } else {
        ([BT709_KR, 0.7152, BT709_KB], ColorMatrix::Bt709, SDR_GAMUT)
    };
    let mut working = Gamut::default();
    let mut output = Gamut::default();
    let bits = request.delivery_bit_depth.bits();
    let mut planes = prediction_planes(bits);
    let mut light = Light::default();
    let mut eetf_clipped_pixels = 0;
    let mut gamut_compressed_pixels = 0;
    let mut y_clamped_pixels = 0;

    let image = &proof.image;
    let pixels = image.pixels.as_chunks::<4>().0;
    let coverage = request
        .matte_region
        .map(|scope| scope.coverage.pixels.as_chunks::<4>().0);
    let roi = region.pixel_roi;
    for y in roi.y..roi.bottom() {
        for x in roi.x..roi.right() {
            let index = y as usize * image.width as usize + x as usize;
            if coverage.is_some_and(|mask| mask[index][0] == 0) {
                continue;
            }
            let [r, g, b, a] = pixels[index];
            region.region_pixel_count += 1;
            region.visible_pixel_count += u64::from(a > 0.);
            let pixel = transform.pixel([r, g, b]).map_err(|_| Error::NonFinite)?;
            working.observe([r, g, b].map(f64::from), REC2020);
            output.observe(
                pixel
                    .destination
                    .map(|v| f64::from(v) / f64::from(transform.target_peak)),
                weights,
            );
            eetf_clipped_pixels += u64::from(pixel.clipped);
            gamut_compressed_pixels += u64::from(pixel.fit.compressed);
            y_clamped_pixels += u64::from(pixel.fit.y_clamped);

            light.observe(pixel.fit.value, weights);
            let signal = pixel.signal.map(f64::from);
            let codes = if hlg {
                bt2020_ncl_limited_ycbcr(signal, request.delivery_bit_depth)
            } else {
                bt709_limited_ycbcr(signal, bits)
            };
            for (plane, code) in planes.iter_mut().zip(codes) {
                plane.add(code);
            }
        }
    }
    let count = region.region_pixel_count;
    if count == 0 {
        return Err(Error::EmptyPopulation);
    }
    region.transparent_pixel_count = count - region.visible_pixel_count;
    let [luma, cb, cr] = planes.map(|plane| plane.report(count));
    Ok(Report {
        stage: proof.metadata.stage.clone(),
        full_resolution: true,
        raster: (image.width, image.height),
        project_frame: request.project_frame,
        working_reference: context.management.working_reference,
        target: transform.target,
        region,
        working_gamut: working.report(count, WORKING_GAMUT),
        output_gamut: output.report(count, definition),
        matrix,
        predicted_ycbcr: YCbCrLegalReport {
            bit_depth: bits,
            luma,
            cb,
            cr,
            source: YCbCrLegalSource::Predicted,
        },
        eetf_clipped_pixels,
        gamut_compressed_pixels,
        y_clamped_pixels,
        light_estimate: light.estimate(count),
        skin_withheld_reason: "skin_sdr_only".to_owned(),
    })
}
