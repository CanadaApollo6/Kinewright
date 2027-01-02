//! `FFmpeg` decode, frame caching, and cpal audio-master playback.

mod analysis;
mod audio;
mod builtin_looks;
mod cache;
mod clock;
mod codec_policy;
pub mod color_pipeline;
mod compositor;
mod conversion;
mod display;
pub use display::{DisplayConfig, DisplayFrame, DisplaySession, DisplayStatus, DisplayTiming};
pub mod cohere_v2;
mod decode;
mod derived;
mod derived_cache;
pub mod dialogue_cache;
mod dsp;
mod engine;
mod export;
mod frame;
mod locator;
mod loudness;
mod lut;
mod lut_store;
pub(crate) mod model;
#[cfg(any(test, feature = "test-util"))]
pub use model::fixture::{model_camera_fixture, model_fixture, model_screen_fixture};
pub use model::{ModelFrame, ModelStore};
mod managed_output;
pub mod nemo;
pub mod owned_io;
mod png_movie;
pub mod recognizer;
mod unscoped;

/// The existing SDR renderer's explicit white-point assumption for a source.
#[must_use]
pub fn source_profile_assumption(
    description: &kinewright_core::ColorDescription,
) -> Option<kinewright_core::ColorSourceProfileAssumption> {
    render::d65_assumption(description)
}
mod preview;
mod render;
mod review_geometry;
mod room_tone_store;
#[cfg(test)]
mod s4_d13;
mod sched;
mod sha256;
mod shape;
#[cfg(test)]
mod shape_reference;
mod sound_match;
pub mod sound_profile;
pub mod spectral;
mod spectrum;
mod stats;
mod timeline;
mod timeline_matte;
mod title;
mod transcript;
// JA-1 S3 C5
mod review_output;
pub mod review_scan;
mod review_shot_bounds;
mod review_shots;
// JA-1 S5a C6
mod review_overlays;
mod review_stills;
mod verify;
pub use review_output::{ReviewOutputStream, ReviewOutputTiming, inspect_review_output};
pub use review_overlays::{
    MAX_OVERLAY_FINDINGS, MAX_OVERLAY_FRAME_SCAN, OVERLAY_DECODE_WINDOW_FRAMES,
    OverlayElementStatus, OverlayElementSummary, OverlayFinding, OverlayFindingKind,
    OverlayVerificationConfig, OverlayVerificationReport, ReviewReadSeek, verify_review_overlays,
};
pub use review_shots::{ShotOverlayRun, ShotPicture, ShotPictureRun, shot_picture_runs};
pub use review_stills::{
    DecodedReviewStill, DecodedReviewStillsPage, DroppedReviewStill, MAX_DROPPED_SAMPLES_RECORDED,
    MAX_REVIEW_STILLS, MAX_STILL_LONG_EDGE, MAX_STILL_PAGES_PER_ATTEMPT, MAX_STILL_PNG_BYTES,
    MAX_STILLS_PER_PAGE, MAX_UNCOVERED_REGIONS_RECORDED, OmittedReferenceOverlay,
    PlannedReviewStill, ReviewStillKind, ReviewStillPlan, ReviewStillPlanInput, ReviewStillReason,
    ReviewStillsConfig, UncoveredStillRegion, bounded_still_dimensions, decode_review_stills_page,
    plan_review_stills,
};
pub mod voice_isolation;
pub mod voice_note;
pub mod voice_take;
mod worker;

#[cfg(feature = "test-util")]
pub mod rehearsal_support;
/// Drive the shared probe with `FFmpeg` and no playback device.
///
/// # Errors
/// Returns a shared probe error, including typed cancellation.
#[cfg(feature = "test-util")]
pub fn probe_fixture_observed(
    path: &std::path::Path,
    observer: &dyn kinewright_core::ProbeObserver,
) -> Result<kinewright_core::MediaAsset, kinewright_core::MediaError> {
    crate::initialize_ffmpeg()?;
    crate::decode::probe_path_observed(path, kinewright_core::AssetId(1), observer)
}

#[cfg(any(test, feature = "test-util"))]
pub mod test_support;

