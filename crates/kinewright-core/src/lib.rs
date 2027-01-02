//! Pure project state, edit operations, history, and subsystem contracts.

mod attachment;
mod command;
mod operation_identity;
pub use attachment::{ActorIdentity, AttachmentState, CoreMutationRefusal};
mod audible;
pub use audible::{AudibleClockError, AudibleSpan, ExactMicros, audible_span};
mod agent;
mod angles;
/// AU6 §2's scenario authority: the five audio workflows' documents,
/// operations, budgets and pins.
///
/// **R26:** gated behind `test-util`, which no release build enables. This is
/// evaluation *data* — 2,555 lines of it — and every reader is a test, a
/// fixture module or the `kinewright-eval` harness. It used to compile into
/// the shipping binary because there was no gate to put it behind.
#[cfg(any(test, feature = "test-util"))]
pub mod au6_scenarios;
mod audio_qc;
mod audio_repair;
mod automation;
mod blender_scenes;
mod built_in_graphics;
mod captions;
/// CC7 §2's scenario authority. Gated exactly as [`au6_scenarios`] is and for
/// the same reason (R26); it set the ungated precedent AU6 followed.
#[cfg(any(test, feature = "test-util"))]
pub mod cc7_scenarios;
mod cc8_kernel;
mod clipboard;
mod color;
mod color_domain;
mod color_management;
mod color_qc;
mod composite;
mod corner_pin;
mod creator;
mod delivery;
pub mod dialogue;
mod editorial;
mod effect;
mod enabled_runs;
mod hdr_metadata;
mod import_record;
mod incident;
mod journal;
mod mask_motion;
mod mask_path;
mod mask_windows;
mod media;
mod model;
mod model_assets;
mod model_look;
mod motion_timing;
mod motion_track;
mod multicam;
mod operation;
pub mod output_review;
mod parenting;
mod particles;
pub mod perspective;
mod picture_effects;
mod project_format;
mod qa;
mod replay_budget;
mod sample_audio;
pub use sample_audio::{
    AUDIO_EDIT_RATE, AudioEdit, AudioSampleSpan, SampleAudio, SampleEnvelope, SampleGain,
    SourceAudioSettings, SpectralCorrection, frame_to_samples, frames_covering_samples,
    rescale_audio_sample,
};
mod scopes;
mod screen_key;
pub mod script_takes;
mod shape;
mod sound_match;
mod speed_line;
mod text_move;
mod time;
mod time_remap;
mod title;
mod title_drawing;
mod track_matte;
mod transcript_edit;
mod transition;
mod transparent_export;
pub mod undo;

