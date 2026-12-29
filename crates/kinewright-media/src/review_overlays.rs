//! Pure decoded-region verification of captions, titles and pinned cards against frozen review
//! expectations using the export compositor's own with/without-overlay references (Ruling L14).
//!
//! Reads only the verified artifact stream, frozen expectations, and frozen `PlaybackInputs`
//! (never ambient filesystem paths or the working edit). Renders and compares one frame at a
//! time with O(1) memory independent of overlay count.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    ops::Range,
    path::Path,
    sync::Arc,
};

use ffmpeg_next as ffmpeg;
use kinewright_core::{
    Clip, ClipContent, ClipId, ColorMatrix, ColorRange, DeliveryLane, Document, ExactMicros,
    ExportCancellation, FrameRounding, MediaError, Rational, TimeCode, TitlePixelBounds, TrackKind,
    map_frames_with_rounding,
    output_review::{
        OverlayKind, OverlayPixels, OverlayText, OverlayUnknown, ReviewExpectations, ReviewOverlay,
        ReviewRowResult, ReviewedRange,
    },
};
use serde::{Deserialize, Serialize};

use crate::{
    carrier::uncarried,
    compositor::{GpuContext, LayerParams, params_for_at},
    decode::{backend, color_description_from_decoder, managed_filter_graph},
    locator::DenyLocatorOpens,
    owned_io::PlaybackInputs,
    render::{DecodeStrategy, FrameRenderer, FrameTarget, RenderScale},
    review_output::ReviewOutputTiming,
    review_stills::{TRACK_MATTE_REASON, clips_with_mattes},
    timeline::{title_alpha, transition_render_params},
};

mod moves;
mod probe_frames;
mod ranges;
mod shots;
mod signal;

use moves::Shown;
use probe_frames::most_visible;

/// Cap on findings retained in one [`OverlayVerificationReport`].
pub const MAX_OVERLAY_FINDINGS: usize = 64;
/// Maximum output frame index scanned during overlay verification.
pub const MAX_OVERLAY_FRAME_SCAN: u64 = 1_000_000;
/// Bounded decode window: one decoded video frame resident at a time.
pub const OVERLAY_DECODE_WINDOW_FRAMES: usize = 1;

const TILE_SIZE: usize = 8;
const TILE_STEP: usize = 4;
const BOX_PAD_PX: i32 = 2;
/// Physical upper bound on compression-noise adaptation so a whole-frame occluder or corrupted
/// decode (for example `global_noise_rms > 100`) can never inflate ceilings or measurability
/// floors to disguise a real failure as codec noise.
const MAX_ADAPTIVE_GLOBAL_NOISE_RMS: f32 = 16.0;
const MAX_ADAPTIVE_TILE_NOISE_P99: f32 = 30.0;

/// Fixed, validated configuration governing L14 with/without-overlay verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayVerificationConfig {
    /// Minimum YCbCr distance (0..=255 scale) between compositor references for a pixel
    /// to join active support. HLG uses BT.2020 NCL and SDR uses BT.709.
    pub min_pixel_signal: f32,
    /// Minimum number of active support pixels on a frame for that frame to be measurable.
    pub min_support_pixels: usize,
    /// Fixed floor on RMS reference separation (`d(with, without)`) over active support pixels.
    /// Combined with `noise_measurability_multiplier * frame_global_noise_rms`; frames below
    /// that floor are `NotMeasurable`, never silent passes.
    pub min_reference_separation: f32,
    /// Multiple of the frame's measured outside-overlay global noise RMS added to the
    /// measurability separation floor so overlays buried in delivery codec noise are
    /// classified `NotMeasurable` rather than false-failing or false-passing.
    pub noise_measurability_multiplier: f32,
    /// Maximum allowed `with_rms / without_rms` ratio on measurable frames (the decoded output
    /// must match the with-overlay reference clearly better than the without-overlay reference).
    pub max_with_to_without_ratio: f32,
    /// Minimum absolute advantage `without_rms - with_rms` on measurable frames.
    pub min_advantage_margin: f32,
    /// Fixed floor on the global RMS ceiling for `d(decoded, with_overlay)` over active support
    /// pixels (scaled by `global_noise_ceiling_multiplier * frame_global_noise_rms`).
    pub max_codec_error_rms: f32,
    /// Multiple of the frame's measured outside-overlay global noise RMS added to the global
    /// in-range codec ceiling and the outside-cue absence ceiling.
    pub global_noise_ceiling_multiplier: f32,
    /// Relative RMS ceiling (`ref_rms * max_relative_error`) on `d(decoded, with_overlay)`.
    pub max_relative_error: f32,
    /// Fixed floor on the localized `8x8` overlapping tile RMS ceiling inside the overlay bounds
    /// (scaled by `tile_noise_ceiling_multiplier * frame_tile_noise_p99`).
    pub max_tile_error_rms: f32,
    /// Multiple of the frame's measured outside-overlay 99th-percentile `8x8` tile noise RMS
    /// added to the localized `8x8` tile ceiling.
    pub tile_noise_ceiling_multiplier: f32,
    /// Minimum fraction of an element's expected visible frames that must be measurable for the
    /// element to pass (in addition to at least one measurable frame per animated extreme).
    pub min_measurable_frame_ratio: f32,
    /// Fixed floor on allowed RMS departure from `without_overlay` on outside-cue timing probes
    /// (`cue_start - 1` and `cue_end`), scaled by `global_noise_ceiling_multiplier *
    /// frame_global_noise_rms`.
    pub timing_max_without_rms: f32,
    /// Maximum number of findings recorded in the report (must be in `1..=MAX_OVERLAY_FINDINGS`).
    pub max_findings: usize,
}

impl Default for OverlayVerificationConfig {
    fn default() -> Self {
        Self {
            min_pixel_signal: 6.0,
            min_support_pixels: 16,
            min_reference_separation: 12.0,
            noise_measurability_multiplier: 2.2,
            max_with_to_without_ratio: 0.45,
            min_advantage_margin: 6.0,
            max_codec_error_rms: 20.0,
            global_noise_ceiling_multiplier: 1.5,
            max_relative_error: 0.30,
            max_tile_error_rms: 22.0,
            tile_noise_ceiling_multiplier: 2.0,
            min_measurable_frame_ratio: 0.50,
            timing_max_without_rms: 10.0,
            max_findings: MAX_OVERLAY_FINDINGS,
        }
    }
}

impl OverlayVerificationConfig {
    /// Validate that every threshold is finite and within its permitted domain.
    ///
    /// # Errors
    /// Returns [`MediaError::Backend`] when any threshold is `NaN`, infinite, or out of range.
    pub fn validate(&self) -> Result<(), MediaError> {
        let check_range = |name: &str, v: f32, lo: f32, hi: f32| -> Result<(), MediaError> {
            if !v.is_finite() || v < lo || v > hi {
                return Err(MediaError::Backend(format!(
                    "invalid overlay verification config: {name}={v} must be finite in {lo}..={hi}"
                )));
            }
            Ok(())
        };
        check_range("min_pixel_signal", self.min_pixel_signal, 1.0, 64.0)?;
        check_range(
            "min_reference_separation",
            self.min_reference_separation,
            2.0,
            128.0,
        )?;
        check_range(
            "noise_measurability_multiplier",
            self.noise_measurability_multiplier,
            0.5,
            8.0,
        )?;
        if self.min_reference_separation < self.min_pixel_signal {
            return Err(MediaError::Backend(
                "invalid overlay verification config: min_reference_separation must be >= min_pixel_signal"
                    .into(),
            ));
        }
        check_range(
            "max_with_to_without_ratio",
            self.max_with_to_without_ratio,
            0.05,
            0.90,
        )?;
        check_range("min_advantage_margin", self.min_advantage_margin, 1.0, 64.0)?;
        check_range("max_codec_error_rms", self.max_codec_error_rms, 2.0, 64.0)?;
        check_range(
            "global_noise_ceiling_multiplier",
            self.global_noise_ceiling_multiplier,
            0.5,
            8.0,
        )?;
        check_range("max_relative_error", self.max_relative_error, 0.05, 0.75)?;
        check_range("max_tile_error_rms", self.max_tile_error_rms, 4.0, 80.0)?;
        check_range(
            "tile_noise_ceiling_multiplier",
            self.tile_noise_ceiling_multiplier,
            0.5,
            8.0,
        )?;
        check_range(
            "min_measurable_frame_ratio",
            self.min_measurable_frame_ratio,
            0.05,
            1.0,
        )?;
        check_range(
            "timing_max_without_rms",
            self.timing_max_without_rms,
            2.0,
            64.0,
        )?;
        if self.min_support_pixels == 0 || self.min_support_pixels > 10_000 {
            return Err(MediaError::Backend(format!(
                "invalid overlay verification config: min_support_pixels={} must be in 1..=10000",
                self.min_support_pixels
            )));
        }
        if self.max_findings == 0 || self.max_findings > MAX_OVERLAY_FINDINGS {
            return Err(MediaError::Backend(format!(
                "invalid overlay verification config: max_findings={} must be in 1..={MAX_OVERLAY_FINDINGS}",
                self.max_findings
            )));
        }
        Ok(())
    }