/// CC7 §3's source generators. Gated exactly as [`test_support`] is, and for
/// the same reason: it depends on `test_support`'s `GeneratedMedia` and
/// `run_ffmpeg`, which are themselves behind this feature.
#[cfg(any(test, feature = "test-util"))]
pub mod cc7_sources;

/// AU6 §3's source generators, gated exactly as [`cc7_sources`] is and for the
/// same reason: every buffer is written through `test_support`'s
/// `GeneratedMedia`, which is itself behind this feature.
#[cfg(any(test, feature = "test-util"))]
pub mod au6_sources;

/// IN1 §3's source generators, gated exactly as [`cc7_sources`] is and for the
/// same reason (IN1 §3 rule 15): every fixture is encoded through
/// `test_support`'s `GeneratedMedia`, which is itself behind this feature, and
/// the agent's `tests/mcp_server.rs` reads the module across a crate boundary.
#[cfg(any(test, feature = "test-util"))]
pub mod in1_sources;

#[cfg(test)]
mod media_matrix_tests;

#[cfg(test)]
mod cc1_fixtures;

#[cfg(test)]
mod cc3_fixtures;

#[cfg(test)]
mod cc4_fixtures;

#[cfg(test)]
mod cc5_fixtures;

#[cfg(test)]
mod cc6_fixtures;

#[cfg(test)]
mod cc7_fixtures;

#[cfg(test)]
mod cc8_sdr;

/// AU5 §5.4's seam lanes. They live in `src/` rather than in
/// `tests/au5_fixtures.rs` for exactly AU5 §0 R62's reason and are recorded as
/// R100: the seam pin compares `export::mix_audio`'s samples against a
/// per-piece decode, and `mix_audio` is `pub(crate)` (export.rs:1078), behind
/// the `test-util` feature no default build enables (AU6 §12.1 item 9(b):
/// `test_support` is a `pub mod`, and the clause that said otherwise is gone).
#[cfg(test)]
mod au5b_fixtures;

/// AU6 §11's media gates and the audio programme's first fixture manifest.
/// In `src/` for A9/E9's reason: `mix_audio_stems` and `MixStems` are
/// `pub(crate)` (export.rs:999, :1099), so the stem-identity gates of §4(a)(5)
/// and §4(d)(1) are unreachable from `tests/`, and AU6 does not widen the
/// public surface to reach them.
#[cfg(test)]
mod au6_fixtures;

/// IN1 §3 rule 13's nine media gates. In `src/` for the reason every
/// `ccN_fixtures.rs` is: they drive `VideoDecoder::open_scaled_managed` and
/// `contextual_managed_decode_error`, which are `pub(crate)` seams, and IN1
/// widens no public surface to reach them.
#[cfg(test)]
mod in1_fixtures;

#[cfg(test)]
mod gpu_test_support;

/// MO1 Part B's render gates (R26–R29 + the §10 B-gates). In `src/` for the
/// reason every `ccN_fixtures.rs` is: the goldens drive `params_for`,
/// `FrameRenderer`, and the `pub(crate)` decode/probe seams, and MO1 widens
/// no public surface to reach them.
#[cfg(test)]
mod mo1_fixtures;

