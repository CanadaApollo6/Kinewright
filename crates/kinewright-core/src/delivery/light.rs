use std::{io::Write, ops::Range};

use crate::{
    ColorFailureKind, DeliveryLane, Document, ExportSettings, FrameRounding, MediaError, PixelRoi,
    Rational, TimeCode, map_frames_with_rounding,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Display light after tone and gamut fitting, before signal encoding.
/// The full raster excludes stride padding. Decoded-file and ROI estimates
/// are separate measurements and cannot populate this report.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgrammeLight {
    pub max_cll_nits: f64,
    pub max_fall_nits: f64,
    pub max_frame_mean_luminance_nits: f64,
    pub frames_measured: u64,
    pub active_area: PixelRoi,
    pub transform_id: String,
    pub complete: bool,
    pub binding: ProgrammeLightBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgrammeLightBinding {
    pub lane: DeliveryLane,
    pub range: Range<TimeCode>,
    pub fps: Rational,
    pub frames_expected: u64,
    pub content_sha256: [u8; 32],
}

// Bitwise equality remains reflexive even for non-finite in-memory input.
impl PartialEq for ProgrammeLight {
    fn eq(&self, other: &Self) -> bool {
        self.max_cll_nits.to_bits() == other.max_cll_nits.to_bits()
            && self.max_fall_nits.to_bits() == other.max_fall_nits.to_bits()
            && self.max_frame_mean_luminance_nits.to_bits()
                == other.max_frame_mean_luminance_nits.to_bits()
            && self.frames_measured == other.frames_measured
            && self.active_area == other.active_area
            && self.transform_id == other.transform_id
            && self.complete == other.complete
            && self.binding == other.binding
    }
}

impl Eq for ProgrammeLight {}

fn invalid(observed: impl Into<String>) -> MediaError {
    MediaError::ColorContextInvalid {
        field: "programme_light",
        observed: observed.into(),
        allowed: "every active pixel of every rendered delivery frame in display nits",
        reason: ColorFailureKind::Unavailable,
        location: None,
    }
}

// Stream the document into the digest, including source fingerprints and LUT
// identities, without retaining a second copy of large project data.
struct Digest(kinewright_hash::Sha256);
impl Write for Digest {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl ProgrammeLight {
    /// Start a rendered full-raster measurement. Owned inputs also bind their
    /// certified byte and stream identities through `pinned_sources`.
    ///
    /// # Errors
    /// Refuses legacy SDR, invalid intervals and unresolved delivery settings.
    pub fn for_export(
        document: &Document,
        settings: &ExportSettings,
        range: Range<TimeCode>,
        pinned_sources: Option<[u8; 32]>,
    ) -> Result<Self, MediaError> {
        let lane = settings
            .managed_lane(document)?
            .ok_or_else(|| invalid("legacy SDR"))?;
        let management = &document.color_context.management;
        let target = management
            .resolve_output(lane)
            .map_err(super::output_error)?;
        if range.start < TimeCode::ZERO || range.is_empty() || range.end > document.duration {
            return Err(invalid(format!("{range:?}")));
        }
        let frames = map_frames_with_rounding(
            TimeCode(range.end.0 - range.start.0),
            document.fps,
            settings.fps,
            FrameRounding::Ceil,
        )
        .map_err(|error| invalid(error.to_string()))?;
        let (width, height) = settings.resolution;
        if width == 0 || height == 0 {
            return Err(invalid("empty raster"));
        }
        let active_area = PixelRoi {
            x: 0,
            y: 0,
            width,
            height,
        };
        let transform_id =
            serde_json::to_string(&("rendered_display_v1", management.working_reference, target))
                .map_err(|error| invalid(error.to_string()))?;
        let mut digest = Digest(kinewright_hash::Sha256::new());
        serde_json::to_writer(
            &mut digest,
            &(
                document,
                settings,
                pinned_sources,
                &range,
                active_area,
                &transform_id,
            ),
        )
        .map_err(|error| invalid(error.to_string()))?;
        Ok(Self {
            max_cll_nits: 0.0,
            max_fall_nits: 0.0,
            max_frame_mean_luminance_nits: 0.0,
            frames_measured: 0,
            active_area,
            transform_id,
            complete: false,
            binding: ProgrammeLightBinding {
                lane,
                range,
                fps: settings.fps,
                frames_expected: frames.0.unsigned_abs(),
                content_sha256: digest.0.finalize(),
            },
        })
    }

    /// Record per-frame maximum RGB, mean of maximum RGB and mean luminance.
    ///
    /// # Errors
    /// Refuses partial rasters, excess frames and invalid light values.
    pub fn record_frame(
        &mut self,
        pixels: u64,
        max_rgb: f64,
        mean_max_rgb: f64,
        mean_luminance: f64,
    ) -> Result<(), MediaError> {
        if pixels != u64::from(self.active_area.width) * u64::from(self.active_area.height)
            || self.frames_measured >= self.binding.frames_expected
            || ![max_rgb, mean_max_rgb, mean_luminance]
                .iter()
                .all(|v| v.is_finite() && *v >= 0.0)
        {
            return Err(invalid(format!(
                "{pixels} pixels, {max_rgb}/{mean_max_rgb}/{mean_luminance} nits"
            )));
        }
        self.max_cll_nits = self.max_cll_nits.max(max_rgb);
        self.max_fall_nits = self.max_fall_nits.max(mean_max_rgb);
        self.max_frame_mean_luminance_nits = self.max_frame_mean_luminance_nits.max(mean_luminance);
        self.frames_measured += 1;
        self.complete = self.frames_measured == self.binding.frames_expected;
        Ok(())
    }

    /// Can a full-programme query use this result for the current job?
    #[must_use]
    pub fn is_complete_for(
        &self,
        document: &Document,
        settings: &ExportSettings,
        pinned_sources: Option<[u8; 32]>,
    ) -> bool {
        self.complete
            && self.frames_measured == self.binding.frames_expected
            && [
                self.max_cll_nits,
                self.max_fall_nits,
                self.max_frame_mean_luminance_nits,
            ]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0)
            && (pinned_sources.is_some()
                || settings
                    .delivery_visual_assets(document, TimeCode::ZERO..document.duration)
                    .is_ok_and(|ids| {
                        ids.into_iter().all(|id| {
                            document
                                .asset(id)
                                .is_some_and(|asset| asset.source_fingerprint.is_verified())
                        })
                    }))
            && Self::for_export(
                document,
                settings,
                TimeCode::ZERO..document.duration,
                pinned_sources,
            )
            .is_ok_and(|current| {
                current.binding == self.binding
                    && current.active_area == self.active_area
                    && current.transform_id == self.transform_id
            })
    }
}