    /// Stable canonical SHA-256 digest of this overlay verification configuration, ready to be
    /// combined with other review-check digests into one `ReviewCheckBinding`.
    #[must_use]
    pub fn sha256(&self) -> [u8; 32] {
        let mut hasher = kinewright_hash::Sha256::new();
        hasher.update(b"kinewright-overlay-verification-config-v3\0");
        for value in [
            self.min_pixel_signal,
            self.min_reference_separation,
            self.noise_measurability_multiplier,
            self.max_with_to_without_ratio,
            self.min_advantage_margin,
            self.max_codec_error_rms,
            self.global_noise_ceiling_multiplier,
            self.max_relative_error,
            self.max_tile_error_rms,
            self.tile_noise_ceiling_multiplier,
            self.min_measurable_frame_ratio,
            self.timing_max_without_rms,
        ] {
            let normalized = if value == 0.0 { 0.0_f32 } else { value };
            hasher.update(&normalized.to_bits().to_le_bytes());
        }
        hasher.update(&(u64::try_from(self.min_support_pixels).unwrap_or(u64::MAX)).to_le_bytes());
        hasher.update(&(u64::try_from(self.max_findings).unwrap_or(u64::MAX)).to_le_bytes());
        hasher.finalize()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayElementStatus {
    Passed,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayElementSummary {
    pub element: ClipId,
    /// The clips that show the element, when it is inside a composite shot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub through: Vec<ClipId>,
    /// Output frames from the first it is expected on to past the last.
    #[serde(default, skip_serializing_if = "Range::is_empty")]
    pub frames: Range<u64>,
    /// Output frames from the first problem to past the last.
    #[serde(default, skip_serializing_if = "Range::is_empty")]
    pub problem_frames: Range<u64>,
    pub kind: OverlayKind,
    pub status: OverlayElementStatus,
    pub expected_frames: u64,
    pub measurable_frames: u64,
    pub unmeasurable_frames: u64,
    /// Number of frames actually measured (equals `measurable_frames`; unmeasurable frames are
    /// never counted as checked).
    pub checked_frames: u64,
    pub animated_extreme_frames: u64,
    pub measured_extreme_frames: u64,
    pub expected_boundary_probes: u64,
    pub boundary_checked_frames: u64,
    pub boundary_unmeasured_frames: u64,
    pub failed_frames: u64,
    pub worst_with_rms: f32,
    pub min_without_rms: f32,
    pub worst_tile_rms: f32,
    pub worst_boundary_without_rms: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverlayFindingKind {
    UnresolvedExpectation {
        reason: String,
    },
    StreamUnreadable {
        reason: String,
    },
    RasterMismatch {
        expected: (u32, u32),
        observed: (u32, u32),
    },
    TimingMismatch {
        expected_pts: i64,
        observed_pts: i64,
    },
    MissingFrame {
        expected_frames: u64,
        observed_frames: u64,
    },
    UnmeasurableOverlay {
        expected_frames: u64,
        measurable_frames: u64,
        expected_extremes: u64,
        measured_extremes: u64,
    },
    UnmeasurableBoundaryProbe {
        reason: String,
    },
    CompositorReferenceMismatch {
        with_rms_tenths: u16,
        without_rms_tenths: u16,
        ref_rms_tenths: u16,
        worst_tile_rms_tenths: u16,
    },
    UnexpectedOverlayOutsideCue {
        without_rms_tenths: u16,
        with_injected_rms_tenths: u16,
        ref_rms_tenths: u16,
    },
    OutsideCueReferenceMismatch {
        without_rms_tenths: u16,
        with_injected_rms_tenths: u16,
        ref_rms_tenths: u16,
    },
    /// The reviewed version itself draws another layer over the graphic.
    HiddenUnderLayer {
        /// The clips from the main timeline to the layer on top.
        by: Vec<ClipId>,
        hidden_frames: u64,
        expected_frames: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayFinding {
    pub element: Option<ClipId>,
    /// The clips that show the element, when it is inside a composite shot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub through: Vec<ClipId>,
    pub overlay_kind: Option<OverlayKind>,
    pub frame_index: Option<u64>,
    pub pts: Option<i64>,
    pub detail: OverlayFindingKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayVerificationReport {
    pub row_result: ReviewRowResult,
    pub checked_overlays: usize,
    pub checked_frames: u64,
    pub unmeasurable_frames: u64,
    pub animated_extreme_frames: u64,
    pub boundary_checked_frames: u64,
    pub boundary_unmeasured_frames: u64,
    pub max_frame_global_noise_rms: f32,
    pub max_frame_tile_noise_p99: f32,
    pub total_findings: usize,
    pub findings_truncated: bool,
    pub findings: Vec<OverlayFinding>,
    pub overlays: Vec<OverlayElementSummary>,
    /// Every graphic expected in the export, when it is on screen and what
    /// this check says about it, in words for a person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<ReviewedRange>,
}

impl OverlayVerificationReport {
    fn new(max_findings: usize) -> (Self, usize) {
        let cap = max_findings.clamp(1, MAX_OVERLAY_FINDINGS);
        (
            Self {
                row_result: ReviewRowResult::Unknown,
                checked_overlays: 0,
                checked_frames: 0,
                unmeasurable_frames: 0,
                animated_extreme_frames: 0,
                boundary_checked_frames: 0,
                boundary_unmeasured_frames: 0,
                max_frame_global_noise_rms: 0.0,
                max_frame_tile_noise_p99: 0.0,
                total_findings: 0,
                findings_truncated: false,
                findings: Vec::new(),
                overlays: Vec::new(),
                ranges: Vec::new(),
            },
            cap,
        )
    }

    fn push_finding(&mut self, cap: usize, finding: OverlayFinding) {
        self.total_findings = self.total_findings.saturating_add(1);
        if self.findings.len() < cap {
            self.findings.push(finding);
        } else {
            self.findings_truncated = true;
        }
    }
}

/// Verified readable/seekable byte stream used to load frozen pinned overlay cards without
/// widening file-system access.
pub trait ReviewReadSeek: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> ReviewReadSeek for T {}

/// Shared decoded card pixel buffer (stored behind `Arc` to prevent per-instance cloning).
pub(crate) type DecodedCardCache = BTreeMap<([u8; 32], u64), (u32, u32, Arc<Vec<u8>>)>;

/// Verify every expected caption, title, and pinned card on every frame of its visible range
/// (plus outside-cue timing boundaries) by rendering the frozen document through the export's
/// own compositor with and without each overlay (Ruling L14).
///
/// # Errors
/// Returns [`MediaError::Cancelled`] when `cancellation` fires or [`MediaError::Backend`] when
/// `config` fails validation. Stream, timing, or expectation gaps that prevent deciding are
/// reported in the returned report as [`ReviewRowResult::Unknown`] (never [`ReviewRowResult::Pass`]).
pub fn verify_review_overlays(
    artifact_file: File,
    artifact_timing: &ReviewOutputTiming,
    expectations: &ReviewExpectations,
    inputs: &Arc<PlaybackInputs>,
    gpu: GpuContext,
    config: &OverlayVerificationConfig,
    cancellation: &ExportCancellation,
) -> Result<OverlayVerificationReport, MediaError> {
    let mut report = compare_overlays(
        artifact_file,
        artifact_timing,
        expectations,
        inputs,
        gpu,
        config,
        cancellation,
    )?;
    report.ranges = ranges::of(&report, expectations, inputs.document());
    Ok(report)
}

#[allow(clippy::too_many_lines)]
fn compare_overlays(
    artifact_file: File,
    artifact_timing: &ReviewOutputTiming,
    expectations: &ReviewExpectations,
    inputs: &Arc<PlaybackInputs>,
    gpu: GpuContext,
    config: &OverlayVerificationConfig,
    cancellation: &ExportCancellation,
) -> Result<OverlayVerificationReport, MediaError> {
    if cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    config.validate()?;
    let (mut report, finding_cap) = OverlayVerificationReport::new(config.max_findings);

    if expectations.raster.0 == 0
        || expectations.raster.1 == 0
        || !expectations.output_fps.is_valid()
        || !expectations.project_fps.is_valid()
        || expectations.output_frames.0 <= 0
    {
        report.push_finding(
            finding_cap,
            OverlayFinding {
                element: None,
                through: Vec::new(),
                overlay_kind: None,
                frame_index: None,
                pts: None,
                detail: OverlayFindingKind::UnresolvedExpectation {
                    reason: "invalid output raster, frame rate, or duration".into(),
                },
            },
        );
        return Ok(report);
    }

    let total_output_frames = u64::try_from(expectations.output_frames.0).unwrap_or(0);
    if total_output_frames > MAX_OVERLAY_FRAME_SCAN {
        report.push_finding(
            finding_cap,
            OverlayFinding {
                element: None,
                through: Vec::new(),
                overlay_kind: None,
                frame_index: None,
                pts: None,
                detail: OverlayFindingKind::UnresolvedExpectation {
                    reason: format!(
                        "output duration {total_output_frames} exceeds overlay scan cap {MAX_OVERLAY_FRAME_SCAN}"
                    ),
                },
            },
        );
        return Ok(report);
    }

    // Opus m6 / L12: unknown or non-positive frame step prevents verifying dropped/duplicated frames.
    if artifact_timing.video_pts_step.is_none_or(|step| step <= 0) {
        report.push_finding(
            finding_cap,
            OverlayFinding {
                element: None,
                through: Vec::new(),
                overlay_kind: None,
                frame_index: None,
                pts: None,
                detail: OverlayFindingKind::StreamUnreadable {
                    reason: "recorded video frame PTS step is unknown or non-positive".into(),
                },
            },
        );
        return Ok(report);
    }

    let frozen_document = inputs.document();
    let mut unresolved = false;
    for (label, inventory) in [
        ("captions", &expectations.overlays.captions),
        ("titles", &expectations.overlays.titles),
        ("cards", &expectations.overlays.cards),
    ] {
        if !inventory.is_determined() {
            unresolved = true;
            report.push_finding(
                finding_cap,
                OverlayFinding {
                    element: None,
                    through: Vec::new(),
                    overlay_kind: None,
                    frame_index: None,
                    pts: None,
                    detail: OverlayFindingKind::UnresolvedExpectation {
                        reason: format!("{label} inventory is undetermined"),
                    },
                },
            );
        }
    }

    let all_overlays: Vec<&ReviewOverlay> = expectations
        .overlays
        .captions
        .known()
        .chain(expectations.overlays.titles.known())
        .chain(expectations.overlays.cards.known())
        .collect();

    // Prepare lightweight per-overlay schedules ONLY (zero per-element raster buffers: Opus B1).
    let mut schedules: Vec<OverlaySchedule> = Vec::with_capacity(all_overlays.len());
    let mut any_unknown_element = false;
    let with_mattes = clips_with_mattes(frozen_document);
    for overlay in all_overlays {
        let path = overlay.clip_path();
        let schedule = if with_mattes.is_source(&path)
            || overlay
                .visible
                .iter()
                .any(|run| run.bounds == Err(OverlayUnknown::TrackMatte))
        {
            Err(Unscheduled::Because(TRACK_MATTE_REASON.to_owned()))
        } else {
            build_overlay_schedule(
                overlay,
                expectations,
                frozen_document,
                total_output_frames,
                config.min_support_pixels,
                cancellation,
            )
        };
        match schedule {
            Ok(schedule) => schedules.push(schedule),
            Err(Unscheduled::Cancelled) => return Err(MediaError::Cancelled),
            Err(Unscheduled::Because(reason)) => {
                // One graphic with a matte or in a shot that nobody can check
                // leaves the row unknown, and the others are still worth
                // checking.
                let only_this_one =
                    !overlay.through.is_empty() || with_mattes.contains(overlay.element);
                unresolved |= !only_this_one;
                any_unknown_element |= only_this_one;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: Some(overlay.element),
                        through: overlay.through.clone(),
                        overlay_kind: Some(overlay.kind),
                        frame_index: None,
                        pts: None,
                        detail: OverlayFindingKind::UnresolvedExpectation { reason },
                    },
                );
                report.overlays.push(OverlayElementSummary {
                    element: overlay.element,
                    through: overlay.through.clone(),
                    frames: shots::expected_frames(overlay, expectations, total_output_frames),
                    problem_frames: 0..0,
                    kind: overlay.kind,
                    status: OverlayElementStatus::Unknown,
                    expected_frames: 0,
                    measurable_frames: 0,
                    unmeasurable_frames: 0,
                    checked_frames: 0,
                    animated_extreme_frames: 0,
                    measured_extreme_frames: 0,
                    expected_boundary_probes: 0,
                    boundary_checked_frames: 0,
                    boundary_unmeasured_frames: 0,
                    failed_frames: 0,
                    worst_with_rms: 0.0,
                    min_without_rms: 0.0,
                    worst_tile_rms: 0.0,
                    worst_boundary_without_rms: 0.0,
                });
            }
        }
    }

    if unresolved {
        report.row_result = ReviewRowResult::Unknown;
        return Ok(report);
    }

    let _no_locators = DenyLocatorOpens::enter();
    let (mut decoder, signal) = match ReviewArtifactVideoDecoder::open(
        artifact_file,
        artifact_timing,
        expectations.raster,
        cancellation,
    )
    .and_then(|decoder| {
        let signal = signal::Signal::read(frozen_document, &decoder.decoder)?;
        Ok((decoder, signal))
    }) {
        Ok(pair) => pair,
        Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
        Err(error) => {
            report.push_finding(
                finding_cap,
                OverlayFinding {
                    element: None,
                    through: Vec::new(),
                    overlay_kind: None,
                    frame_index: None,
                    pts: None,
                    detail: OverlayFindingKind::StreamUnreadable {
                        reason: error.to_string(),
                    },
                },
            );
            return Ok(report);
        }
    };

    if artifact_timing.video_frames < total_output_frames {
        report.push_finding(
            finding_cap,
            OverlayFinding {
                element: None,
                through: Vec::new(),
                overlay_kind: None,
                frame_index: None,
                pts: None,
                detail: OverlayFindingKind::MissingFrame {
                    expected_frames: total_output_frames,
                    observed_frames: artifact_timing.video_frames,
                },
            },
        );
        report.row_result = ReviewRowResult::Failed;
        return Ok(report);
    }

    // Even when there are provably zero overlays on output, verify the first frame's raster and
    // full-stream frame count / PTS continuity so unreadable or dropped-frame encodes never pass.
    let mut active_by_frame: BTreeMap<u64, Vec<(usize, TitlePixelBounds)>> = BTreeMap::new();
    let mut boundary_by_frame: BTreeMap<u64, Vec<BoundaryProbe>> = BTreeMap::new();
    for (idx, schedule) in schedules.iter().enumerate() {
        for run in &schedule.runs {
            for frame in run.frames.clone() {
                active_by_frame
                    .entry(frame)
                    .or_default()
                    .push((idx, run.bounds));
            }
        }
        for probe in &schedule.boundary_probes {
            boundary_by_frame
                .entry(probe.outside_frame)
                .or_default()
                .push(BoundaryProbe {
                    schedule_index: idx,
                    ..*probe
                });
        }
    }

    let mut renderer = FrameRenderer::new(gpu);
    renderer.set_inputs(Some(Arc::clone(inputs)));
    renderer.set_lut_library(Arc::clone(&inputs.lut));
    renderer.set_export_stop(cancellation);
    // Keep cache strictly bounded to a handful of frames so residency never grows with caption count.
    let frame_working_bytes = usize::try_from(expectations.raster.0)
        .unwrap_or(0)
        .saturating_mul(usize::try_from(expectations.raster.1).unwrap_or(0))
        .saturating_mul(8);
    renderer.set_cache_budget(frame_working_bytes.saturating_mul(6).max(4 << 20));

    let mut states: Vec<OverlayRunState> = schedules.iter().map(OverlayRunState::new).collect();
    let mut observed_frames = 0_u64;
    let mut hard_failed = false;
    let mut stream_unknown = false;

    loop {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let next_idx = decoder.next_frame_index();
        let needs_pixels =
            active_by_frame.contains_key(&next_idx) || boundary_by_frame.contains_key(&next_idx);
        let frame_out = match decoder.next_frame_rgba64(needs_pixels, &signal, cancellation) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            Err(error) => {
                stream_unknown = true;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: None,
                        through: Vec::new(),
                        overlay_kind: None,
                        frame_index: Some(next_idx),
                        pts: None,
                        detail: OverlayFindingKind::StreamUnreadable {
                            reason: error.to_string(),
                        },
                    },
                );
                break;
            }
        };
        observed_frames = observed_frames.saturating_add(1);
        let frame_idx = frame_out.frame_index;
        let pts = frame_out.pts;

        if frame_out.dimensions != expectations.raster {
            hard_failed = true;
            report.push_finding(
                finding_cap,
                OverlayFinding {
                    element: None,
                    through: Vec::new(),
                    overlay_kind: None,
                    frame_index: Some(frame_idx),
                    pts: Some(pts),
                    detail: OverlayFindingKind::RasterMismatch {
                        expected: expectations.raster,
                        observed: frame_out.dimensions,
                    },
                },
            );
            break;
        }

        match expected_frame_pts(artifact_timing, frame_idx) {
            Some(expected_pts) if expected_pts != pts => {
                hard_failed = true;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: None,
                        through: Vec::new(),
                        overlay_kind: None,
                        frame_index: Some(frame_idx),
                        pts: Some(pts),
                        detail: OverlayFindingKind::TimingMismatch {
                            expected_pts,
                            observed_pts: pts,
                        },
                    },
                );
                break;
            }
            None => {
                stream_unknown = true;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: None,
                        through: Vec::new(),
                        overlay_kind: None,
                        frame_index: Some(frame_idx),
                        pts: Some(pts),
                        detail: OverlayFindingKind::StreamUnreadable {
                            reason: "frame index overflowed recorded PTS grid".into(),
                        },
                    },
                );
                break;
            }
            Some(_) => {}
        }

        if !needs_pixels {
            continue;
        }

        let project_at = match output_frame_to_project_at(frame_idx, expectations, frozen_document)
        {
            Ok(at) => at,
            Err(reason) => {
                stream_unknown = true;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: None,
                        through: Vec::new(),
                        overlay_kind: None,
                        frame_index: Some(frame_idx),
                        pts: Some(pts),
                        detail: OverlayFindingKind::StreamUnreadable { reason },
                    },
                );
                break;
            }
        };

        let mut staged = match renderer.stage_delivery_layers(
            frozen_document,
            project_at,
            expectations.raster,
            RenderScale::FullResolution,
            DecodeStrategy::Sequential,
        ) {
            Ok(staged) => staged,
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            Err(error) => {
                stream_unknown = true;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: None,
                        through: Vec::new(),
                        overlay_kind: None,
                        frame_index: Some(frame_idx),
                        pts: Some(pts),
                        detail: OverlayFindingKind::StreamUnreadable {
                            reason: format!("compositor layer staging failed: {error}"),
                        },
                    },
                );
                break;
            }
        };

        // Render the exact with-all-layers delivery frame ONCE per checked frame.
        let target = FrameTarget {
            document: frozen_document,
            at: project_at,
            resolution: expectations.raster,
            lane: signal.lane,
        };
        let base_delivery = match renderer.render_staged_delivery(target, &staged, None) {
            Ok(frame) => frame,
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            Err(error) => {
                stream_unknown = true;
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: None,
                        through: Vec::new(),
                        overlay_kind: None,
                        frame_index: Some(frame_idx),
                        pts: Some(pts),
                        detail: OverlayFindingKind::StreamUnreadable {
                            reason: format!("compositor reference render failed: {error}"),
                        },
                    },
                );
                break;
            }
        };

        let decoded_slice = DecodedRgba64 {
            bytes: frame_out.rgba64le,
            full_u16_range: frame_out.full_u16_range,
            lane: signal.lane,
        };

        // Measure this frame's compression noise floor outside every active-overlay and
        // boundary-probe padded box so ceilings adapt to delivery bitrates without being
        // contaminated by seeded overlay or outside-cue defects.
        let mut excluded_boxes: Vec<(usize, usize, usize, usize)> = Vec::new();
        if let Some(entries) = active_by_frame.get(&frame_idx) {
            for &(_, bounds) in entries {
                excluded_boxes.push(padded_box(bounds, expectations.raster));
            }
        }
        if let Some(probes) = boundary_by_frame.get(&frame_idx) {
            for probe in probes {
                excluded_boxes.push(padded_box(probe.bounds, expectations.raster));
            }
        }
        let frame_noise = measure_frame_noise_floor(
            decoded_slice,
            &base_delivery.rgba64le,
            expectations.raster,
            &excluded_boxes,
        );
        report.max_frame_global_noise_rms = report
            .max_frame_global_noise_rms
            .max(frame_noise.global_noise_rms);
        report.max_frame_tile_noise_p99 = report
            .max_frame_tile_noise_p99
            .max(frame_noise.tile_noise_p99);

        // 1. Check every overlay expected visible on this frame against with/without references.
        if let Some(entries) = active_by_frame.get(&frame_idx) {
            for &(sched_idx, bounds) in entries {
                if cancellation.is_cancelled() {
                    return Err(MediaError::Cancelled);
                }
                let schedule = &schedules[sched_idx];
                let without = if schedule.through.is_empty() {
                    renderer.render_staged_delivery(target, &staged, Some(schedule.element))
                } else {
                    renderer.render_without_shot_layer(target, &mut staged, &schedule.path())
                };
                let without_delivery = match without {
                    Ok(frame) => frame,
                    Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
                    Err(error) => {
                        stream_unknown = true;
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::StreamUnreadable {
                                    reason: format!(
                                        "without-overlay compositor render failed: {error}"
                                    ),
                                },
                            },
                        );
                        continue;
                    }
                };

                let outcome = compare_in_range_frame(
                    decoded_slice,
                    &base_delivery.rgba64le,
                    &without_delivery.rgba64le,
                    expectations.raster,
                    bounds,
                    frame_noise,
                    config,
                );
                drop(without_delivery);

                let state = &mut states[sched_idx];
                match outcome {
                    InRangeOutcome::NotMeasurable { .. } | InRangeOutcome::Uncertain(_) => {
                        if let InRangeOutcome::NotMeasurable {
                            mismatch: Some(error),
                        }
                        | InRangeOutcome::Uncertain(error) = outcome
                        {
                            let (frames, _) = state
                                .unmeasured_mismatch
                                .get_or_insert((frame_idx..frame_idx, pts));
                            frames.end = frame_idx + 1;
                            state.worst_tile_rms = state.worst_tile_rms.max(error);
                        }
                        // NotMeasurable depends only on support and reference
                        // contrast. Outside calibration the ordinary contrast
                        // floor applies before and after removing a layer.
                        // A mismatch with the export cannot establish a cover.
                        if !schedule.through.is_empty()
                            && matches!(outcome, InRangeOutcome::NotMeasurable { .. })
                        {
                            let looked = state.cover.look(
                                &mut renderer,
                                target,
                                &mut staged,
                                &schedule.path(),
                                cancellation,
                                |with, without| {
                                    !matches!(
                                        compare_in_range_frame(
                                            decoded_slice,
                                            with,
                                            without,
                                            expectations.raster,
                                            bounds,
                                            frame_noise,
                                            config,
                                        ),
                                        InRangeOutcome::NotMeasurable { .. }
                                    )
                                },
                            );
                            match looked {
                                Ok(()) => {}
                                Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
                                Err(error) => {
                                    state.render_unknown = true;
                                    report.push_finding(
                                        finding_cap,
                                        OverlayFinding {
                                            element: Some(schedule.element),
                                            through: schedule.through.clone(),
                                            overlay_kind: Some(schedule.kind),
                                            frame_index: Some(frame_idx),
                                            pts: Some(pts),
                                            detail: OverlayFindingKind::StreamUnreadable {
                                                reason: format!(
                                                    "uncovered compositor render failed: {error}"
                                                ),
                                            },
                                        },
                                    );
                                }
                            }
                        }
                        state.unmeasurable_frames = state.unmeasurable_frames.saturating_add(1);
                        report.unmeasurable_frames = report.unmeasurable_frames.saturating_add(1);
                    }
                    InRangeOutcome::Passed(metrics) => {
                        state.measurable_frames = state.measurable_frames.saturating_add(1);
                        state.record_metrics(metrics);
                        state.mark_extremes_measured(schedule, frame_idx);
                        report.checked_frames = report.checked_frames.saturating_add(1);
                    }
                    InRangeOutcome::Failed(metrics) => {
                        state.measurable_frames = state.measurable_frames.saturating_add(1);
                        state.record_failure(frame_idx);
                        state.record_metrics(metrics);
                        report.checked_frames = report.checked_frames.saturating_add(1);
                        hard_failed = true;
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::CompositorReferenceMismatch {
                                    with_rms_tenths: to_tenths(metrics.with_rms),
                                    without_rms_tenths: to_tenths(metrics.without_rms),
                                    ref_rms_tenths: to_tenths(metrics.ref_rms),
                                    worst_tile_rms_tenths: to_tenths(metrics.worst_tile_rms),
                                },
                            },
                        );
                    }
                }
            }
        }

        // 2. Check outside-cue timing probes (`cue_start - 1` and `cue_end`). Every probe renders
        //    its max-opacity injected reference so measurability over the outside-cue backdrop is
        //    proven explicitly, and passes only when the decoded box matches `without` within the
        //    frame's noise floor (L12/L14).
        if let Some(probes) = boundary_by_frame.get(&frame_idx) {
            for probe in probes {
                if cancellation.is_cancelled() {
                    return Err(MediaError::Cancelled);
                }
                let schedule = &schedules[probe.schedule_index];
                let vis_project_at = match output_frame_to_project_at(
                    probe.visibility_in_cue_frame,
                    expectations,
                    frozen_document,
                ) {
                    Ok(at) => at,
                    Err(reason) => {
                        let state = &mut states[probe.schedule_index];
                        state.boundary_unmeasured_frames =
                            state.boundary_unmeasured_frames.saturating_add(1);
                        report.boundary_unmeasured_frames =
                            report.boundary_unmeasured_frames.saturating_add(1);
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::UnmeasurableBoundaryProbe {
                                    reason: format!(
                                        "outside-cue visibility frame mapping failed: {reason}"
                                    ),
                                },
                            },
                        );
                        continue;
                    }
                };
                let place_project_at = match output_frame_to_project_at(
                    probe.placement_in_cue_frame,
                    expectations,
                    frozen_document,
                ) {
                    Ok(at) => at,
                    Err(reason) => {
                        let state = &mut states[probe.schedule_index];
                        state.boundary_unmeasured_frames =
                            state.boundary_unmeasured_frames.saturating_add(1);
                        report.boundary_unmeasured_frames =
                            report.boundary_unmeasured_frames.saturating_add(1);
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::UnmeasurableBoundaryProbe {
                                    reason: format!(
                                        "outside-cue placement frame mapping failed: {reason}"
                                    ),
                                },
                            },
                        );
                        continue;
                    }
                };
                let staged_probe = if schedule.through.is_empty() {
                    renderer.stage_single_clip_for_boundary(
                        frozen_document,
                        schedule.element,
                        vis_project_at,
                        place_project_at,
                        expectations.raster,
                        RenderScale::FullResolution,
                        DecodeStrategy::Seek,
                    )
                } else {
                    renderer.stage_shot_layer_for_boundary(
                        frozen_document,
                        &schedule.path(),
                        (vis_project_at, place_project_at),
                        expectations.raster,
                    )
                };
                let injected = match staged_probe {
                    Ok(Some(layer)) => Some(layer),
                    // An empty matte leaves no layer to inject. Still compare
                    // the displaced letters' box with the unmodified picture.
                    Ok(None) if probe.faint_edge => None,
                    Ok(None) => {
                        let state = &mut states[probe.schedule_index];
                        state.boundary_unmeasured_frames =
                            state.boundary_unmeasured_frames.saturating_add(1);
                        report.boundary_unmeasured_frames =
                            report.boundary_unmeasured_frames.saturating_add(1);
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::UnmeasurableBoundaryProbe {
                                    reason: "outside-cue probe clip could not be staged at its representative in-cue frame".into(),
                                },
                            },
                        );
                        continue;
                    }
                    Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
                    Err(error) => {
                        stream_unknown = true;
                        let state = &mut states[probe.schedule_index];
                        state.boundary_unmeasured_frames =
                            state.boundary_unmeasured_frames.saturating_add(1);
                        report.boundary_unmeasured_frames =
                            report.boundary_unmeasured_frames.saturating_add(1);
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::StreamUnreadable {
                                    reason: format!(
                                        "outside-cue boundary layer staging failed: {error}"
                                    ),
                                },
                            },
                        );
                        continue;
                    }
                };
                let probe_render = injected
                    .as_ref()
                    .map(|layer| {
                        renderer.render_staged_delivery_with_injected(target, &mut staged, layer)
                    })
                    .transpose();
                let probe_frames = match probe_render {
                    Ok(frame) => frame,
                    Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
                    Err(error) => {
                        stream_unknown = true;
                        let state = &mut states[probe.schedule_index];
                        state.boundary_unmeasured_frames =
                            state.boundary_unmeasured_frames.saturating_add(1);
                        report.boundary_unmeasured_frames =
                            report.boundary_unmeasured_frames.saturating_add(1);
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::StreamUnreadable {
                                    reason: format!("outside-cue boundary render failed: {error}"),
                                },
                            },
                        );
                        continue;
                    }
                };
                drop(injected);

                let (with_injected, backdrop) = match &probe_frames {
                    Some((frame, behind)) => (frame, behind.as_ref()),
                    None => (&base_delivery, None),
                };
                let outcome = compare_outside_cue_frame(
                    decoded_slice,
                    TimingReference {
                        original: &base_delivery.rgba64le,
                        injected: &with_injected.rgba64le,
                        backdrop: backdrop.map(|frame| frame.rgba64le.as_slice()),
                    },
                    expectations.raster,
                    probe.bounds,
                    frame_noise,
                    config,
                );
                drop(probe_frames);

                let state = &mut states[probe.schedule_index];
                match outcome {
                    OutsideCueOutcome::NotMeasurable { .. } if probe.faint_edge => {
                        state.faint_edges_skipped = state.faint_edges_skipped.saturating_add(1);
                    }
                    OutsideCueOutcome::NotMeasurable { .. } | OutsideCueOutcome::Uncertain => {
                        let reason = if let OutsideCueOutcome::NotMeasurable { reason } = outcome {
                            reason
                        } else {
                            // One displaced title can have several probes at the
                            // same edge. Keep their span separate from definite failures.
                            if state.uncertain_edges.is_empty() {
                                state.uncertain_edges.start = frame_idx;
                            }
                            state.uncertain_edges.end = frame_idx + 1;
                            UNCERTAIN_TIMING.into()
                        };
                        state.boundary_unmeasured_frames =
                            state.boundary_unmeasured_frames.saturating_add(1);
                        report.boundary_unmeasured_frames =
                            report.boundary_unmeasured_frames.saturating_add(1);
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::UnmeasurableBoundaryProbe { reason },
                            },
                        );
                    }
                    OutsideCueOutcome::Absent { without_rms } => {
                        state.boundary_checked_frames =
                            state.boundary_checked_frames.saturating_add(1);
                        state.worst_boundary_without_rms =
                            state.worst_boundary_without_rms.max(without_rms);
                        report.boundary_checked_frames =
                            report.boundary_checked_frames.saturating_add(1);
                    }
                    OutsideCueOutcome::UnexpectedOverlay {
                        without_rms,
                        with_injected_rms,
                        ref_rms,
                    } => {
                        state.boundary_checked_frames =
                            state.boundary_checked_frames.saturating_add(1);
                        state.record_failure(frame_idx);
                        state.worst_boundary_without_rms =
                            state.worst_boundary_without_rms.max(without_rms);
                        report.boundary_checked_frames =
                            report.boundary_checked_frames.saturating_add(1);
                        hard_failed = true;
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::UnexpectedOverlayOutsideCue {
                                    without_rms_tenths: to_tenths(without_rms),
                                    with_injected_rms_tenths: to_tenths(with_injected_rms),
                                    ref_rms_tenths: to_tenths(ref_rms),
                                },
                            },
                        );
                    }
                    OutsideCueOutcome::OutsideCueMismatch {
                        without_rms,
                        with_injected_rms,
                        ref_rms,
                    } => {
                        state.boundary_checked_frames =
                            state.boundary_checked_frames.saturating_add(1);
                        state.record_failure(frame_idx);
                        state.worst_boundary_without_rms =
                            state.worst_boundary_without_rms.max(without_rms);
                        report.boundary_checked_frames =
                            report.boundary_checked_frames.saturating_add(1);
                        hard_failed = true;
                        report.push_finding(
                            finding_cap,
                            OverlayFinding {
                                element: Some(schedule.element),
                                through: schedule.through.clone(),
                                overlay_kind: Some(schedule.kind),
                                frame_index: Some(frame_idx),
                                pts: Some(pts),
                                detail: OverlayFindingKind::OutsideCueReferenceMismatch {
                                    without_rms_tenths: to_tenths(without_rms),
                                    with_injected_rms_tenths: to_tenths(with_injected_rms),
                                    ref_rms_tenths: to_tenths(ref_rms),
                                },
                            },
                        );
                    }
                }
            }
        }
    }

    if !stream_unknown && observed_frames != total_output_frames {
        hard_failed = true;
        report.push_finding(
            finding_cap,
            OverlayFinding {
                element: None,
                through: Vec::new(),
                overlay_kind: None,
                frame_index: Some(observed_frames),
                pts: None,
                detail: OverlayFindingKind::MissingFrame {
                    expected_frames: total_output_frames,
                    observed_frames,
                },
            },
        );
    }

    for (schedule, state) in schedules.iter().zip(&mut states) {
        let expected_extremes = schedule.extreme_buckets.len() as u64;
        let measured_extremes = state.measured_extreme_buckets.len() as u64;
        let expected_boundary_probes =
            (schedule.boundary_probes.len() as u64).saturating_sub(state.faint_edges_skipped);
        let boundary_complete = state.boundary_unmeasured_frames == 0
            && state.boundary_checked_frames >= expected_boundary_probes;
        #[allow(clippy::cast_precision_loss)]
        let measurable_ratio = if schedule.expected_frames == 0 {
            0.0
        } else {
            state.measurable_frames as f32 / schedule.expected_frames as f32
        };
        let sufficient_measurability = state.measurable_frames >= 1
            && measurable_ratio >= config.min_measurable_frame_ratio
            && measured_extremes >= expected_extremes;

        let element_status = if state.failed_frames > 0 {
            OverlayElementStatus::Failed
        } else if stream_unknown
            || state.render_unknown
            || state.measurable_frames + state.unmeasurable_frames < schedule.expected_frames
        {
            any_unknown_element = true;
            OverlayElementStatus::Unknown
        } else if !sufficient_measurability
            && let Some(by) = state.cover.explains(state.unmeasurable_frames)
        {
            hard_failed = true;
            report.push_finding(
                finding_cap,
                OverlayFinding {
                    element: Some(schedule.element),
                    through: schedule.through.clone(),
                    overlay_kind: Some(schedule.kind),
                    frame_index: Some(schedule.frames().start),
                    pts: None,
                    detail: OverlayFindingKind::HiddenUnderLayer {
                        by,
                        hidden_frames: state.cover.frames(),
                        expected_frames: schedule.expected_frames,
                    },
                },
            );
            OverlayElementStatus::Failed
        } else if !sufficient_measurability || state.unmeasured_mismatch.is_some() {
            any_unknown_element = true;
            if !sufficient_measurability && !state.uncertain_edges.is_empty() {
                // Keep the whole unverified cue and include the stray edge too.
                let cue = schedule.frames();
                state.problem_frames = cue.start.min(state.uncertain_edges.start)
                    ..cue.end.max(state.uncertain_edges.end);
            }
            let mismatch = state.unmeasured_mismatch.take().map(|(frames, pts)| {
                let first = frames.start;
                if sufficient_measurability {
                    state.problem_frames = frames;
                }
                (first, pts)
            });
            report.push_finding(
                finding_cap,
                OverlayFinding {
                    element: Some(schedule.element),
                    through: schedule.through.clone(),
                    overlay_kind: Some(schedule.kind),
                    frame_index: mismatch.map(|(frame, _)| frame),
                    pts: mismatch.map(|(_, pts)| pts),
                    detail: OverlayFindingKind::UnmeasurableOverlay {
                        expected_frames: schedule.expected_frames,
                        measurable_frames: state.measurable_frames,
                        expected_extremes,
                        measured_extremes,
                    },
                },
            );
            OverlayElementStatus::Unknown
        } else if !boundary_complete {
            any_unknown_element = true;
            // The cue itself checked out. Show the unexpected pixels outside it.
            state.problem_frames = state.uncertain_edges.clone();
            if state.boundary_unmeasured_frames == 0 {
                report.push_finding(
                    finding_cap,
                    OverlayFinding {
                        element: Some(schedule.element),
                        through: schedule.through.clone(),
                        overlay_kind: Some(schedule.kind),
                        frame_index: None,
                        pts: None,
                        detail: OverlayFindingKind::UnmeasurableBoundaryProbe {
                            reason: format!(
                                "only {} of {} outside-cue timing probes were measured",
                                state.boundary_checked_frames, expected_boundary_probes
                            ),
                        },
                    },
                );
            }
            OverlayElementStatus::Unknown
        } else {
            OverlayElementStatus::Passed
        };

        report.animated_extreme_frames = report
            .animated_extreme_frames
            .saturating_add(measured_extremes);
        report.overlays.push(OverlayElementSummary {
            element: schedule.element,
            through: schedule.through.clone(),
            frames: schedule.frames(),
            problem_frames: state.problem_frames.clone(),
            kind: schedule.kind,
            status: element_status,
            expected_frames: schedule.expected_frames,
            measurable_frames: state.measurable_frames,
            unmeasurable_frames: state.unmeasurable_frames,
            checked_frames: state.measurable_frames,
            animated_extreme_frames: expected_extremes,
            measured_extreme_frames: measured_extremes,
            expected_boundary_probes,
            boundary_checked_frames: state.boundary_checked_frames,
            boundary_unmeasured_frames: state.boundary_unmeasured_frames,
            failed_frames: state.failed_frames,
            worst_with_rms: state.worst_with_rms,
            min_without_rms: if state.seen_measurable {
                state.min_without_rms
            } else {
                0.0
            },
            worst_tile_rms: state.worst_tile_rms,
            worst_boundary_without_rms: state.worst_boundary_without_rms,
        });
    }

    report.checked_overlays = schedules.len();
    report.row_result = if hard_failed {
        ReviewRowResult::Failed
    } else if stream_unknown || any_unknown_element {
        ReviewRowResult::Unknown
    } else {
        ReviewRowResult::Pass
    };

    Ok(report)
}