#[cfg(test)]
mod bl1_fixtures;
/// MO6: the built-in graphics in each frame shape.
#[cfg(test)]
mod built_in_graphics_fixtures;
#[cfg(test)]
mod mask_path_fixtures;
#[cfg(test)]
mod mask_window_fixtures;
/// MO2 R28: the preview benchmark behind gate 10 (budgeted as production).
#[cfg(test)]
mod mo2_bench;
/// MO2 Part B1's render gates (§13 gates 1–7 and pins). In `src/` for the
/// reason every `ccN_fixtures.rs` is: they drive `FrameRenderer` and the
/// `pub(crate)` compositor seams.
#[cfg(test)]
mod mo2_fixtures;
/// MO2 R15 / CC8 G2: the `Normal` identity corpus, shared verbatim with the
/// pre-MO2 tree that recorded its baselines.
#[cfg(test)]
mod mo2_identity_corpus;
/// MO2 §13 gate 10: the floors, the ledger ceilings and their controls.
#[cfg(test)]
mod mo2_perf_fixtures;
/// MO3: a composite shot's picture and sound equal its flat layers'.
#[cfg(test)]
mod mo3_fixtures;
#[cfg(test)]
mod mo3_sound_fixtures;
/// MO4: a clip whose speed changes shows the frames its curve names.
#[cfg(test)]
mod mo4_fixtures;
#[cfg(test)]
mod mo5_fixtures;
#[cfg(test)]
mod mo9_fixtures;
/// Generated cameras at one event, and cutting between them from sync to
/// rendered picture.
#[cfg(test)]
mod multicam_fixtures;
#[cfg(test)]
mod multicam_tests;
/// Layers that follow others, against the CPU reference.
#[cfg(test)]
mod parenting_fixtures;
#[cfg(test)]
mod paste_fixtures;
/// PF1 W-0/W-1: the shared performance workloads (MO2 R28's and PF1's).
#[cfg(test)]
mod perf_fixtures;
#[cfg(test)]
mod pf1_clock;
/// PF1 G18: the export lane.
#[cfg(test)]
mod pf1_export_lane;
/// PF1 S0: the playback measurement harness (P-play, P-seek, P-rss), its
/// V-4 consumer metrics, `process_memory()` and the Q-3 controls.
#[cfg(test)]
mod pf1_harness;
/// PF1 S2c C-4: the S-2 fixtures, the seek-path oracle and the continuation
/// witnesses (the integration point is `pf1_s2c_witness::TargetPath`).
#[cfg(test)]
mod pf1_s2c_fixtures;
#[cfg(test)]
mod pf1_s2c_witness;
#[cfg(test)]
mod picture_fixtures;
#[cfg(test)]
mod png_movie_tests;
#[cfg(test)]
mod project_format_fixtures;
#[cfg(test)]
mod project_format_layout;
#[cfg(test)]
mod screen_key_fixtures;
mod still_orientation;

use ffmpeg_next as ffmpeg;
use kinewright_core::MediaError;