pub use agent::{
    AgentDriver, AgentError, AgentEvent, AgentSession, AgentUsage, AuthenticationStatus, HarnessId,
    HarnessInfo, RuntimeRequest, RuntimeRequestBinding, RuntimeRequestKind, RuntimeResponse,
    RuntimeResponseControl, SessionConfig,
};
pub use angles::{
    Angle, AngleChange, AngleCut, AngleCutPlan, AngleError, AngleSwitch, AnglesAt, PictureTiming,
    angles_at, picture_timing, place_synced_set, plan_angle_cuts, plan_angle_switch,
};
#[cfg(any(test, feature = "test-util"))]
pub use au6_scenarios::{
    AU6_A_DUCK_KEYFRAMES, AU6_BUDGETS, AU6_C_LEARNED_PROFILE_TENTH_DB, AU6_E_DUCK_KEYFRAMES,
    AU6_EXPORT_JOBS, AU6_NEIGHBOUR_BUDGETS, AU6_QUESTIONS, AU6_SCENARIO_SPECS, AU6_SCENARIOS,
    AU6_SOURCE_BUDGETS, AU6_THRESHOLD_CONSTANTS, Au6Budget, Au6BudgetKind, Au6BusSpec, Au6ClipSpec,
    Au6ExportJob, Au6Neighbour, Au6PersonPath, Au6Scenario, Au6ScenarioSpec, Au6Speaker,
    Au6TrackRole, Au6TrackSpec, Au6Turn, Au6Unit, au6_b_fade_operations,
    au6_c_analytic_mean_band_tenth_db, au6_c_canonical_operations_with_room_tone,
    au6_c_declick_only_operations, au6_c_fill_operations, au6_c_gap_operations,
    au6_c_repair_operations, au6_canonical_operations, au6_d_angle_cut_operations,
    au6_d_sync_group, au6_export_settings, au6_profile_export_settings, au6_spec,
};
pub use audio_qc::{
    AUDIO_QC_CHANNEL_BALANCE_CLAMP_LU_HUNDREDTHS, AUDIO_QC_CHANNEL_IMBALANCE_LU_HUNDREDTHS,
    AUDIO_QC_CLIPPED_RUN_SAMPLES, AUDIO_QC_ENGINE, AUDIO_QC_SILENCE_DBFS_HUNDREDTHS,
    AUDIO_QC_SILENCE_INFO_MILLISECONDS, AUDIO_QC_SILENCE_WINDOW_MILLISECONDS, AudioChannelClipping,
    AudioClipping, AudioQcException, AudioQcMeasurements, AudioQcProvenance, AudioQcReport,
    AudioQcRequest, audio_qc_exceptions, audio_qc_technical_pass, delivery_audio_exceptions,
    loudness_target_exceptions,
};
pub use audio_repair::{
    AUDIO_REPAIR_ENGINE, AudioRepairMeasurements, AudioRepairProvenance, AudioRepairReport,
    AudioRepairRequest, HUM_GOERTZEL_BLOCK_FRAMES, HUM_HARMONICS, REPAIR_CLICK_DENSITY_PER_MINUTE,
    REPAIR_HUM_EXCESS_HUNDREDTHS, REPAIR_LOW_SNR_HUNDREDTHS, REPAIR_MINIMUM_WINDOWS,
    REPAIR_WINDOW_MILLISECONDS, audio_repair_exceptions, hum_excess_hundredths, hum_shoulder_hertz,
};
pub use automation::{
    AutomationCurve, AutomationCurveError, CURVE_SCALE, HoldStep, Keyframe, KeyframeInterpolation,
    MAX_KEY_FRAME_OFFSET, PROVEN_VALUE_BOUND, clamp_project_curve, ease_kernel, rebase_clip_curve,
    rebase_clip_curve_keep_outside, shift_keys_keep_outside, value_at_keys,
};
pub use built_in_graphics::{BuiltGraphic, BuiltInGraphic, GraphicField, GraphicValue};
pub use captions::{
    CaptionCue, CaptionMotion, CaptionPlanError, animated_caption_operations,
    animated_caption_operations_at, authored_caption_cues, caption_cues, caption_title_operations,
    dedup_timeline_words, srt, vtt,
};
#[cfg(any(test, feature = "test-util"))]
pub use cc7_scenarios::{
    CC7_A_OPERATIONS, CC7_B1_OPERATIONS, CC7_B2_OPERATIONS, CC7_C_OPERATIONS, CC7_D_OPERATIONS,
    CC7_D2_OPERATIONS, CC7_E_OPERATIONS, CC7_F_OPERATIONS, CC7_SCENARIO_SPECS, CC7_SCENARIOS,
    Cc7Camera, Cc7CameraTransform, Cc7Clip, Cc7MatchProposal, Cc7Operation, Cc7Patch,
    Cc7PersonPath, Cc7PixelRect, Cc7Scenario, Cc7ScenarioSpec, Cc7Source,
    cc7_analytic_square_centre_basis_points, cc7_analytic_square_top_left,
    cc7_b1_canonical_operations, cc7_camera_code, cc7_camera_patch_codes, cc7_camera_transform,
    cc7_canonical_operations, cc7_d2_canonical_operations, cc7_decode_display709, cc7_encode_bt709,
    cc7_grade709_decode, cc7_log_encode_code, cc7_log_inverse_display,
    cc7_lut_backed_canonical_operations, cc7_spec, cc7_tracking_sample_frames,
};
/// CC8 S1 numeric kernel: f32 production entry points for the S3 renderer plus
/// the f64 `reference` conformance path (App. N) for the conformance suites.
pub use cc8_kernel::{
    BT709_TO_BT2020, BT709_TO_BT2020_F64, BT2020_TO_BT709, BT2020_TO_BT709_F64, Cc8KernelError,
    CompressDest, EetfOutput, GamutOutput, HlgOutput, apply_matrix, display_to_scene,
    eetf_to_target, gamut_compress, hlg_gamma, hlg_inverse_oetf, hlg_oetf, hlg_output, pq_eotf,
    pq_oetf, reference, s_white, scene_to_display, scene_to_working,
};
pub use clipboard::{CopiedClips, PasteError, PastePlan};
pub use color::{
    COLOR_CONFIDENCE_MAX_BASIS_POINTS, ColorBitDepth, ColorContext, ColorDescription, ColorMatrix,
    ColorPipelineState, ColorPrimaries, ColorProvenance, ColorRange, ColorSourceError,
    ColorSourceProfile, ColorSourceProfileAssumption, ColorTransfer, ColorWhitePoint,
    classify_source, classify_source_with_assumption, normative_d65_assumption,
};
pub use color_management::{
    ColorManagement, DeliveryLane, Insertion, IntentId, IntentParams, OutputTarget, ResolvedSource,
    SourceInterpretation, VersionedIntent, WorkingReference, WorkingSpace,
};
pub use color_qc::{
    BT709_CB_DENOMINATOR, BT709_CR_DENOMINATOR, BT709_KB, BT709_KR, COLOR_QC_ENGINE,
    ChannelRangeExcursion, ColorGamutReport, ColorNodeQcContribution, ColorQcCheck, ColorQcError,
    ColorQcException, ColorQcNodeContributions, ColorQcProvenance, ColorQcRegion, ColorQcReport,
    ColorQcRequest, ColorRangeReport, GAMUT_DEFINITION, MAX_QC_NODE_CONTRIBUTIONS,
    MatteRegionScope, NODE_ATTRIBUTION_REMOVED, PlaneLegalExcursion,
    QC_GAMUT_EXCEPTION_BASIS_POINTS, QC_RANGE_EXCEPTION_BASIS_POINTS,
    SKIN_BAND_CENTER_CENTIDEGREES, SKIN_BAND_EXCEPTION_BASIS_POINTS,
    SKIN_BAND_HALF_WIDTH_CENTIDEGREES, SKIN_DIAGNOSTIC_BOUNDARY, SKIN_MAX_SPREAD_CENTIDEGREES,
    SKIN_MIN_CHROMA_MILLIONTHS, SKIN_PATCH_HUE_CENTIDEGREES, SkinDiagnostics,
    YCBCR_CHROMA_LEGAL_HIGH, YCBCR_CHROMA_OFFSET, YCBCR_CHROMA_SPAN, YCBCR_LUMA_LEGAL_HIGH,
    YCBCR_LUMA_OFFSET, YCBCR_LUMA_SPAN, YCbCrLegalReport, YCbCrLegalSource,
    attach_node_contributions, bt709_limited_ycbcr, encode_bt709_delivery, hdr as hdr_qc,
    measure_color_qc, nodes, validate_node_budget,
};
pub use command::{
    Command, CommandToken, CoreDisconnected, Event, Query, QueryResult, TimelineRevision,
};
pub use corner_pin::{PIN_IDENTITY, PIN_NAMES, PIN_UNIT, corner_pin, pin_matrix};
pub use creator::{
    BeatMontageAnchorRepair, BeatMontageCadenceContract, BeatMontageCadenceSummary,
    BeatMontageCutAnchor, BeatMontagePlan, BeatMontageSelect, BeatMontageShot, BeatPacingPlan,
    BeatPacingPoint, CreatorPlanError, MUSIC_STRUCTURE_DEFAULT_METER_BEATS,
    MUSIC_STRUCTURE_DEFAULT_PHRASE_BARS, MUSIC_STRUCTURE_MAX_METER_BEATS,
    MUSIC_STRUCTURE_MAX_PHRASE_BARS, MusicBeatAnchor, MusicDurationFit, MusicEndAnchor,
    MusicEndAnchorEvidence, MusicEndBeatAlignment, MusicFitPlan, MusicFitStrategy,
    MusicPlaybackMode, MusicRepeatMode, MusicStructureAnalysis, MusicStructureCandidate,
    MusicStructureParameters, MusicStructureRole, TimelineBeatAnalysisState, beat_montage_plan,
    beat_montage_plan_near_anchors, beat_montage_plan_near_anchors_with_report,
    beat_montage_plan_with_anchors, beat_pacing_plan, music_fit_plan,
    music_fit_plan_with_end_anchor, music_structure_analysis, validate_beat_montage_cadence,
    validate_beat_montage_plan_cadence,
};
pub use delivery::{
    DECODED_RANGE_EXCEPTION_BASIS_POINTS, DELIVERY_BIT_DEPTH_ALLOWED, DELIVERY_LUMA_MAX_CODE_8BIT,
    DELIVERY_LUMA_MAX_CODE_10BIT, DELIVERY_LUMA_MEAN_CODE_8BIT_MILLIONTHS,
    DELIVERY_LUMA_MEAN_CODE_10BIT_MILLIONTHS, DELIVERY_LUMA_P99_CODE_8BIT_MILLIONTHS,
    DELIVERY_LUMA_P99_CODE_10BIT_MILLIONTHS, DELIVERY_PSNR_FLOOR_DB_HUNDREDTHS_8BIT,
    DELIVERY_PSNR_FLOOR_DB_HUNDREDTHS_10BIT, DELIVERY_RGB_EXTREMES_NOTE,
    DELIVERY_RGB_MEAN_CODE_8BIT_MILLIONTHS, DELIVERY_RGB_MEAN_CODE_10BIT_MILLIONTHS,
    DELIVERY_VERIFICATION_FRAME_COUNT, DELIVERY_VERIFICATION_MAX_FRAMES, DeliveryAspect,
    DeliveryBudgets, DeliveryChannelDifference, DeliveryColorError, DeliveryColorMismatch,
    DeliveryComparison, DeliveryConformanceReport, DeliveryEncodeDepth, DeliveryProfile,
    DeliveryTagCheck, DeliveryTagNotRepresentable, DeliveryTagSource, DeliveryVariant,
    DeliveryVariantError, DeliveryVerification, DeliveryVerificationError,
    DeliveryVerificationRequest, EBU_R128_PROGRAMME_TARGET,
    H264_WHITE_POINT_NOT_REPRESENTABLE_REASON, LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS,
    LoudnessTarget, OUTPUT_REVIEW_DEFAULT_DELIVERY, ProgrammeLight, ProgrammeLightBinding,
    STREAMING_PLATFORM_TARGET, delivery_color_for_depth, delivery_color_mismatch,
    delivery_color_mismatches, delivery_conformance, delivery_conformance_for_settings,
    delivery_tag_check, document_for_delivery_profile, document_for_delivery_variant,
    output_review_default_settings,
};
pub use editorial::ThreePointMode;
pub use effect::{
    COLOR_CURVE_COORDINATE_MAX, COLOR_CURVE_COORDINATE_MIN, COLOR_CURVE_MAX_POINTS,
    COLOR_CURVE_MIN_POINTS, COLOR_CURVE_PARAMETER_COUNT, COLOR_CURVE_WHITE_BASIS_POINTS,
    COLOR_CURVES_DESCRIPTOR_PARAMETER_COUNT, COLOR_CURVES_PARAMETER_COUNT,
    COLOR_NODE_BYPASS_PARAMETER, COLOR_NODE_LIMIT_PER_LAYER, COLOR_WHEEL_GAIN_MAX_THOUSANDTHS,
    COLOR_WHEEL_GAIN_MIN_THOUSANDTHS, COLOR_WHEEL_GAMMA_MAX_THOUSANDTHS,
    COLOR_WHEEL_GAMMA_MIN_THOUSANDTHS, COLOR_WHEEL_LIFT_MAX_BASIS_POINTS,
    COLOR_WHEEL_LIFT_MIN_BASIS_POINTS, COLOR_WHEEL_UNITY_THOUSANDTHS,
    COLOR_WHEELS_DESCRIPTOR_PARAMETER_COUNT, CREATIVE_LOOK_DESCRIPTOR_PARAMETER_COUNT,
    ColorCurveChannel, ColorCurveOrderViolation, ColorNodeInactiveReason, ColorNodeKind,
    ColorStage, ColorStageOrderViolation, ColorWheelChannel, ColorWheelControl,
    ColorWheelControlSet, ColorWheelsParams, CurvePoints, EFFECT_DESCRIPTORS,
    EffectCompatibilityStage, EffectDescriptor, EffectParameterDescriptor, EffectUniform,
    LEGACY_DISPLAY_EFFECT_NAMES, LUT_ASSET_ID_PARAMETER, LUT_INPUT_ENCODING_PARAMETER,
    LUT_INPUT_ENCODING_TOKEN_MAX, LUT_MIX_BASIS_POINTS_MAX, LUT_MIX_PARAMETER,
    LUT_NODE_LIMIT_PER_LAYER, LutNodeParams, MANAGED_COLOR_NODE_NAMES,
    MATTE_CONTROL_PARAMETER_COUNT, MATTE_HUE_WIDTH_DISABLE_CENTIDEGREES, MATTE_LUMA_BAND,
    MATTE_MIX_BASIS_POINTS_MAX, MATTE_PARAMETER_COUNT, MATTE_SATURATION_BAND,
    MATTE_WINDOW_CENTER_MAX_BASIS_POINTS, MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
    MATTE_WINDOW_HALF_EXTENT_MAX_BASIS_POINTS, MATTE_WINDOW_HALF_EXTENT_MIN_BASIS_POINTS,
    MATTE_WINDOW_LIMIT, MATTE_WINDOW_PARAMETER_COUNT, MATTE_WINDOW_ROTATION_LIMIT_CENTIDEGREES,
    MatteParams, MatteQualifierParams, MatteWindowParams, NOISE_PROFILE_BAND_COUNT,
    NOISE_PROFILE_PARAMETER_NAMES, POST_PRIMARY_LUT_EFFECT_NAMES,
    PRIMARY_CORRECTION_DESCRIPTOR_PARAMETER_COUNT, PROFILE_BAND_NEUTRAL_TENTH_DB, ResolvedCurves,
    active_color_nodes, classify_color_node, color_curve_order_violation,
    color_curve_parameter_names, color_node_inactive_reason, color_stage_order_violation,
    effect_compatibility_stage, effect_descriptor, has_gain_computer, is_audio_effect,
    is_hold_only_matte_parameter, is_legacy_display_effect, is_lut_color_node,
    is_managed_color_node, is_matte_capable_color_node, is_matte_parameter,
    is_noise_profile_parameter, is_static_audio_parameter, lut_node_count, lut_node_may_be_active,
    managed_color_node_count, matte_capable, matte_parameter_names, matte_parameters,
    matte_window_parameter_names, matte_window_parameters, scale_to_frame_fit,
};
pub use hdr_metadata::{
    HdrMetadataKind, HdrMetadataRecord, HdrMetadataReport, HdrMetadataScope, HdrMetadataStatus,
};
pub use import_record::{
    DOCUMENT_MAX_IMPORT_RECORDS, Fidelity, IMPORT_RECORD_MAX_BYTES,
    IMPORT_RECORD_MAX_ESTIMATED_RANGES, IMPORT_RECORD_MAX_ROWS, ImportRecord, InterchangeFormat,
    LossBound, LossCode, LossRow, LossSite, MediaCounts, TRACK_NAME_MAX_BYTES,
};
pub use incident::{
    ColorFailureKind, ColorQcIncident, DeliveryColorIncident, DeliveryVerificationIncident,
    INVESTIGATOR_ALLOWLIST, INVESTIGATOR_EXPLANATION_CEILING_BYTES,
    INVESTIGATOR_MAX_PROPOSAL_OPERATIONS, Incident, IncidentCode, IncidentEvidence, IncidentId,
    IncidentLog, IncidentObservation, IncidentOutcome, IncidentProposal, IncidentRecord,
    IncidentResolver, IncidentSeverity, IncidentState, IncidentSubject, IncidentTelemetry,
    LabelIncident, MediaIncident, Observed, POLICY, PolicyClass, PolicyEntry, PolicyPredicate,
    RecordProposalError, RecoveryAction, RecoveryKind, RejectionIncident, RestoreReport,
    RunningInvestigation, STOPS, SUBJECT_NAME_CEILING_BYTES, SourceColorIncident, WriteReport,
    assume_rec709_operation, deterministic_recovery, explain_body, from_code, json_escaped_len,
    persisted_stop, policy_class, policy_recovery, rec709_compatible, recovery_description,
    should_flush, truncate_to_serialized_bytes,
};
pub use journal::JournalCommand;
pub use mask_motion::{
    MASK_MOTION_IDENTITY, MASK_MOTION_NAMES, MASK_MOTION_SCALE, has_mask_motion, mask_motion,
};
pub use mask_path::{
    MASK_PATH_COUNT_PARAMETER, MASK_PATH_KNOT_LIMIT, MASK_PATH_SHAPE_TOKEN,
    MASK_PATH_UNITS_PER_HALF_EXTENT, MASK_PATH_VERTEX_LIMIT, MaskPathKnot, mask_path,
    mask_path_parameter_names, mask_path_vertices,
};
pub use mask_windows::{
    MASK_COMBINE_PARAMETER, MASK_INVERT_PARAMETER, MASK_WINDOW_COUNT_PARAMETER,
    drop_unused_mask_windows, mask_window_conversion, mask_window_parameter_names,
    mask_window_reach, mask_windows, window_count_parameter,
};
pub use motion_track::{
    MotionCorrection, MotionFollower, MotionSample, MotionTarget, MotionTrack, TrackMotion,
};
pub use operation_identity::OperationIdentityEffect;
mod media_access;
#[cfg(feature = "test-util")]
pub use media_access::LegacyMediaWorkHold;
pub use media_access::{LegacyMediaGrant, LegacyMediaIdentity, LegacyMediaWork, MediaSourceOrigin};
mod refused_media;
pub use refused_media::RefusedMedia;