pub(crate) fn expected_frame_pts(timing: &ReviewOutputTiming, frame_index: u64) -> Option<i64> {
    let step = timing.video_pts_step?;
    if step <= 0 {
        return None;
    }
    let offset = i64::try_from(frame_index).ok()?.checked_mul(step)?;
    timing.video_first_pts.checked_add(offset)
}

pub(crate) fn output_span_to_frames(
    span: &Range<ExactMicros>,
    output_fps: Rational,
    total_frames: u64,
) -> Option<Range<u64>> {
    let start = exact_micros_to_frame(span.start, output_fps, false)?;
    let end = exact_micros_to_frame(span.end, output_fps, true)?;
    let clamped_start = start.min(total_frames);
    let clamped_end = end.min(total_frames);
    if clamped_start >= clamped_end {
        return Some(clamped_start..clamped_start);
    }
    Some(clamped_start..clamped_end)
}

fn exact_micros_to_frame(time: ExactMicros, fps: Rational, ceil: bool) -> Option<u64> {
    let num = time.numerator().checked_mul(u128::from(fps.numerator()))?;
    let den = 1_000_000_u128
        .checked_mul(u128::from(fps.denominator()))?
        .checked_mul(u128::from(time.denominator()))?;
    if den == 0 {
        return None;
    }
    let frames = if ceil { num.div_ceil(den) } else { num / den };
    u64::try_from(frames).ok()
}