pub use analysis::{MAX_THUMBNAIL_BYTES, MAX_THUMBNAIL_FILES, MAX_WAVEFORM_PEAKS};
pub use audio::{
    REVIEW_AUDIO_RATE, ReviewAudioSpan, decode_audio_range, decoded_audio_frames,
    hum_removal_magnitude_db, parametric_eq_magnitude_db, review_audio_spans,
    review_shot_audio_spans,
};
pub use builtin_looks::{
    BUILTIN_IDENTITY_SIZE, BUILTIN_LOOK_DOMAIN_MAX, BUILTIN_LOOK_DOMAIN_MIN, BUILTIN_LOOK_SHA256,
    BUILTIN_LOOK_SIZE, BuiltinLook,
};
pub use cache::select_frame_for_position;
pub use clock::{frame_to_samples, frames_covering_samples, samples_to_frame};
pub use compositor::{
    COMPOSITOR_LEGACY_LUT_SLOT, COMPOSITOR_LUT_ATLAS_SLOTS, COMPOSITOR_LUT_SLOTS_PER_LAYER,
    COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE,
    COMPOSITOR_REQUIRED_STORAGE_BUFFERS_PER_SHADER_STAGE, COMPOSITOR_REQUIRED_TEXTURE_DIMENSION_3D,
    Compositor, CompositorLayer, DeliveryFrame, GpuContext, GpuLedger, LayerMode, LayerRole,
    MatteRenderTarget, compositor_required_limits,
};
pub use derived::{
    BeatDetectionConfig, DEFAULT_BEAT_MINIMUM_INTERVAL_MILLISECONDS,
    DEFAULT_BEAT_WINDOW_MILLISECONDS, DEFAULT_MINIMUM_SILENCE_FRAMES,
    DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS, DEFAULT_SCENE_PROXY_WIDTH,
    DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS, DEFAULT_SILENCE_WINDOW_MILLISECONDS,
    DerivedAnalysisConfig, SceneDetectionConfig, SilenceDetectionConfig,
};
#[cfg(any(test, feature = "test-util"))]
pub use engine::{AgentLaneHold, PreviewDecodeHold};
pub use engine::{
    ComparisonPlayer, ComparisonSide, ComparisonSource, FfmpegMediaEngine, ModelPartPick,
    PreparedComparison, SessionMedia, SpectralAudio,
};
pub use export::{
    NORMALIZATION_MAXIMUM_GAIN_HUNDREDTHS, NORMALIZATION_MINIMUM_GAIN_HUNDREDTHS, OwnedExport,
    OwnedExportCleanup, OwnedExportCommitGate, OwnedExportError, OwnedExportReceipt,
    OwnedExportTarget, check_transparent_export_folder, legacy_programme_light_matches,
};
pub use kinewright_core::{
    LutAvailabilityKind, LutAvailabilityStatus, MediaAvailabilityKind, MediaAvailabilityStatus,
    MediaCacheClearResult, MediaCacheFamily, MediaCacheFamilyStatus, MediaCacheInventory,
    ThumbnailFrame, ThumbnailKey, VisualAssetResult, VisualRequestKind, WaveformData, WaveformPeak,
};
pub use loudness::{LOUDNESS_GATING_BLOCK_FRAMES, LoudnessMeter, measure_loudness};
pub use lut::{
    CubeLut, LutParseError, LutParseErrorCode, MAX_CUBE_SIZE, MIN_CUBE_SIZE, parse_cube_lut,
    parse_cube_lut_bytes, parse_cube_lut_typed,
};
pub use lut_store::{
    LUT_MAX_FILE_BYTES, LUT_STORE_LUTS_DIRECTORY, LUT_STORE_SUFFIX, LutAssetImport, LutLibrary,
    LutStore, LutStoreError, LutStoreErrorCode, metadata_mismatch,
};
pub use png_movie::mux_png_movie;
pub use render::{monitor_resolution, thumbnail_resolution, validate_managed_context};
pub use review_geometry::{
    OverlayGeometry, layer_coordinates_at, project_text_box, project_text_boxes,
    review_layer_can_disturb_below, review_layer_can_reshape_below, review_layer_disturbs_below_at,
    review_layer_reshapes_below_at, review_overlay_geometry,
};
pub use room_tone_store::{
    ROOM_TONE_ASSET_FRAMES_PER_SECOND, ROOM_TONE_CHANNELS, ROOM_TONE_MAX_CAPTURE_MILLISECONDS,
    ROOM_TONE_MAX_FILE_BYTES, ROOM_TONE_MINIMUM_CAPTURE_MILLISECONDS,
    ROOM_TONE_SAMPLE_FRAMES_PER_ASSET_FRAME, ROOM_TONE_SAMPLE_RATE, ROOM_TONE_STORE_DIRECTORY,
    RoomToneAvailabilityKind, RoomToneAvailabilityStatus, RoomToneCapture, RoomToneStore,
    RoomToneStoreError, RoomToneStoreErrorCode,
};
pub use sha256::{sha256_bytes, sha256_file, sha256_reader, source_fingerprint};
pub use timeline::{
    FrameAudioRun, TimelineAdjustmentLayer, TimelineAudioSegment, TimelineMatte,
    TimelineMattedLayer, TimelineModelLayer, TimelineModelScreen, TimelineParticleLayer,
    TimelineShapeLayer, TimelineSolidLayer, TimelineSource, TimelineTitleLayer, TimelineVideoLayer,
    TimelineVisualLayer, TransitionCoverage, TransitionRenderParams, enabled_clip_runs,
    timeline_audio_segments, timeline_audio_segments_with_origins, timeline_source_at,
    video_layers_at, visual_layers_at,
};
mod camera_match;
pub use camera_match::{match_model_camera, model_camera_grid};
mod carrier;
pub use carrier::Carrier;
mod data_dir;
pub use data_dir::{data_subdirectory, default_data_dir};
pub use transcript::{
    RecordingTiming, SpeechModelState, SpeechModels, StoredSourceTranscript,
    stored_source_transcript,
};
#[cfg(any(test, feature = "test-util"))]
pub use transcript::{
    TranscriptInferenceHold, provision_voice_model, test_store_source_transcript,
    test_store_voice_transcript,
};
pub use verify::{DELIVERY_REFERENCE_DENOMINATOR, EBU_R103_TOLERANCE_CODES_8BIT, NativePlaneFrame};