pub use blender_scenes::BlenderScene;
pub use composite::{
    COMPOSITE_CLIPS_MAX, COMPOSITE_DEPTH_MAX, COMPOSITE_LAYERS_MAX, COMPOSITE_NAME_MAX_BYTES,
    ClipSource, CompositeShot, MAIN_TIMELINE, OpenComposite, TEMPLATE_FIELD_NAME_MAX_BYTES,
    TEMPLATE_FIELDS_MAX, TemplateField, TemplateFields, Timeline,
};
pub use media::{
    AgentCancel, Analysis, AnalysisJobStatus, AnalysisKind, AnalysisPhase, AssetBeats,
    AssetSceneChanges, AssetSilences, AssetTranscript, AudioChain, AudioLoudness, BeatMarker,
    BeatStatus, BusLevels, ColorRenderLocation, DeliveryAudioVerification, Export,
    ExportAudioReport, ExportCancellation, ExportLutPreflightIssue, ExportLutPreflightReport,
    ExportMediaPreflightIssue, ExportMediaPreflightReport, ExportProgress, ExportReport,
    ExportSettings, FrameStamp, FrameTexture, HDR_WORKING_PROOF_ENCODING, InputTransformEvidence,
    InputTransformReport, LinearRgbaImage, LiveAudioChange, LoudnessSnapshot, LutAvailabilityKind,
    LutAvailabilityStatus, MATTE_COVERAGE_ENCODING, MATTE_COVERAGE_HISTOGRAM_BUCKETS,
    MATTE_COVERAGE_SCALE, MatteCoverageError, MatteCoverageStatistics, MatteProof, MatteProofError,
    MatteProofMetadata, MediaAvailabilityKind, MediaAvailabilityStatus, MediaCacheClearResult,
    MediaCacheFamily, MediaCacheFamilyStatus, MediaCacheInventory, MediaError, MediaEvent,
    MixLevelReport, MixLevelRequest, MixNoiseProfileRequest, MixPeaks, MixSpectrumPoint,
    MixSpectrumReport, MixSpectrumRequest, MixWindowLevelReport, MixWindowRequest, MonitorProof,
    MonitorProofMetadata, MonitorProofRenderKind, NodeDomainReport, NodeDomainStage,
    NoiseProfileReport, Playback, PlaybackState, PlaybackStats, PreviewFrame, ProbeEvent,
    ProbeObserver, ProgressSink, ReviewFormat, ReviewMedia, RgbaImage, SceneChange, SceneStatus,
    SilenceSpan, SilenceStatus, SourceColorRefusal, SpectrumBand, ThumbnailFrame, ThumbnailKey,
    TimelineBeat, TimelineSceneChange, TimelineSilenceSpan, TimelineTranscriptWord, TrackLevels,
    TranscriptStatus, TranscriptWord, VisualAssetResult, VisualRequestKind, WORKING_PROOF_ENCODING,
    WORKING_PROOF_STAGE, WaveformData, WaveformPeak, WorkingProof, WorkingProofMetadata,
    export_lut_preflight_with, export_media_preflight, matte_coverage_statistics,
};
pub use model::{
    AUDIO_BUS_GAIN_MAX, AUDIO_BUS_GAIN_MIN, AUDIO_MASTER_GAIN_MAX, AUDIO_MASTER_GAIN_MIN, AssetId,
    AudioBus, AudioBusId, AudioMaster, AudioMix, BinId, BlendMode, BlenderSceneId,
    CHAIN_LOOKAHEAD_MILLISECONDS, CLIP_GAIN_MAX, CLIP_GAIN_MIN, ChainLookahead, Clip, ClipContent,
    ClipId, CompositeId, Document, ENVELOPE_DISPLAY_MIN_TENTH_DB, Effect, EffectId, FreezeFrame,
    InvestigatorPreferences, LUT_ASSET_ID_MAX, LUT_SIZE_MAX, LUT_SIZE_MIN, LinkId, LutAsset,
    LutAssetId, LutAssetKind, LutAssetSource, MARKER_COLOR_TOKEN_COUNT, Marker, MarkerId,
    MediaAsset, MediaBin, MediaCatalog, MediaKind, MediaSourceFingerprint, ModelAssetId,
    PROJECT_FORMAT_MISMATCH, PROJECT_FORMAT_VERSION, PanLaw, ParamValue, RelinkCandidate,
    RemoteLocator, SolidColor, SourceSelect, StringOut, StringOutId, SyncGroup, SyncGroupId,
    SyncGroupMember, TRACK_AUTOMATION_PARAMETERS, TRACK_MIX_GAIN_MAX, TRACK_MIX_GAIN_MIN,
    TRACK_MIX_PAN_MAX, TRACK_MIX_PAN_MIN, Track, TrackId, TrackKind, TrackMix, Transition,
    chain_lookahead_milliseconds, deserialize_format_version, envelope_coalesce_key,
    project_format_version, sync_offset_limit, track_automation_coalesce_key, validate_lut_asset,
};
pub use model::{clip_support_fields, document_support_fields, operation_support_fields};
pub use model_assets::{
    MODEL_ASSET_ID_MAX, MODEL_BYTE_LIMIT, MODEL_TRIANGLE_LIMIT, ModelAsset, ModelCamera, ModelClip,
    ModelScreen, validate_model_asset,
};
pub use model_look::{
    MODEL_EFFECT, MODEL_FLOOR_EFFECT, MODEL_SHUTTER_EFFECT, ModelFloorLook, ModelLook,
    ModelShutterLook, model_effect,
};
pub use motion_timing::{MOTION_EFFECT_NAMES, MotionTiming, ProtectedFrames};
pub use multicam::{
    ReframeFocusBounds, SpeakerAngleAssignment, SpeakerMulticamCut, SpeakerMulticamError,
    SpeakerMulticamPlan, SpeakerMulticamSettings, SubjectCenterBasisPointSample,
    SubjectCenterSample, SubjectFocusBasisPointConstraint, SubjectReframeBasisPointPlan,
    SubjectReframeError, SubjectReframePlan, SubjectReframeSettings, plan_speaker_multicam,
    plan_subject_reframe, plan_subject_reframe_basis_points,
    plan_subject_reframe_basis_points_with_containment, stabilize_tracked_centres_basis_points,
};
pub use operation::{
    ApplyOp, BatchError, ClipMove, IncidentFamily, OpError, Operation, PastedClip, apply_batch,
    is_hold_only_parameter,
};
pub use parenting::{
    CarriedLayers, PARENT_DEPTH_MAX, ParentLink, ParentOffset, Parents, Placement,
    parents_taken_away, slipped_layers,
};
pub use particles::{PARTICLE_EFFECT, ParticleLook, ParticlePreset, particle_effect};
pub use perspective::MatchedCamera;
pub use picture_effects::{
    Blur, DROP_SHADOW_EFFECT_NAME, GAUSSIAN_BLUR_EFFECT_NAME, GLOW_EFFECT_NAME, Glow,
    PictureEffect, Shadow, is_picture_effect,
};
pub use project_format::{
    FormatCheck, PROJECT_MAX_FPS, PROJECT_SIDE_RANGE, PlacedLayer, SizeChange, check_format,
    frame_rate_use, layer_places, size_change,
};
pub use qa::{QaIssue, QaReport, QaSeverity, qa_document};
pub use scopes::hdr_scopes;
pub use scopes::{
    ChannelStatistics, ChannelStatisticsDelta, ClippingBasisPoints, ClippingDelta, LumaWaveform,
    MATTE_SCOPE_THRESHOLD, MatteRegionDescription, NormalizedRoi, NormalizedRoiError,
    ParadeChannel, PixelRoi, RgbParade, RgbParadeDelta, SCOPE_BASIS_POINTS, SCOPE_HIGH_CLIP_CODE,
    SCOPE_LOW_CLIP_CODE, SCOPE_MAX_HISTOGRAM_BINS, SCOPE_MAX_TEMPORAL_FRAMES,
    SCOPE_MAX_VECTORSCOPE_SIZE, SCOPE_MAX_WAVEFORM_COLUMNS, SCOPE_MAX_WAVEFORM_ROWS,
    SCOPE_MEAN_SCALE, SCOPE_SAMPLE_SCALE, ScopeClipping, ScopeClippingDelta, ScopeComparison,
    ScopeComparisonError, ScopeError, ScopeEvidence, ScopeFrame, ScopeFrameInput, ScopeGridDelta,
    ScopeHistogramDelta, ScopeHistograms, ScopeMeasurementMetadata, ScopePipelineStage,
    ScopeRasterResolution, ScopeRequest, ScopeResolution, ScopeStage, ScopeStatistics,
    ScopeStatisticsDelta, SignedDelta, VectorscopeDensity, compare_scope_evidence, compare_scopes,
    matte_scoped_frame, measure_scope, measure_scopes,
};
pub use screen_key::{
    KEY_METHOD_PARAMETER, KEY_METHOD_SCREEN, is_screen_color, over_white, unkeyed_picture,
};
pub use shape::{
    ARROW_HEAD_LENGTH, ARROW_HEAD_WIDTH, LineEnd, POLYGON_SIDES, SHAPE_CORNER_RADIUS, SHAPE_DRAWN,
    SHAPE_EFFECT, SHAPE_FILL, SHAPE_FILL_OPACITY, SHAPE_HEIGHT, SHAPE_OUTLINE, SHAPE_OUTLINE_WIDTH,
    SHAPE_WIDTH, ShapeKind, ShapeLook, length_in, shape_effect,
};
pub use sound_match::{
    LONGEST_SOUND_MATCH_HOURS, SoundMatch, SoundOffset, sound_match_reference, sound_match_too_long,
};
pub use speed_line::{
    PointSide, REAL_TIME, RampRefusal, SPEED_POINT_MAX, SpeedLine, SpeedPoint, make_room,
};
pub use text_move::{
    LETTER_SPACING_MAX, LETTER_SPACING_MIN, Lettering, TEXT_MOVE_LIMITS, TextMove, TextMovePreset,
    TextOffsets, TextOrder, TextPiece, TextPose, TextUnit, TitleAnimation,
};
pub use time::{
    FrameRounding, Rational, TimeCode, TimeMappingError,
    covering_source_range_for_project_duration, longest_coverable_project_tile, map_frames,
    map_frames_with_rounding, map_project_duration_to_source, map_source_range_to_project,
    speed_scaled_fps,
};
pub use time_remap::{
    ClipTimeMap, FrameSampling, MILLI_FRAMES, SourceMoment, TIME_REMAP_FRAMES_MAX,
    TIME_REMAP_KEYS_MAX, TIME_REMAP_POSITION_MAX, TimeRemap, TimeRemapFractions, clip_time_map,
    source_position,
};
pub use title::{
    CaptionPreset, TITLE_COLORS, TITLE_FONT_SIZES, TITLE_MAX_WORDS, TITLE_PARAMETER_DESCRIPTORS,
    Title, TitleAlignment, TitleColorDescriptor, TitleFontSizeDescriptor, TitleLayout,
    TitleParameterDescriptor, TitleParameterKind, TitlePixelBounds, TitlePosition,
    letter_spacing_pixels, letter_starts, title_color, title_font, title_font_bytes,
    title_font_size, title_layout, title_line_width, title_parameter_descriptor,
    title_parameter_value,
};
pub use title_drawing::{
    TitleDrawing, TitleGlyph, TitlePiece, title_drawing, title_edge_pixels, title_pieces,
};
pub use track_matte::{MatteChannel, TRACK_MATTE_DEPTH_MAX, TrackMatte};
pub use transcript_edit::{
    TranscriptCutRange, is_filler_word, normalize_transcript_word, silence_cut_margin_frames,
    transcript_cut_ranges, transcript_cut_ranges_for_indices,
};
pub use transition::{
    TRANSITION_DESCRIPTORS, TransitionAxis, TransitionDescriptor, TransitionShading,
    transition_descriptor,
};
pub use transparent_export::{
    IsolatedClip, IsolationError, IsolationNote, TRANSPARENT_EXPORT_BIT_DEPTH,
    TransparentExportReport, isolate_clip,
};