fn output_frame_to_project_at(
    frame_idx: u64,
    expectations: &ReviewExpectations,
    frozen_document: &Document,
) -> Result<TimeCode, String> {
    let output_tc = TimeCode(i64::try_from(frame_idx).unwrap_or(i64::MAX));
    let mapped = map_frames_with_rounding(
        output_tc,
        expectations.output_fps,
        expectations.project_fps,
        FrameRounding::Floor,
    )
    .map_err(|error| format!("output frame mapping failed: {error}"))?;
    let max_project = frozen_document.duration.0.saturating_sub(1).max(0);
    Ok(TimeCode(mapped.0.clamp(0, max_project)))
}

struct FrameBoundsRun {
    frames: Range<u64>,
    bounds: TitlePixelBounds,
}

#[derive(Clone, Copy)]
struct BoundaryProbe {
    schedule_index: usize,
    outside_frame: u64,
    /// Also check faint moving letters when they produce a measurable reference.
    faint_edge: bool,
    /// The in-cue frame used for content, opacity and coverage.
    visibility_in_cue_frame: u64,
    /// In-cue frame whose spatial transform/offset places the injected reference at the probe.
    placement_in_cue_frame: u64,
    bounds: TitlePixelBounds,
}

struct OverlaySchedule {
    element: ClipId,
    /// The clips that show it, when it is inside a composite shot.
    through: Vec<ClipId>,
    kind: OverlayKind,
    runs: Vec<FrameBoundsRun>,
    expected_frames: u64,
    /// Distinct animated extreme buckets (each bucket is the set of frames achieving that
    /// extreme; L14 requires at least one measurable frame in each bucket).
    extreme_buckets: Vec<BTreeSet<u64>>,
    boundary_probes: Vec<BoundaryProbe>,
}

impl OverlaySchedule {
    fn path(&self) -> Vec<ClipId> {
        self.through.iter().copied().chain([self.element]).collect()
    }

    /// From the first frame it is expected on to past the last.
    fn frames(&self) -> Range<u64> {
        let start = self.runs.iter().map(|run| run.frames.start).min();
        let end = self.runs.iter().map(|run| run.frames.end).max();
        start.unwrap_or(0)..end.unwrap_or(0)
    }
}

struct OverlayRunState {
    /// The span of failures, or of unexplained differences if the result is unknown.
    problem_frames: Range<u64>,
    /// What hides a graphic inside a composite shot.
    cover: shots::Cover,
    /// A frame that would show what hides this graphic could not be drawn.
    render_unknown: bool,
    /// The export differs where the reference has too little visible ink
    /// to attribute that difference to this graphic.
    unmeasured_mismatch: Option<(Range<u64>, i64)>,
    uncertain_edges: Range<u64>,
    measurable_frames: u64,
    unmeasurable_frames: u64,
    boundary_checked_frames: u64,
    boundary_unmeasured_frames: u64,
    faint_edges_skipped: u64,
    failed_frames: u64,
    seen_measurable: bool,
    worst_with_rms: f32,
    min_without_rms: f32,
    worst_tile_rms: f32,
    worst_boundary_without_rms: f32,
    measured_extreme_buckets: BTreeSet<usize>,
}

impl OverlayRunState {
    fn new(_schedule: &OverlaySchedule) -> Self {
        Self {
            problem_frames: 0..0,
            cover: shots::Cover::default(),
            render_unknown: false,
            unmeasured_mismatch: None,
            uncertain_edges: 0..0,
            measurable_frames: 0,
            unmeasurable_frames: 0,
            boundary_checked_frames: 0,
            boundary_unmeasured_frames: 0,
            faint_edges_skipped: 0,
            failed_frames: 0,
            seen_measurable: false,
            worst_with_rms: 0.0,
            min_without_rms: f32::INFINITY,
            worst_tile_rms: 0.0,
            worst_boundary_without_rms: 0.0,
            measured_extreme_buckets: BTreeSet::new(),
        }
    }

    fn record_failure(&mut self, frame: u64) {
        // Frames arrive in order. Several boundary probes can find the same
        // leaked frame at different stages of a title's animation.
        if self.problem_frames.end != frame + 1 {
            self.failed_frames = self.failed_frames.saturating_add(1);
        }
        if self.problem_frames.is_empty() {
            self.problem_frames = frame..frame + 1;
        } else {
            self.problem_frames.start = self.problem_frames.start.min(frame);
            self.problem_frames.end = self.problem_frames.end.max(frame + 1);
        }
    }

    fn record_metrics(&mut self, metrics: FrameMetrics) {
        self.seen_measurable = true;
        self.worst_with_rms = self.worst_with_rms.max(metrics.with_rms);
        self.min_without_rms = self.min_without_rms.min(metrics.without_rms);
        self.worst_tile_rms = self.worst_tile_rms.max(metrics.worst_tile_rms);
    }

    fn mark_extremes_measured(&mut self, schedule: &OverlaySchedule, frame_idx: u64) {
        for (bucket_idx, frames) in schedule.extreme_buckets.iter().enumerate() {
            if frames.contains(&frame_idx) {
                self.measured_extreme_buckets.insert(bucket_idx);
            }
        }
    }
}

/// Why nothing measures an overlay drawn inside a composite shot.
pub(crate) const INSIDE_SHOT: &str =
    "drawn inside a composite shot, where version review cannot check its pixels";

pub(crate) fn is_inside_shot(overlay: &ReviewOverlay) -> bool {
    (overlay.visible.iter()).any(|run| run.bounds == Err(OverlayUnknown::InsideShot))
}

fn find_clip(document: &Document, id: ClipId) -> Option<&Clip> {
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| track.clips.iter())
        .find(|clip| clip.id == id)
}

/// Why an overlay has no schedule.
#[derive(Debug, PartialEq, Eq)]
enum Unscheduled {
    Cancelled,
    Because(String),
}