/// Initialize the linked `FFmpeg` libraries once for the current process.
///
/// # Errors
///
/// Returns a media error when `FFmpeg` initialization fails.
pub fn initialize_ffmpeg() -> Result<(), MediaError> {
    quiet_ffmpeg_log();
    ffmpeg::init().map_err(|error| MediaError::Backend(error.to_string()))
}

/// Transfer normalized points through the compositor's evaluated scale and rotation.
/// Crops, reframes, offsets and other effects require a richer visibility proof.
/// Unsupported geometry or any point outside either visible image returns `None`.
#[must_use]
pub fn map_feedback_geometry(
    original: &[kinewright_core::Effect],
    candidate: &[kinewright_core::Effect],
    raster: [u32; 2],
    points: &[[f64; 2]],
) -> Option<Vec<[f64; 2]>> {
    fn matrix(effects: &[kinewright_core::Effect], raster: [u32; 2]) -> Option<[f64; 6]> {
        if raster.contains(&0)
            || effects.iter().any(|effect| {
                effect.enabled
                    && (effect.name != "transform"
                        || ["x_percent", "y_percent", "x_basis_points", "y_basis_points"]
                            .iter()
                            .any(|name| {
                                effect
                                    .static_integer_parameter(name)
                                    .is_some_and(|value| value != 0)
                            }))
            })
        {
            return None;
        }
        let params = compositor::params_for(effects, timeline::TransitionRenderParams::default());
        let (sx, sy) = (f64::from(params.scale_x), f64::from(params.scale_y));
        let aspect = f64::from(raster[1]) / f64::from(raster[0]);
        let (sine, cosine) = f64::from(params.rotation).sin_cos();
        let (ax, ay) = (f64::from(params.anchor_x), f64::from(params.anchor_y));
        let (xx, xy, yx, yy) = (
            sx * cosine,
            -sy * sine * aspect,
            sx * sine / aspect,
            sy * cosine,
        );
        Some([
            xx,
            xy,
            ax - xx * ax - xy * ay,
            yx,
            yy,
            ay - yx * ax - yy * ay,
        ])
    }
    let old = matrix(original, raster)?;
    let new = matrix(candidate, raster)?;
    let determinant = old[0] * old[4] - old[1] * old[3];
    let new_determinant = new[0] * new[4] - new[1] * new[3];
    if determinant.abs() < 1e-12 || new_determinant.abs() < 1e-12 || points.len() > 512 {
        return None;
    }
    points
        .iter()
        .map(|&[x, y]| {
            let inside = |v: f64| v.is_finite() && (0.0..=1.0).contains(&v);
            if !inside(x) || !inside(y) {
                return None;
            }
            let (dx, dy) = (x - old[2], y - old[5]);
            let u = (old[4] * dx - old[1] * dy) / determinant;
            let v = (old[0] * dy - old[3] * dx) / determinant;
            let mapped = [
                new[0] * u + new[1] * v + new[2],
                new[3] * u + new[4] * v + new[5],
            ];
            (inside(u) && inside(v) && inside(mapped[0]) && inside(mapped[1])).then_some(mapped)
        })
        .collect()
}

/// Limit `FFmpeg`'s own logging to warnings and errors, once per process.
///
/// `FFmpeg` logs at info level by default, straight to the process's stderr:
/// libx264 alone prints its CPU capabilities, banner and encode statistics for
/// every export. Warnings stay visible, including swscale's "No accelerated
/// colorspace conversion found ..." (an `AV_LOG_WARNING` in `FFmpeg` 8). Nothing
/// calls `FFmpeg` without first opening an input or output, so the openers call
/// this; it is cheap after the first call.
pub(crate) fn quiet_ffmpeg_log() {
    static QUIET: std::sync::Once = std::sync::Once::new();
    QUIET.call_once(|| ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Warning));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_ffmpeg_initializes() {
        initialize_ffmpeg().expect("the linked FFmpeg libraries should initialize");
    }
}