impl From<String> for Unscheduled {
    fn from(reason: String) -> Self {
        Self::Because(reason)
    }
}

impl From<&str> for Unscheduled {
    fn from(reason: &str) -> Self {
        Self::Because(reason.into())
    }
}

fn check_overlay_source(overlay: &ReviewOverlay, clip: &Clip) -> Result<(), Unscheduled> {
    match &overlay.pixels {
        OverlayPixels::RenderedText => {
            let OverlayText::Expected(expected_text) = &overlay.text else {
                return Err("text overlay lacks resolved expected text".into());
            };
            if expected_text.trim().is_empty() {
                return Err("text overlay expected text is empty".into());
            }
            let ClipContent::Title(title) = &clip.content else {
                return Err("text overlay does not map to a Title clip in frozen document".into());
            };
            if title.text.as_ref() != expected_text {
                return Err(format!(
                    "frozen document title text disagrees with expectation record on clip {}",
                    overlay.element
                )
                .into());
            }
        }
        OverlayPixels::PinnedImage { .. } => {
            if !matches!(clip.content, ClipContent::Media | ClipContent::Freeze(_)) {
                return Err(
                    "pinned card overlay does not map to a Media/Freeze clip in frozen document"
                        .into(),
                );
            }
        }
        OverlayPixels::Unknown(reason) => {
            return Err(format!("overlay pixels unresolved: {reason:?}").into());
        }
    }
    Ok(())
}

fn build_overlay_schedule(
    overlay: &ReviewOverlay,
    expectations: &ReviewExpectations,
    frozen_document: &Document,
    total_output_frames: u64,
    min_support_pixels: usize,
    cancellation: &ExportCancellation,
) -> Result<OverlaySchedule, Unscheduled> {
    if overlay.visible.is_empty() {
        return Err("overlay has no visible runs".into());
    }
    if is_inside_shot(overlay) {
        return Err(INSIDE_SHOT.into());
    }

    let found = if overlay.through.is_empty() {
        find_clip(frozen_document, overlay.element)
    } else {
        shots::clip_on_path(frozen_document, &overlay.clip_path())
    };
    let Some(clip) = found else {
        return Err(format!(
            "overlay clip {} is missing from frozen document",
            overlay.element
        )
        .into());
    };

    check_overlay_source(overlay, clip)?;

    let mut runs = Vec::with_capacity(overlay.visible.len());
    let mut visible_frame_set = BTreeSet::new();
    for run in &overlay.visible {
        let bounds = match run.bounds {
            Ok(bounds) => bounds,
            Err(reason) if !overlay.through.is_empty() => return Err(reason.words().into()),
            Err(reason) => return Err(format!("overlay bounds unresolved: {reason:?}").into()),
        };
        let frames =
            output_span_to_frames(&run.output, expectations.output_fps, total_output_frames)
                .ok_or_else(|| "overlay output span overflowed frame grid".to_owned())?;
        if frames.is_empty() {
            continue;
        }
        if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return Err("overlay bounds are empty".into());
        }
        if bounds.left < 0
            || bounds.top < 0
            || bounds.right > i32::try_from(expectations.raster.0).unwrap_or(i32::MAX)
            || bounds.bottom > i32::try_from(expectations.raster.1).unwrap_or(i32::MAX)
        {
            return Err("overlay bounds extend outside output raster".into());
        }
        visible_frame_set.extend(frames.clone());
        runs.push(FrameBoundsRun { frames, bounds });
    }
    if runs.is_empty() {
        return Err("overlay has zero in-range output frames".into());
    }

    let expected_frames = visible_frame_set.len() as u64;
    let path = (clip, overlay.through.as_slice());
    let shown = |at| shown_on_output(at, path, expectations, frozen_document, cancellation);
    let moving = moves::moving_frames(clip, &visible_frame_set, shown)?;
    let extreme_buckets = moves::extreme_buckets(&runs, &moving);
    let boundary_probes = compute_boundary_probes(
        (&runs, &visible_frame_set),
        |frame| match moving.get(&frame) {
            Some(&view) => Ok(view),
            None => shown(frame),
        },
        |best, edge| moves::placed_at_edge(frozen_document, expectations, path, best, edge),
        total_output_frames,
        min_support_pixels,
    )?;

    Ok(OverlaySchedule {
        element: overlay.element,
        through: overlay.through.clone(),
        kind: overlay.kind,
        runs,
        expected_frames,
        extreme_buckets,
        boundary_probes,
    })
}

/// What an overlay shows on an output frame, in a shot or on the timeline.
fn shown_on_output(
    frame: u64,
    (clip, through): (&Clip, &[ClipId]),
    expectations: &ReviewExpectations,
    document: &Document,
    cancellation: &ExportCancellation,
) -> Result<Shown, Unscheduled> {
    // A graphic in a shot takes the whole document to look at.
    if cancellation.is_cancelled() {
        return Err(Unscheduled::Cancelled);
    }
    let project_at = output_frame_to_project_at(frame, expectations, document)?;
    let raster = expectations.raster;
    // A track matte can hide the entire clip. Use the evaluated layer
    // for those cues just as we do for titles inside a shot.
    if through.is_empty() && clip.track_matte.is_none() {
        return Ok(overlay_shown(document, clip, project_at, raster)?);
    }
    let mut shown = shots::shown(document, through, clip.id, project_at, raster)?;
    // A missing matte source removes the title from the rendered layers.
    // Keep its visibility at zero, but count this frame as part of the
    // letter move instead of a separate stop that must show readable ink.
    if through.is_empty()
        && shown.score == 0.0
        && !shown.moving
        && let ClipContent::Title(title) = &clip.content
        && title.lettering.is_some()
    {
        let letters = overlay_shown(document, clip, project_at, raster)?;
        shown.moving = letters.moving;
        shown.ink_behind_gap = letters.moving && letters.score > 0.0;
    }
    Ok(shown)
}

fn overlay_shown(
    document: &Document,
    clip: &Clip,
    project_at: TimeCode,
    raster: (u32, u32),
) -> Result<Shown, String> {
    let mut transition = transition_render_params(clip, project_at);
    let local = TimeCode(project_at.0.saturating_sub(clip.timeline_start.0));
    let mut shown = Shown::FULL;
    if let ClipContent::Title(title) = &clip.content {
        transition.alpha *= title_alpha(document.timeline(), clip, title, project_at)
            .map_err(|error| format!("overlay title alpha evaluation failed: {error}"))?;
        let duration = (document.clip_duration(clip))
            .map_err(|error| format!("overlay title length evaluation failed: {error}"))?;
        shown = Shown::of(&title.evaluated_at(local, duration), raster);
    }
    let params = params_for_at(&clip.effects, transition, Some(local));
    shown.score *= params_visibility(&params);
    shown.mask_area = params.mask_area_for_timing(&clip.effects, Some(local));
    Ok(shown)
}

fn params_visibility(params: &LayerParams) -> f32 {
    let coverage = if params.coverage_on > 0.5 {
        if params.coverage_on < 1.5 {
            params.coverage_edge.clamp(0.0, 1.0)
        } else {
            (1.0 - params.coverage_edge).clamp(0.0, 1.0)
        }
    } else {
        1.0
    };
    params.opacity.clamp(0.0, 1.0) * coverage
}

fn bounds_area(bounds: TitlePixelBounds) -> usize {
    let w = usize::try_from(bounds.right.saturating_sub(bounds.left).max(0)).unwrap_or(0);
    let h = usize::try_from(bounds.bottom.saturating_sub(bounds.top).max(0)).unwrap_or(0);
    w.saturating_mul(h)
}

fn compute_extreme_buckets(runs: &[FrameBoundsRun]) -> Vec<BTreeSet<u64>> {
    if runs.len() <= 1 {
        return Vec::new();
    }
    let first = runs[0].bounds;
    if runs.iter().all(|run| run.bounds == first) {
        return Vec::new();
    }

    let extractors: [fn(TitlePixelBounds) -> i32; 4] =
        [|b| b.left, |b| b.right, |b| b.top, |b| b.bottom];
    let size_extractors: [fn(TitlePixelBounds) -> i32; 2] =
        [|b| b.right - b.left, |b| b.bottom - b.top];

    let mut buckets: Vec<BTreeSet<u64>> = Vec::new();
    let mut push_bucket = |set: BTreeSet<u64>| {
        if !set.is_empty() && !buckets.contains(&set) {
            buckets.push(set);
        }
    };

    for f in extractors.into_iter().chain(size_extractors) {
        let min_v = runs.iter().map(|r| f(r.bounds)).min().unwrap();
        let max_v = runs.iter().map(|r| f(r.bounds)).max().unwrap();
        if min_v == max_v {
            continue;
        }
        let mut min_frames = BTreeSet::new();
        let mut max_frames = BTreeSet::new();
        for run in runs {
            let v = f(run.bounds);
            if v == min_v {
                min_frames.extend(run.frames.clone());
            }
            if v == max_v {
                max_frames.extend(run.frames.clone());
            }
        }
        push_bucket(min_frames);
        push_bucket(max_frames);
    }
    buckets
}

fn push_boundary_edge_probes(
    probes: &mut Vec<BoundaryProbe>,
    outside_frame: u64,
    vis_frame: u64,
    edge_frame: u64,
    vis_bounds: TitlePixelBounds,
    edge_bounds: TitlePixelBounds,
    min_support_pixels: usize,
) {
    // Check the same readable content at both the edge and the settled position.
    let mut push = |placement_in_cue_frame, bounds| {
        probes.push(BoundaryProbe {
            schedule_index: 0,
            faint_edge: false,
            outside_frame,
            visibility_in_cue_frame: vis_frame,
            placement_in_cue_frame,
            bounds,
        });
    };
    if edge_bounds != vis_bounds && bounds_area(edge_bounds) >= min_support_pixels {
        push(edge_frame, edge_bounds);
    }
    push(vis_frame, vis_bounds);
}

fn compute_boundary_probes(
    (runs, visible_frames): (&[FrameBoundsRun], &BTreeSet<u64>),
    shown: impl Fn(u64) -> Result<Shown, Unscheduled>,
    placed_at_edge: impl Fn(u64, u64) -> Result<Option<TitlePixelBounds>, Unscheduled>,
    total_output_frames: u64,
    min_support_pixels: usize,
) -> Result<Vec<BoundaryProbe>, Unscheduled> {
    // Merge contiguous visible runs into cue spans so we probe just before each cue's start
    // and just after each cue's end.
    let mut sorted_indices: Vec<usize> = (0..runs.len()).collect();
    sorted_indices.sort_unstable_by_key(|&i| runs[i].frames.start);

    let mut spans: Vec<(u64, u64, TitlePixelBounds, TitlePixelBounds)> = Vec::new();
    for idx in sorted_indices {
        let run = &runs[idx];
        if let Some(last) = spans.last_mut()
            && run.frames.start <= last.1
        {
            if run.frames.end > last.1 {
                last.1 = run.frames.end;
                last.3 = run.bounds;
            }
        } else {
            spans.push((run.frames.start, run.frames.end, run.bounds, run.bounds));
        }
    }

    let bounds_at = |frame: u64| -> Option<TitlePixelBounds> {
        runs.iter()
            .find(|r| r.frames.contains(&frame))
            .map(|r| r.bounds)
    };

    let mut probes = Vec::new();
    for (start, end, start_bounds, end_bounds) in spans {
        // Select the overlay's maximum-opacity (most visible) in-cue frame so fading or sliding
        // cues are still fully measurable at their boundaries.
        let (best_start_vis, best_end_vis) = most_visible(start..end, |at| {
            let mut view = shown(at)?;
            // Rank timing references by the opening. A small opening does
            // not make a moving letter exempt from its own check.
            view.score *= view.mask_area;
            Ok::<_, Unscheduled>(view)
        })?;
        let best_start_bounds = bounds_at(best_start_vis).unwrap_or(start_bounds);
        let best_end_bounds = bounds_at(best_end_vis).unwrap_or(end_bounds);

        let mut probe = |outside, best: (u64, _), edge: (u64, _)| {
            let at_edge = shown(edge.0)?;
            let moving = at_edge.moving || shown(best.0)?.moving;
            if moving && at_edge.mask_area > 0.0 && at_edge.score >= moves::ENOUGH {
                moves::push_probes(&mut probes, outside, best, edge, min_support_pixels);
            } else {
                // A fixed scrim can enclose different letters at both positions.
                if at_edge.moving
                    && (at_edge.score > 0.0 || at_edge.ink_behind_gap)
                    && best.0 != edge.0
                    && bounds_area(edge.1) >= min_support_pixels
                {
                    probes.push(BoundaryProbe {
                        schedule_index: 0,
                        faint_edge: true,
                        outside_frame: outside,
                        visibility_in_cue_frame: edge.0,
                        placement_in_cue_frame: edge.0,
                        bounds: edge.1,
                    });
                }
                let bounds = if moving && best.0 != edge.0 {
                    placed_at_edge(best.0, edge.0)?.unwrap_or(best.1)
                } else {
                    edge.1
                };
                push_boundary_edge_probes(
                    &mut probes,
                    outside,
                    best.0,
                    edge.0,
                    best.1,
                    bounds,
                    min_support_pixels,
                );
            }
            Ok::<_, Unscheduled>(())
        };
        if let Some(before) = start.checked_sub(1)
            && !visible_frames.contains(&before)
        {
            let best = (best_start_vis, best_start_bounds);
            probe(before, best, (start, start_bounds))?;
        }
        if end < total_output_frames && !visible_frames.contains(&end) {
            let best = (best_end_vis, best_end_bounds);
            probe(end, best, (end.saturating_sub(1), end_bounds))?;
        }
    }
    Ok(probes)
}

#[derive(Clone, Copy)]
struct DecodedRgba64<'a> {
    bytes: &'a [u8],
    full_u16_range: bool,
    lane: Option<DeliveryLane>,
}

impl DecodedRgba64<'_> {
    fn pixel(self, index: usize) -> [f32; 3] {
        rgba64_pixel_to_ycbcr(self.bytes, index, self.full_u16_range, self.lane)
    }

    fn reference(self, bytes: &[u8], index: usize) -> [f32; 3] {
        rgba64_pixel_to_ycbcr(bytes, index, false, self.lane)
    }
}

/// Measured compression noise floor of one decoded frame relative to its with-overlay compositor
/// reference outside every active-overlay and boundary-probe padded box.
#[derive(Clone, Copy, Default)]
struct FrameNoiseFloor {
    global_noise_rms: f32,
    tile_noise_p99: f32,
    sampled: bool,
}

impl FrameNoiseFloor {
    // A background outside the calibrated range cannot establish that
    // a layer hides the graphic, or that a timing probe is too faint.
    fn obscures_contrast(self, config: &OverlayVerificationConfig, contrast: f32) -> bool {
        self.beyond_calibration()
            && contrast >= effective_min_reference_separation(config, Self::default())
    }

    fn beyond_calibration(self) -> bool {
        self.global_noise_rms > MAX_ADAPTIVE_GLOBAL_NOISE_RMS
            || self.tile_noise_p99 > MAX_ADAPTIVE_TILE_NOISE_P99
    }
}

#[derive(Clone, Copy)]
#[allow(clippy::struct_field_names)]
struct FrameMetrics {
    with_rms: f32,
    without_rms: f32,
    ref_rms: f32,
    worst_tile_rms: f32,
}

enum InRangeOutcome {
    NotMeasurable {
        mismatch: Option<f32>,
    },
    /// The references differ, but background error makes the comparison uncertain.
    Uncertain(f32),
    Passed(FrameMetrics),
    Failed(FrameMetrics),
}

const UNCERTAIN_TIMING: &str = "the picture differs too much to verify the timing";

enum OutsideCueOutcome {
    Uncertain,
    NotMeasurable {
        reason: String,
    },
    Absent {
        without_rms: f32,
    },
    UnexpectedOverlay {
        without_rms: f32,
        with_injected_rms: f32,
        ref_rms: f32,
    },
    OutsideCueMismatch {
        without_rms: f32,
        with_injected_rms: f32,
        ref_rms: f32,
    },
}

#[inline]
fn rgba64_pixel_to_ycbcr(
    bytes: &[u8],
    pixel_index: usize,
    full_u16_range: bool,
    lane: Option<DeliveryLane>,
) -> [f32; 3] {
    let off = pixel_index * 8;
    let scale = if full_u16_range {
        255.0 / 65_535.0
    } else {
        1.0 / 256.0
    };
    let r = f32::from(u16::from_le_bytes([bytes[off], bytes[off + 1]])) * scale;
    let g = f32::from(u16::from_le_bytes([bytes[off + 2], bytes[off + 3]])) * scale;
    let b = f32::from(u16::from_le_bytes([bytes[off + 4], bytes[off + 5]])) * scale;
    if lane == Some(DeliveryLane::YoutubeHlg) {
        let y = 0.2627 * r + 0.6780 * g + 0.0593 * b;
        return [
            y,
            (b - y) / (2.0 * (1.0 - 0.0593)),
            (r - y) / (2.0 * (1.0 - 0.2627)),
        ];
    }
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = -0.114_572 * r - 0.385_428 * g + 0.5 * b;
    let cr = 0.5 * r - 0.454_153 * g - 0.045_847 * b;
    [y, cb, cr]
}

#[inline]
fn ycbcr_dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dy = a[0] - b[0];
    let dcb = a[1] - b[1];
    let dcr = a[2] - b[2];
    dy * dy + 0.25 * (dcb * dcb + dcr * dcr)
}

fn padded_box(bounds: TitlePixelBounds, raster: (u32, u32)) -> (usize, usize, usize, usize) {
    let rw = i32::try_from(raster.0).unwrap_or(i32::MAX);
    let rh = i32::try_from(raster.1).unwrap_or(i32::MAX);
    let x0 = usize::try_from((bounds.left - BOX_PAD_PX).clamp(0, rw)).unwrap_or(0);
    let y0 = usize::try_from((bounds.top - BOX_PAD_PX).clamp(0, rh)).unwrap_or(0);
    let x1 = usize::try_from((bounds.right + BOX_PAD_PX).clamp(0, rw)).unwrap_or(0);
    let y1 = usize::try_from((bounds.bottom + BOX_PAD_PX).clamp(0, rh)).unwrap_or(0);
    (x0, y0, x1, y1)
}

#[inline]
const fn rect_intersects(a: (usize, usize, usize, usize), b: (usize, usize, usize, usize)) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

/// Measure the decoded frame's compression noise floor relative to `base_delivery` across all
/// full `8x8` tiles on a deterministic strided grid strictly outside every excluded overlay or
/// boundary-probe box.
///
/// Region: every `8x8` tile on the grid `step = tile_stride * 8` (where `tile_stride =
/// ((tiles_x * tiles_y) / 2048).isqrt().max(1)`, so 100% of tiles at <=640x360 and ~3,600 evenly
/// spaced tiles at 1080p) disjoint from every active-overlay and boundary-probe padded box.
/// Statistics: overall delivery YCbCr RMS (`global_noise_rms`) and 99th-percentile per-`8x8`-tile
/// RMS (`tile_noise_p99`).
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn measure_frame_noise_floor(
    decoded: DecodedRgba64<'_>,
    base_delivery: &[u8],
    raster: (u32, u32),
    excluded_boxes: &[(usize, usize, usize, usize)],
) -> FrameNoiseFloor {
    let width = raster.0 as usize;
    let height = raster.1 as usize;
    let tiles_x = width / TILE_SIZE;
    let tiles_y = height / TILE_SIZE;
    if tiles_x == 0 || tiles_y == 0 {
        return FrameNoiseFloor::default();
    }
    let total_tiles = tiles_x.saturating_mul(tiles_y);
    let tile_stride = (total_tiles / 2048).isqrt().max(1);
    let step = tile_stride.saturating_mul(TILE_SIZE);

    let mut tile_rms_values: Vec<f32> =
        Vec::with_capacity((total_tiles / (tile_stride * tile_stride)).min(4096));
    let mut sum_all_sq = 0.0_f64;
    let mut pixel_count = 0_usize;

    let mut ty = 0;
    while ty + TILE_SIZE <= height {
        let mut tx = 0;
        while tx + TILE_SIZE <= width {
            let tile_rect = (tx, ty, tx + TILE_SIZE, ty + TILE_SIZE);
            if !excluded_boxes
                .iter()
                .any(|&ex| rect_intersects(tile_rect, ex))
            {
                let mut tile_sq = 0.0_f64;
                for y in ty..(ty + TILE_SIZE) {
                    let row_base = y * width;
                    for x in tx..(tx + TILE_SIZE) {
                        let px = row_base + x;
                        let d = decoded.pixel(px);
                        let w = decoded.reference(base_delivery, px);
                        tile_sq += f64::from(ycbcr_dist_sq(d, w));
                    }
                }
                sum_all_sq += tile_sq;
                pixel_count += TILE_SIZE * TILE_SIZE;
                let tile_rms = (tile_sq / (TILE_SIZE * TILE_SIZE) as f64).sqrt() as f32;
                tile_rms_values.push(tile_rms);
            }
            tx += step;
        }
        ty += step;
    }

    if tile_rms_values.is_empty() || pixel_count == 0 {
        return FrameNoiseFloor::default();
    }
    tile_rms_values.sort_unstable_by(f32::total_cmp);
    let p99_idx = ((tile_rms_values.len() - 1) * 99) / 100;
    FrameNoiseFloor {
        global_noise_rms: (sum_all_sq / pixel_count as f64).sqrt() as f32,
        tile_noise_p99: tile_rms_values[p99_idx],
        sampled: true,
    }
}

fn clamped_global_noise(noise: FrameNoiseFloor) -> f32 {
    noise.global_noise_rms.min(MAX_ADAPTIVE_GLOBAL_NOISE_RMS)
}

fn clamped_tile_noise(noise: FrameNoiseFloor) -> f32 {
    noise.tile_noise_p99.min(MAX_ADAPTIVE_TILE_NOISE_P99)
}

fn effective_timing_absence_ceiling(
    config: &OverlayVerificationConfig,
    noise: FrameNoiseFloor,
) -> f32 {
    config.timing_max_without_rms
        + config.global_noise_ceiling_multiplier * clamped_global_noise(noise)
}

fn effective_min_reference_separation(
    config: &OverlayVerificationConfig,
    noise: FrameNoiseFloor,
) -> f32 {
    let from_noise = config.min_reference_separation
        + config.noise_measurability_multiplier * clamped_global_noise(noise);
    let above_absence = effective_timing_absence_ceiling(config, noise) * 1.15;
    from_noise.max(above_absence)
}

fn effective_global_ceiling(
    config: &OverlayVerificationConfig,
    noise: FrameNoiseFloor,
    ref_rms: f32,
) -> f32 {
    (config.max_codec_error_rms
        + config.global_noise_ceiling_multiplier * clamped_global_noise(noise))
    .max(ref_rms * config.max_relative_error)
}

fn effective_tile_ceiling(config: &OverlayVerificationConfig, noise: FrameNoiseFloor) -> f32 {
    config.max_tile_error_rms + config.tile_noise_ceiling_multiplier * clamped_tile_noise(noise)
}

/// Check the entire padded box, including pixels where a mask or key
/// removes the letters. A single wrong digit can hide in a frame average.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn worst_tile_error(errors: &[f32], box_w: usize, box_h: usize) -> f32 {
    let tile_w = TILE_SIZE.min(box_w);
    let tile_h = TILE_SIZE.min(box_h);
    let step_x = TILE_STEP.min(tile_w).max(1);
    let step_y = TILE_STEP.min(tile_h).max(1);
    let mut worst_tile_rms = 0.0_f32;

    let mut ty = 0;
    loop {
        let y_end = (ty + tile_h).min(box_h);
        let y_start = y_end.saturating_sub(tile_h);
        let mut tx = 0;
        loop {
            let x_end = (tx + tile_w).min(box_w);
            let x_start = x_end.saturating_sub(tile_w);

            let mut tile_n = 0_usize;
            let mut tile_sq = 0.0_f64;

            for ly in y_start..y_end {
                let row = ly * box_w;
                for lx in x_start..x_end {
                    tile_n += 1;
                    tile_sq += f64::from(errors[row + lx]);
                }
            }

            if tile_n > 0 {
                let tile_rms = (tile_sq / tile_n as f64).sqrt() as f32;
                worst_tile_rms = worst_tile_rms.max(tile_rms);
            }

            if x_end >= box_w {
                break;
            }
            tx += step_x;
        }
        if y_end >= box_h {
            break;
        }
        ty += step_y;
    }

    worst_tile_rms
}

// A lost key can change both the background behind the title and the
// samples used to estimate codec noise. Outside the calibrated range,
// that estimate cannot justify overlooking an otherwise excessive error.
fn uncertain_tile(error: f32, config: &OverlayVerificationConfig, noise: FrameNoiseFloor) -> bool {
    noise.beyond_calibration() && error > config.max_tile_error_rms
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
fn compare_in_range_frame(
    decoded: DecodedRgba64<'_>,
    with_ref: &[u8],
    without_ref: &[u8],
    raster: (u32, u32),
    bounds: TitlePixelBounds,
    noise: FrameNoiseFloor,
    config: &OverlayVerificationConfig,
) -> InRangeOutcome {
    let (x0, y0, x1, y1) = padded_box(bounds, raster);
    if x1 <= x0 || y1 <= y0 {
        return InRangeOutcome::NotMeasurable { mismatch: None };
    }
    let width = raster.0 as usize;
    let box_w = x1 - x0;
    let box_h = y1 - y0;
    let min_sig_sq = config.min_pixel_signal * config.min_pixel_signal;

    // Store compact per-pixel squared error against `with_ref` inside the bounded overlay box
    // only (no full-frame buffers retained across elements or frames).
    let pixel_count = box_w.saturating_mul(box_h);
    let mut with_sq = Vec::with_capacity(pixel_count);

    let mut support = 0_usize;
    let mut sum_ref_sq = 0.0_f64;
    let mut sum_with_sq = 0.0_f64;
    let mut sum_without_sq = 0.0_f64;

    for y in y0..y1 {
        let row_base = y * width;
        for x in x0..x1 {
            let px = row_base + x;
            let d = decoded.pixel(px);
            let w = decoded.reference(with_ref, px);
            let b = decoded.reference(without_ref, px);

            let r2 = ycbcr_dist_sq(w, b);
            let w2 = ycbcr_dist_sq(d, w);
            with_sq.push(w2);

            if r2 >= min_sig_sq {
                support += 1;
                sum_ref_sq += f64::from(r2);
                sum_with_sq += f64::from(w2);
                sum_without_sq += f64::from(ycbcr_dist_sq(d, b));
            }
        }
    }

    let worst_tile_rms = worst_tile_error(&with_sq, box_w, box_h);
    let base_tile_ceiling = effective_tile_ceiling(config, noise);

    // A mask can close for a single frame. With and without then look
    // alike, but extra ink in the export must still block a pass.
    let mismatch = (worst_tile_rms > base_tile_ceiling).then_some(worst_tile_rms);
    let outside_calibration = uncertain_tile(worst_tile_rms, config, noise);
    let unexplained = mismatch.or(outside_calibration.then_some(worst_tile_rms));
    if support < config.min_support_pixels {
        return InRangeOutcome::NotMeasurable {
            mismatch: unexplained,
        };
    }
    let min_ref_sep = effective_min_reference_separation(config, noise);
    let ref_rms = (sum_ref_sq / support as f64).sqrt() as f32;
    // Faint strokes can change a lot without moving the tile average.
    // Their error can block a pass even if the references are too close
    // to tell whether the graphic is present.
    let with_rms = (sum_with_sq / support as f64).sqrt() as f32;
    let global_ceiling = effective_global_ceiling(config, noise, ref_rms);
    let uncertain_strokes = noise.beyond_calibration()
        && with_rms > effective_global_ceiling(config, FrameNoiseFloor::default(), ref_rms);
    if ref_rms < min_ref_sep {
        if noise.obscures_contrast(config, ref_rms) {
            return InRangeOutcome::Uncertain(worst_tile_rms);
        }
        let stroke_error = with_rms > global_ceiling || uncertain_strokes;
        return InRangeOutcome::NotMeasurable {
            mismatch: unexplained.or(stroke_error.then_some(worst_tile_rms)),
        };
    }

    let without_rms = (sum_without_sq / support as f64).sqrt() as f32;

    let metrics = FrameMetrics {
        with_rms,
        without_rms,
        ref_rms,
        worst_tile_rms,
    };

    let matches_with = with_rms <= global_ceiling
        && with_rms <= without_rms * config.max_with_to_without_ratio
        && (without_rms - with_rms) >= config.min_advantage_margin
        && mismatch.is_none();

    if matches_with && (outside_calibration || uncertain_strokes) {
        InRangeOutcome::Uncertain(worst_tile_rms)
    } else if matches_with {
        InRangeOutcome::Passed(metrics)
    } else {
        InRangeOutcome::Failed(metrics)
    }
}

#[derive(Clone, Copy)]
struct TimingReference<'a> {
    original: &'a [u8],
    injected: &'a [u8],
    backdrop: Option<&'a [u8]>,
}

impl TimingReference<'_> {
    /// A matte can disappear even where the title draws no ink. Measure
    /// the change to the original frame for detecting ghosts, but require
    /// contrast against the picture behind the letters as well.
    fn signal(
        self,
        decoded: DecodedRgba64<'_>,
        px: usize,
        original: [f32; 3],
        injected: [f32; 3],
    ) -> (f32, f32) {
        let change = ycbcr_dist_sq(injected, original);
        let contrast = self.backdrop.map_or(change, |backdrop| {
            change.min(ycbcr_dist_sq(injected, decoded.reference(backdrop, px)))
        });
        (change, contrast)
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn compare_outside_cue_frame(
    decoded: DecodedRgba64<'_>,
    image: TimingReference<'_>,
    raster: (u32, u32),
    bounds: TitlePixelBounds,
    noise: FrameNoiseFloor,
    config: &OverlayVerificationConfig,
) -> OutsideCueOutcome {
    let (x0, y0, x1, y1) = padded_box(bounds, raster);
    if x1 <= x0 || y1 <= y0 {
        return OutsideCueOutcome::NotMeasurable {
            reason: "outside-cue probe box is empty after clipping to output raster".into(),
        };
    }
    let width = raster.0 as usize;
    let min_sig_sq = config.min_pixel_signal * config.min_pixel_signal;

    let mut errors = Vec::with_capacity((x1 - x0) * (y1 - y0));
    let mut support = 0_usize;
    let mut sum_ref_sq = 0.0_f64;
    let mut sum_contrast = 0.0_f64;
    let mut sum_without_sq = 0.0_f64;
    let mut sum_with_sq = 0.0_f64;
    let mut dot_proj = 0.0_f64;

    for y in y0..y1 {
        let row_base = y * width;
        for x in x0..x1 {
            let px = row_base + x;
            let d = decoded.pixel(px);
            let b = decoded.reference(image.original, px);
            let w = decoded.reference(image.injected, px);

            let error = ycbcr_dist_sq(d, b);
            errors.push(error);
            let (r2, contrast) = image.signal(decoded, px, b, w);
            if contrast < min_sig_sq {
                continue;
            }
            sum_contrast += f64::from(contrast);
            support += 1;
            sum_ref_sq += f64::from(r2);
            sum_without_sq += f64::from(error);
            sum_with_sq += f64::from(ycbcr_dist_sq(d, w));

            // Weighted inner product <(D - B), (W - B)> identifies partial-opacity ghosts.
            let proj_luma = f64::from(d[0] - b[0]) * f64::from(w[0] - b[0]);
            let proj_blue = 0.25 * f64::from(d[1] - b[1]) * f64::from(w[1] - b[1]);
            let proj_red = 0.25 * f64::from(d[2] - b[2]) * f64::from(w[2] - b[2]);
            dot_proj += proj_luma + proj_blue + proj_red;
        }
    }

    // Even if the moving letters are masked away, their box can contain
    // an early or late image. Only skip a faint probe on a matching plate.
    let worst = worst_tile_error(&errors, x1 - x0, y1 - y0);
    let changed =
        worst > effective_tile_ceiling(config, noise) || uncertain_tile(worst, config, noise);
    if support < config.min_support_pixels {
        if changed {
            return OutsideCueOutcome::Uncertain;
        }
        return OutsideCueOutcome::NotMeasurable {
            reason: format!(
                "outside-cue probe support {support} is below minimum {}",
                config.min_support_pixels
            ),
        };
    }
    // Sparse strokes can differ from the plate even when the surrounding
    // tile looks clean. Check them before dismissing a faint reference.
    let without_rms = (sum_without_sq / support as f64).sqrt() as f32;
    let absence_ceiling = effective_timing_absence_ceiling(config, noise);
    let strokes_match = without_rms <= absence_ceiling
        && (!noise.beyond_calibration() || without_rms <= config.timing_max_without_rms);
    let min_ref_sep = effective_min_reference_separation(config, noise);
    let ref_rms = (sum_contrast / support as f64).sqrt() as f32;
    if ref_rms < min_ref_sep {
        if changed || !strokes_match || noise.obscures_contrast(config, ref_rms) {
            return OutsideCueOutcome::Uncertain;
        }
        return OutsideCueOutcome::NotMeasurable {
            reason: format!(
                "outside-cue probe separation {ref_rms:.1} is below noise-adjusted floor {min_ref_sep:.1}"
            ),
        };
    }

    let with_injected_rms = (sum_with_sq / support as f64).sqrt() as f32;
    let projection_ratio = if sum_ref_sq > 0.0 {
        (dot_proj / sum_ref_sq) as f32
    } else {
        0.0
    };

    // L14: an outside-cue frame proves absence ONLY when the decoded support matches the
    // without-overlay reference within the frame's noise floor.
    if without_rms <= absence_ceiling {
        // A full-frame card can leave no background tiles to sample. In
        // that case a local error alone cannot establish a timing defect.
        if worst > config.max_tile_error_rms && !noise.sampled {
            return OutsideCueOutcome::Uncertain;
        }
        if worst <= effective_tile_ceiling(config, noise) {
            if uncertain_tile(worst, config, noise) || !strokes_match {
                return OutsideCueOutcome::Uncertain;
            }
            return OutsideCueOutcome::Absent { without_rms };
        }
    }
    if with_injected_rms <= without_rms || projection_ratio >= 0.15 {
        OutsideCueOutcome::UnexpectedOverlay {
            without_rms,
            with_injected_rms,
            ref_rms,
        }
    } else {
        OutsideCueOutcome::OutsideCueMismatch {
            without_rms,
            with_injected_rms,
            ref_rms,
        }
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_tenths(v: f32) -> u16 {
    (v.max(0.0) * 10.0).round().clamp(0.0, f32::from(u16::MAX)) as u16
}

// ---------------------------------------------------------------------------
// Shared geometry helpers used by review_stills reference rendering
// ---------------------------------------------------------------------------

#[allow(clippy::float_cmp)]
pub(crate) fn is_transformed(params: &LayerParams) -> bool {
    params.scale_x != 1.0
        || params.scale_y != 1.0
        || params.rotation != 0.0
        || params.offset_x != 0.0
        || params.offset_y != 0.0
        || params.carrier_on != 0.0
}

#[allow(clippy::float_cmp)]
pub(crate) fn quad_uv(params: &LayerParams, mut ndc: [f32; 2]) -> [f32; 2] {
    if params.carrier_on != 0.0 {
        // Without an area it covers no pixel.
        #[allow(
            clippy::cast_possible_truncation,
            reason = "the renderer works in single precision"
        )]
        let back = uncarried(params.carrier, ndc.map(f64::from))
            .map_or([f32::MAX; 2], |point| point.map(|side| side as f32));
        ndc = back;
    }
    let anchor = [params.anchor_x * 2.0 - 1.0, 1.0 - params.anchor_y * 2.0];
    let mut rel = [
        ndc[0] - anchor[0] - params.offset_x,
        ndc[1] - anchor[1] + params.offset_y,
    ];
    if params.rotation != 0.0 {
        let (sin_r, cos_r) = params.rotation.sin_cos();
        let rot = [rel[0], rel[1] * params.frame_aspect];
        rel = [
            rot[0] * cos_r - rot[1] * sin_r,
            (rot[0] * sin_r + rot[1] * cos_r) / params.frame_aspect,
        ];
    }
    let corner = [
        rel[0] / params.scale_x + anchor[0],
        rel[1] / params.scale_y + anchor[1],
    ];
    [f32::midpoint(corner[0], 1.0), (1.0 - corner[1]) * 0.5]
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn quad_covers_pixel(p: &LayerParams, size: [f32; 2], pixel: [usize; 2]) -> bool {
    let ndc = [
        (pixel[0] as f32 + 0.5) / size[0] * 2.0 - 1.0,
        1.0 - (pixel[1] as f32 + 0.5) / size[1] * 2.0,
    ];
    let uv = quad_uv(p, ndc);
    uv[0] >= 0.0 && uv[0] <= 1.0 && uv[1] >= 0.0 && uv[1] <= 1.0
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn transition_covers_pixel(p: &LayerParams, size: [f32; 2], pixel: [usize; 2]) -> bool {
    if p.coverage_on <= 0.5 {
        return true;
    }
    let axis = usize::from(p.coverage_axis > 0.5);
    let centre = pixel[axis] as f64 + 0.5;
    let below = centre < f64::from(p.coverage_edge) * f64::from(size[axis]);
    below == (p.coverage_on < 1.5)
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(crate) fn sample_rgba_bilinear(src: &[u8], w: u32, h: u32, uv: [f32; 2]) -> [u8; 4] {
    if w == 0 || h == 0 || src.len() < (w as usize * h as usize * 4) {
        return [0; 4];
    }
    let fx = (uv[0] * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (uv[1] * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w as usize - 1);
    let y1 = (y0 + 1).min(h as usize - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let stride = w as usize;
    let mut out = [0_u8; 4];
    for c in 0..4 {
        let p00 = f32::from(src[(y0 * stride + x0) * 4 + c]);
        let p10 = f32::from(src[(y0 * stride + x1) * 4 + c]);
        let p01 = f32::from(src[(y1 * stride + x0) * 4 + c]);
        let p11 = f32::from(src[(y1 * stride + x1) * 4 + c]);
        let top = p00 + (p10 - p00) * tx;
        let bot = p01 + (p11 - p01) * tx;
        out[c] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// Decode a single verified still-image stream (PNG/JPEG/etc.) into RGBA8.
pub(crate) fn decode_still_image_rgba8(
    reader: Box<dyn ReviewReadSeek>,
    cancellation: &ExportCancellation,
) -> Result<(u32, u32, Arc<Vec<u8>>), MediaError> {
    if cancellation.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    crate::quiet_ffmpeg_log();
    let io = ffmpeg::format::context::StreamIo::from_read_seek(reader).map_err(backend)?;
    let cancel = cancellation.clone();
    let mut input = ffmpeg::format::input_from_stream_with_interrupt(io, None, None, move || {
        cancel.is_cancelled()
    })
    .map_err(backend)?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| MediaError::Backend("pinned card image has no video stream".into()))?;
    let stream_index = stream.index();
    let time_base = stream.time_base();
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .and_then(|context| context.decoder().video())
        .map_err(backend)?;

    let mut frame = ffmpeg::frame::Video::empty();
    let mut got_frame = false;
    let mut eof_sent = false;
    loop {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        match decoder.receive_frame(&mut frame) {
            Ok(()) => {
                got_frame = true;
                break;
            }
            Err(ffmpeg::Error::Eof) => break,
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                if eof_sent {
                    break;
                }
                let mut packet = ffmpeg::Packet::empty();
                match packet.read(&mut input) {
                    Ok(()) if packet.stream() == stream_index => {
                        decoder.send_packet(&packet).map_err(backend)?;
                    }
                    Ok(()) => {}
                    Err(ffmpeg::Error::Eof) => {
                        decoder.send_eof().map_err(backend)?;
                        eof_sent = true;
                    }
                    Err(error) => return Err(backend(error)),
                }
            }
            Err(error) => return Err(backend(error)),
        }
    }
    if !got_frame {
        return Err(MediaError::Backend(
            "pinned card image decoded zero frames".into(),
        ));
    }
    let width = frame.width();
    let height = frame.height();
    let mut description = color_description_from_decoder(&decoder, Some(frame.format()));
    let is_rgb = is_rgb_pixel(frame.format());
    if is_rgb {
        description.matrix = ColorMatrix::Rgb;
        description.range = ColorRange::Full;
    }
    let mut graph = managed_filter_graph(
        Path::new("card"),
        &decoder,
        time_base,
        width,
        height,
        &description,
    )?;
    let mut rgba8 = Vec::new();
    let mut filter_pts = 0_i64;
    scale_frame_to_rgba8(&mut graph, frame, &mut filter_pts, is_rgb, &mut rgba8)?;
    Ok((width, height, Arc::new(rgba8)))
}

fn is_rgb_pixel(pixel: ffmpeg::format::Pixel) -> bool {
    pixel
        .descriptor()
        .is_some_and(|desc| desc.name().contains("rgb") || desc.name().contains("bgr"))
}

pub(crate) struct DecodedReviewVideoFrame<'a> {
    pub(crate) frame_index: u64,
    pub(crate) pts: i64,
    pub(crate) dimensions: (u32, u32),
    pub(crate) rgba8: &'a [u8],
}

pub(crate) struct DecodedReviewVideoFrame64<'a> {
    pub(crate) frame_index: u64,
    pub(crate) pts: i64,
    pub(crate) dimensions: (u32, u32),
    pub(crate) rgba64le: &'a [u8],
    pub(crate) full_u16_range: bool,
}

/// Bounded streaming/seekable decoder over a verified review artifact [`File`].
/// Keeps at most one converted frame resident in memory.
pub(crate) struct ReviewArtifactVideoDecoder {
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::decoder::Video,
    stream_index: usize,
    stream_time_base: ffmpeg::Rational,
    target_size: (u32, u32),
    graph: Option<(ffmpeg::filter::Graph, bool)>,
    filter_pts: i64,
    next_index: u64,
    eof_sent: bool,
    eof_reached: bool,
    rgba8: Vec<u8>,
    rgba64le: Vec<u8>,
    frames_decoded: u64,
    seeks_performed: u64,
}

impl ReviewArtifactVideoDecoder {
    pub(crate) fn open(
        file: File,
        timing: &ReviewOutputTiming,
        target_size: (u32, u32),
        cancellation: &ExportCancellation,
    ) -> Result<Self, MediaError> {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        crate::quiet_ffmpeg_log();
        if ffmpeg::codec::version() != timing.decoder_version {
            return Err(MediaError::Backend(format!(
                "review decoder version {} does not match recorded {}",
                ffmpeg::codec::version(),
                timing.decoder_version
            )));
        }
        let io = ffmpeg::format::context::StreamIo::from_read_seek(file).map_err(backend)?;
        let cancel = cancellation.clone();
        let input = ffmpeg::format::input_from_stream_with_interrupt(
            io,
            Some("review.mp4"),
            None,
            move || cancel.is_cancelled(),
        )
        .map_err(backend)?;
        let stream = input
            .streams()
            .find(|s| s.index() == timing.video.index)
            .ok_or_else(|| {
                MediaError::Backend("recorded review video stream index missing".into())
            })?;
        let time_base = stream.time_base();
        if (time_base.numerator(), time_base.denominator()) != timing.video.time_base {
            return Err(MediaError::Backend(
                "review video stream time base changed".into(),
            ));
        }
        let decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
            .and_then(|context| context.decoder().video())
            .map_err(backend)?;
        let codec_name = decoder
            .codec()
            .map(|c| c.name().to_owned())
            .ok_or_else(|| MediaError::Backend("review video decoder unavailable".into()))?;
        if codec_name != timing.video.decoder {
            return Err(MediaError::Backend(format!(
                "review video decoder {codec_name} does not match recorded {}",
                timing.video.decoder
            )));
        }
        Ok(Self {
            input,
            decoder,
            stream_index: timing.video.index,
            stream_time_base: time_base,
            target_size,
            graph: None,
            filter_pts: 0,
            next_index: 0,
            eof_sent: false,
            eof_reached: false,
            rgba8: Vec::new(),
            rgba64le: Vec::new(),
            frames_decoded: 0,
            seeks_performed: 0,
        })
    }

    pub(crate) const fn next_frame_index(&self) -> u64 {
        self.next_index
    }

    pub(crate) const fn frames_decoded(&self) -> u64 {
        self.frames_decoded
    }

    pub(crate) const fn seeks_performed(&self) -> u64 {
        self.seeks_performed
    }

    /// Seek to the keyframe at or before `target_frame` using the recorded PTS grid.
    pub(crate) fn seek_to_frame(
        &mut self,
        target_frame: u64,
        timing: &ReviewOutputTiming,
        cancellation: &ExportCancellation,
    ) -> Result<(), MediaError> {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let target_pts = expected_frame_pts(timing, target_frame).ok_or_else(|| {
            MediaError::Backend(
                "cannot seek review artifact without valid recorded PTS step".into(),
            )
        })?;
        let tb_num = i128::from(self.stream_time_base.numerator());
        let tb_den = i128::from(self.stream_time_base.denominator());
        if tb_num <= 0 || tb_den <= 0 {
            return Err(MediaError::Backend(
                "review video stream time base is invalid".into(),
            ));
        }
        let global_us = i64::try_from(
            (i128::from(target_pts)
                .saturating_mul(1_000_000)
                .saturating_mul(tb_num))
                / tb_den,
        )
        .unwrap_or(i64::MAX);
        self.input.seek(global_us, ..global_us).map_err(|error| {
            if cancellation.is_cancelled() {
                MediaError::Cancelled
            } else {
                backend(error)
            }
        })?;
        self.decoder.flush();
        self.eof_sent = false;
        self.eof_reached = false;
        self.seeks_performed = self.seeks_performed.saturating_add(1);
        Ok(())
    }

    /// Seek back to stream start (fallback if an open-GOP keyframe seek landed past target).
    pub(crate) fn seek_to_start(
        &mut self,
        cancellation: &ExportCancellation,
    ) -> Result<(), MediaError> {
        if cancellation.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        self.input.seek(0, ..0).map_err(|error| {
            if cancellation.is_cancelled() {
                MediaError::Cancelled
            } else {
                backend(error)
            }
        })?;
        self.decoder.flush();
        self.eof_sent = false;
        self.eof_reached = false;
        self.next_index = 0;
        self.seeks_performed = self.seeks_performed.saturating_add(1);
        Ok(())
    }

    /// Decode the next raw video frame, returning `(pts, dimensions, frame)` without running swscale.
    #[allow(clippy::type_complexity)]
    fn receive_next_raw(
        &mut self,
        cancellation: &ExportCancellation,
    ) -> Result<Option<(i64, (u32, u32), ffmpeg::frame::Video)>, MediaError> {
        if self.eof_reached {
            return Ok(None);
        }
        let mut decoded = ffmpeg::frame::Video::empty();
        loop {
            if cancellation.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            match self.decoder.receive_frame(&mut decoded) {
                Ok(()) => {
                    let pts = decoded
                        .pts()
                        .or_else(|| decoded.timestamp())
                        .ok_or_else(|| {
                            MediaError::Backend("decoded review frame missing PTS".into())
                        })?;
                    let dimensions = (decoded.width(), decoded.height());
                    self.frames_decoded = self.frames_decoded.saturating_add(1);
                    return Ok(Some((pts, dimensions, decoded)));
                }
                Err(ffmpeg::Error::Eof) => {
                    self.eof_reached = true;
                    return Ok(None);
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    if self.eof_sent {
                        self.eof_reached = true;
                        return Ok(None);
                    }
                    let mut packet = ffmpeg::Packet::empty();
                    match packet.read(&mut self.input) {
                        Ok(()) if packet.stream() == self.stream_index => {
                            self.decoder.send_packet(&packet).map_err(backend)?;
                        }
                        Ok(()) => {}
                        Err(ffmpeg::Error::Eof) => {
                            self.decoder.send_eof().map_err(backend)?;
                            self.eof_sent = true;
                        }
                        Err(error) => {
                            if cancellation.is_cancelled() {
                                return Err(MediaError::Cancelled);
                            }
                            return Err(backend(error));
                        }
                    }
                }
                Err(error) => {
                    if cancellation.is_cancelled() {
                        return Err(MediaError::Cancelled);
                    }
                    return Err(backend(error));
                }
            }
        }
    }

    fn ensure_graph(&mut self, pixel: ffmpeg::format::Pixel) -> Result<(), MediaError> {
        if self.graph.is_none() {
            let mut description = color_description_from_decoder(&self.decoder, Some(pixel));
            let is_rgb = is_rgb_pixel(pixel);
            if is_rgb {
                description.matrix = ColorMatrix::Rgb;
                description.range = ColorRange::Full;
            } else if matches!(description.range, ColorRange::Unknown) {
                description.range = ColorRange::Limited;
            }
            let graph = managed_filter_graph(
                Path::new("review.mp4"),
                &self.decoder,
                self.stream_time_base,
                self.target_size.0,
                self.target_size.1,
                &description,
            )?;
            self.graph = Some((graph, is_rgb));
        }
        Ok(())
    }

    fn next_frame_rgba64(
        &mut self,
        convert_rgba64: bool,
        signal: &signal::Signal,
        cancellation: &ExportCancellation,
    ) -> Result<Option<DecodedReviewVideoFrame64<'_>>, MediaError> {
        let Some((pts, dimensions, decoded)) = self.receive_next_raw(cancellation)? else {
            return Ok(None);
        };
        signal.check(&self.decoder, decoded.format())?;
        let frame_index = self.next_index;
        self.next_index = self.next_index.saturating_add(1);
        let mut full_u16_range = false;
        if convert_rgba64 {
            self.ensure_graph(decoded.format())?;
            let (graph, is_rgb) = self.graph.as_mut().expect("initialized graph");
            full_u16_range = *is_rgb;
            scale_frame_to_rgba64le(graph, decoded, &mut self.filter_pts, &mut self.rgba64le)?;
        }
        Ok(Some(DecodedReviewVideoFrame64 {
            frame_index,
            pts,
            dimensions,
            rgba64le: &self.rgba64le,
            full_u16_range,
        }))
    }

    /// Decode the next frame after a seek, deriving its exact `frame_index` from `timing`'s PTS
    /// grid and converting to RGBA8 only when `should_convert(frame_index)` is true.
    pub(crate) fn next_frame_by_pts(
        &mut self,
        timing: &ReviewOutputTiming,
        should_convert: impl FnOnce(u64) -> bool,
        cancellation: &ExportCancellation,
    ) -> Result<Option<DecodedReviewVideoFrame<'_>>, MediaError> {
        let step = timing.video_pts_step.filter(|&s| s > 0).ok_or_else(|| {
            MediaError::Backend("recorded video frame PTS step is unknown or non-positive".into())
        })?;
        let Some((pts, dimensions, decoded)) = self.receive_next_raw(cancellation)? else {
            return Ok(None);
        };
        let delta = pts
            .checked_sub(timing.video_first_pts)
            .ok_or_else(|| MediaError::Backend("decoded review frame PTS underflow".into()))?;
        if delta < 0 || delta % step != 0 {
            return Err(MediaError::Backend(format!(
                "decoded review frame PTS {pts} is off recorded grid (first={}, step={step})",
                timing.video_first_pts
            )));
        }
        let frame_index = u64::try_from(delta / step)
            .map_err(|_| MediaError::Backend("decoded review frame index overflow".into()))?;
        self.next_index = frame_index.saturating_add(1);
        if should_convert(frame_index) {
            self.ensure_graph(decoded.format())?;
            let (graph, is_rgb) = self.graph.as_mut().expect("initialized graph");
            scale_frame_to_rgba8(
                graph,
                decoded,
                &mut self.filter_pts,
                *is_rgb,
                &mut self.rgba8,
            )?;
        }
        Ok(Some(DecodedReviewVideoFrame {
            frame_index,
            pts,
            dimensions,
            rgba8: &self.rgba8,
        }))
    }
}

fn scale_frame_to_rgba64le(
    graph: &mut ffmpeg::filter::Graph,
    mut frame: ffmpeg::frame::Video,
    filter_pts: &mut i64,
    out_rgba64le: &mut Vec<u8>,
) -> Result<(), MediaError> {
    *filter_pts = filter_pts.saturating_add(1);
    frame.set_pts(Some(*filter_pts));
    {
        let mut source = graph
            .get("source")
            .ok_or_else(|| MediaError::Backend("review filter source disappeared".into()))?;
        source.source().add(&frame).map_err(backend)?;
    }
    let mut converted = ffmpeg::frame::Video::empty();
    {
        let mut sink = graph
            .get("sink")
            .ok_or_else(|| MediaError::Backend("review filter sink disappeared".into()))?;
        sink.sink().frame(&mut converted).map_err(backend)?;
    }
    let width = converted.width() as usize;
    let height = converted.height() as usize;
    let row_bytes = width.saturating_mul(8);
    let stride = converted.stride(0);
    let data = converted.data(0);
    out_rgba64le.clear();
    out_rgba64le.reserve(row_bytes.saturating_mul(height));
    for row in 0..height {
        let start = row.saturating_mul(stride);
        let end = start.saturating_add(row_bytes);
        out_rgba64le.extend_from_slice(&data[start..end]);
    }
    Ok(())
}

#[allow(clippy::cast_possible_truncation)]
fn scale_frame_to_rgba8(
    graph: &mut ffmpeg::filter::Graph,
    mut frame: ffmpeg::frame::Video,
    filter_pts: &mut i64,
    full_u16_range: bool,
    out_rgba8: &mut Vec<u8>,
) -> Result<(), MediaError> {
    *filter_pts = filter_pts.saturating_add(1);
    frame.set_pts(Some(*filter_pts));
    {
        let mut source = graph
            .get("source")
            .ok_or_else(|| MediaError::Backend("review filter source disappeared".into()))?;
        source.source().add(&frame).map_err(backend)?;
    }
    let mut converted = ffmpeg::frame::Video::empty();
    {
        let mut sink = graph
            .get("sink")
            .ok_or_else(|| MediaError::Backend("review filter sink disappeared".into()))?;
        sink.sink().frame(&mut converted).map_err(backend)?;
    }
    let width = converted.width() as usize;
    let height = converted.height() as usize;
    let stride = converted.stride(0);
    let data = converted.data(0);
    out_rgba8.clear();
    out_rgba8.reserve(width.saturating_mul(height).saturating_mul(4));
    for row in 0..height {
        let start = row.saturating_mul(stride);
        let end = start.saturating_add(width.saturating_mul(8));
        for sample in data[start..end].as_chunks::<2>().0 {
            let v = u32::from(u16::from_le_bytes([sample[0], sample[1]]));
            let byte = if full_u16_range {
                ((v * 255 + 32_767) / 65_535).min(255) as u8
            } else {
                ((v + 128) >> 8).min(255) as u8
            };
            out_rgba8.push(byte);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
